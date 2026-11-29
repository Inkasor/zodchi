use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const PNG: &str = "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c63e8a908f80f00053c02545f6c61f20000000049454e44ae426082";
const FIRST_BROWSER_RECEIPT: &str = "acceptance receipt browser:first";

struct Acceptance {
    flow: FlowWorld,
    args: PathBuf,
    plan: Value,
}

impl Acceptance {
    fn start(&self, w: &mut World, exe: &Path, cut: Option<&str>) -> io::Result<(i32, Value)> {
        fs::write(&self.args, serde_json::to_vec(&self.plan)?)?;
        self.invoke(w, exe, "--args", &self.args.to_string_lossy(), cut)
    }

    fn resume(
        &self,
        w: &mut World,
        exe: &Path,
        id: &str,
        cut: Option<&str>,
    ) -> io::Result<(i32, Value)> {
        self.invoke(w, exe, "--resume", id, cut)
    }

    fn invoke(
        &self,
        w: &mut World,
        exe: &Path,
        option: &str,
        value: &str,
        cut: Option<&str>,
    ) -> io::Result<(i32, Value)> {
        let args = ["candidate-acceptance".into(), option.into(), value.into()];
        let overrides = cut.map(|value| [("ZODCHI_FLOW_CUT", value)]);
        let (code, result) = self.flow.command(
            w,
            exe,
            &args,
            overrides.as_ref().map_or(&[], |env| &env[..]),
        )?;
        Ok((code, result.unwrap_or_default()))
    }

    fn expect(
        &self,
        w: &mut World,
        exe: &Path,
        field: &str,
        value: &str,
        assertion: &str,
    ) -> io::Result<()> {
        let (_, result) = self.start(w, exe, None)?;
        check(w, assertion, result[field] == value)
    }
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    // The oracle records the assertion label up to the first colon followed by a space.
    w.assertion(
        name.split_once(": ")
            .map_or(name, |(label, _)| label)
            .into(),
        passed,
    )
}

fn text<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("missing text field {field}")))
}

fn items<'a>(value: &'a Value, field: &str) -> io::Result<&'a [Value]> {
    value[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(format!("missing array field {field}")))
}

fn digest(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

fn append(file: &Path, content: &str) -> io::Result<()> {
    OpenOptions::new()
        .append(true)
        .open(file)?
        .write_all(content.as_bytes())
}

fn node_path(w: &World) -> io::Result<PathBuf> {
    // The original binds process.execPath in its host process. Resolve the
    // executable through Node itself, including when PATH supplies a shim.
    let mut node = Command::new("node");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        node.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = node
        .args(["-p", "process.execPath"])
        .current_dir(&w.dir)
        .env("HOME", &w.home)
        .env("USERPROFILE", &w.home)
        .env_remove("OPENAI_API_KEY")
        .stdin(Stdio::null())
        .output()?;
    match output.status.code() {
        Some(0) => {}
        Some(-1073741502) => return Err(io::Error::other("Node: STATUS_DLL_INIT_FAILED")),
        code => {
            return Err(io::Error::other(format!(
                "could not resolve Node executable ({code:?})"
            )))
        }
    }
    let path = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let path = PathBuf::from(path.trim_end_matches(['\r', '\n']));
    if !path.is_absolute() || !path.is_file() {
        return Err(io::Error::other(
            "Node did not report an absolute executable path",
        ));
    }
    Ok(path)
}

fn flows(w: &World) -> PathBuf {
    w.zhome.join("flows")
}

fn new_run(w: &World, known: &[&str]) -> io::Result<String> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(flows(w))? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let id = entry.file_name().into_string().map_err(|name| {
                io::Error::other(format!("non-Unicode acceptance run ID: {name:?}"))
            })?;
            if !known.contains(&id.as_str()) {
                ids.push(id);
            }
        }
    }
    match ids.as_slice() {
        [id] => Ok(id.clone()),
        _ => Err(io::Error::other(format!(
            "expected one new acceptance run, found {ids:?}"
        ))),
    }
}

fn recorded_steps(
    w: &World,
    observations: &mut Observations,
    flow: &FlowWorld,
    name: &str,
) -> io::Result<Vec<String>> {
    let steps = flow.steps()?;
    observe(w, observations, name, json!(steps));
    Ok(steps)
}

const CANDIDATE_TEST: &str = r#"import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { createServer } from 'node:http';
test('@NAME@', async () => {
  assert.equal(fs.readFileSync('node_modules/prepared', 'utf8'), 'ready');
  assert.equal(fs.realpathSync.native(process.env.APP_TEST_CHROME).toLowerCase(), fs.realpathSync.native(process.execPath).toLowerCase());
  if (process.platform === 'win32') assert.ok(!process.env.APP_TEST_CHROME.startsWith('\\\\?\\'));
  const frames = path.resolve(process.env.ZODCHI_ACCEPTANCE_FRAMES);
  assert.equal(path.basename(frames), 'frames');
  assert.equal(path.basename(path.dirname(frames)), '@NAME@');
  const server = createServer((req,res) => res.end('local'));
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try { assert.equal(await (await fetch('http://127.0.0.1:' + server.address().port)).text(), 'local'); }
  finally { await new Promise(resolve => server.close(resolve)); }
  fs.appendFileSync('node_modules/@NAME@-calls', '1');
  fs.writeFileSync(path.join(frames, 'screen.png'), Buffer.from('@PNG@', 'hex'));
});"#;

fn candidate_tests(w: &mut World) -> io::Result<Acceptance> {
    let flow = FlowWorld::create(w)?;
    append(&flow.repo.join(".gitignore"), "\nnode_modules/\n")?;
    for name in ["first", "second"] {
        fs::write(
            flow.repo.join(format!("test/{name}.mjs")),
            CANDIDATE_TEST.replace("@NAME@", name).replace("@PNG@", PNG),
        )?;
    }
    let tests = [
        ("skip", r"import test from 'node:test'; process.stderr.write('# pass 1\n'); test.skip('skipped', () => {});"),
        ("missing", "import test from 'node:test'; test('pass', () => {});"),
        ("fail", "import test from 'node:test'; process.stderr.write(Buffer.from([255])); test('fail', () => { throw new Error('fixture failure'); });"),
        ("verbose", "import test from 'node:test'; test('verbose', () => { console.log('x'.repeat(17 * 1024 * 1024)); });"),
    ];
    for (name, script) in tests {
        fs::write(flow.repo.join(format!("test/{name}.mjs")), script)?;
    }
    git(
        &flow.repo,
        &[
            "add",
            "--",
            ".gitignore",
            "test/first.mjs",
            "test/second.mjs",
            "test/skip.mjs",
            "test/missing.mjs",
            "test/fail.mjs",
            "test/verbose.mjs",
        ],
    )?;
    fixture_commit(&flow.repo, &["-qm", "Add candidate fixture tests"])?;
    let head = git(&flow.repo, &["rev-parse", "HEAD"])?;
    fs::write(
        flow.repo.join("test/first.mjs"),
        "throw new Error('dirty live file');",
    )?;
    let node = node_path(w)?;
    let scenarios = ["first", "second"].map(
        |id| json!({"id":id,"label":id,"test":format!("test/{id}.mjs"),"frames":["screen.png"]}),
    );
    let plan = json!({
        "repo":flow.repo, "head":head, "label":"Candidate",
        "browser":{"node":node,"executable":node,"variable":"APP_TEST_CHROME"},
        "setup":["mkdir -p node_modules && printf ready > node_modules/prepared && printf 1 >> node_modules/setup-calls"],
        "review":"Check both screens", "scenarios":scenarios
    });
    flow.answer(
        "visual-review",
        &json!({"verdict":"pass","reason":"Both frames"}),
    )?;
    Ok(Acceptance {
        flow,
        args: w.dir.join("candidate.json"),
        plan,
    })
}

pub fn flow_candidate_acceptance(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-candidate-acceptance";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut acceptance = candidate_tests(w)?;
        let (code, _) = acceptance.start(w, exe, Some("acceptance checkout staging"))?;
        check(w, "cut while checkout staging is incomplete", code == 75)?;
        let id = new_run(w, &[])?;
        let run_dir = flows(w).join(&id);
        let published = run_dir.join("candidate-checkout");
        let (code, _) = acceptance.resume(w, exe, &id, Some("acceptance checkout published"))?;
        check(w, "cut after publishing the validated checkout", code == 75)?;
        let checkout_state = json!({
            "staging":run_dir.join("candidate-checkout-staging").try_exists()?,
            "firstTest":published.join("test/first.mjs").try_exists()?,
            "setupCalls":published.join("node_modules/setup-calls").try_exists()?,
        });
        observe(
            w,
            observations,
            "checkoutAtPublicationCut",
            checkout_state.clone(),
        );
        check(
            w,
            "the complete checkout is published before setup",
            checkout_state == json!({"staging":false,"firstTest":true,"setupCalls":false}),
        )?;
        let (code, _) =
            acceptance.resume(w, exe, &id, Some("acceptance receipt candidate test:first"))?;
        check(w, "cut after the first test receipt", code == 75)?;
        let (code, _) = acceptance.resume(w, exe, &id, Some("acceptance model visual-review"))?;
        check(
            w,
            "cut after the visual review result is durable",
            code == 75,
        )?;
        let steps = recorded_steps(
            w,
            observations,
            &acceptance.flow,
            "stepsBeforeVisualReviewResume",
        )?;
        check(
            w,
            "visual review ran once before the cut",
            steps == ["visual-review"],
        )?;

        let (code, completed) = acceptance.resume(w, exe, &id, None)?;
        let head = text(&acceptance.plan, "head")?;
        check(
            w,
            "both committed tests and review pass",
            code == 0 && completed["verdict"] == "pass" && completed["head"] == head,
        )?;
        let scenarios = items(&completed, "scenarios")?;
        let receipts: Vec<_> = scenarios
            .iter()
            .map(|s| {
                json!([
                    s["id"],
                    s["tool"]["exitCode"],
                    s["frames"].as_array().map(Vec::len)
                ])
            })
            .collect();
        check(
            w,
            "real exit and image receipts",
            receipts == [json!(["first", 0, 1]), json!(["second", 0, 1])],
        )?;

        let checkout = Path::new(text(&completed, "journal")?).join("candidate-checkout");
        let tree = git(
            &acceptance.flow.repo,
            &["rev-parse", &format!("{head}^{{tree}}")],
        )?;
        let checkout_head = git(&checkout, &["rev-parse", "HEAD"])?;
        let counters = ["setup", "first", "second"]
            .map(|name| fs::read_to_string(checkout.join(format!("node_modules/{name}-calls"))));
        let [setup, first, second] = counters;
        let counters = [setup?, first?, second?];
        observe(
            w,
            observations,
            "completedCheckout",
            json!({
                "head":checkout_head, "tree":tree, "setupCalls":counters[0],
                "firstCalls":counters[1], "secondCalls":counters[2],
            }),
        );
        check(
            w,
            "pinned checkout, tree and no replay",
            checkout_head == head && completed["tree"] == tree && counters == ["1", "1", "1"],
        )?;
        check(
            w,
            "scenario receipts identify source and image digests",
            scenarios.iter().all(|s| {
                s["head"] == head && s["tree"] == tree && digest(&s["frames"][0]["sha256"])
            }),
        )?;
        let steps = recorded_steps(
            w,
            observations,
            &acceptance.flow,
            "stepsAfterVisualReviewResume",
        )?;
        let answer = &completed["review"]["answer"];
        check(
            w,
            "resume reuses the durable visual verdict without another model call",
            answer["verdict"] == "pass"
                && answer["reason"] == "Both frames"
                && steps == ["visual-review"],
        )?;

        acceptance.plan["scenarios"] = json!([{"id":"bad","test":"../escape.mjs"}]);
        acceptance.expect(w, exe, "status", "refused", "escaping test is refused")?;
        acceptance.plan["scenarios"] = json!([{"id":"skip","test":"test/skip.mjs"}]);
        acceptance.plan.as_object_mut().unwrap().remove("review");
        acceptance.expect(
            w,
            exe,
            "verdict",
            "fail",
            "skip-only test cannot pass despite a positive stderr diagnostic",
        )?;
        acceptance.plan["scenarios"] = json!([{"id":"verbose","test":"test/verbose.mjs"}]);
        acceptance.expect(
            w,
            exe,
            "verdict",
            "pass",
            "the final TAP summary survives output larger than 16 MiB",
        )?;
        acceptance.plan["review"] = json!("Check image");
        acceptance.plan["scenarios"] =
            json!([{"id":"missing","test":"test/missing.mjs","frames":["missing.png"]}]);
        acceptance.expect(w, exe, "verdict", "blocked", "missing image blocks review")?;
        acceptance.plan["scenarios"] =
            json!([{"id":"failed","test":"test/fail.mjs","frames":["missing.png"]}]);
        let (_, failed) = acceptance.start(w, exe, None)?;
        let scenario = &failed["scenarios"][0];
        check(
            w,
            "failed test exit is retained with invalid UTF-8 and a missing frame",
            failed["verdict"] == "fail"
                && scenario["status"] == "fail"
                && scenario["tool"]["exitCode"] == 1,
        )
    })
}

// This module is the fixture at the product's Playwright interface. The product
// still launches its browser driver and carries out its normal route and action logic.
const BROWSER_MODULE: &str = r#"
      const fs = require('node:fs');
      const png = Buffer.from('@PNG@','hex');
      exports.chromium = {async launch(options) {
        fs.appendFileSync(@CALLS@, JSON.stringify({headless:options.headless}) + '\n');
        return { close:async()=>{}, async newContext({ storageState }) {
          let url = 'about:blank';
          let checked = false;
          let route;
          const events = {};
          if (storageState) fs.writeFileSync(@CONTROLS@, JSON.stringify({
            cookies:storageState.cookies.map(cookie => cookie.name), origins:storageState.origins.map(row => row.origin),
          }) + '\n');
          const request = async (target, method) => route({request:()=>({url:()=>target, method:()=>method}),
            abort:async()=>fs.appendFileSync(@CONTROLS@, JSON.stringify({method,target,blocked:true}) + '\n'),
            fetch:async options=>{fs.appendFileSync(@CONTROLS@, JSON.stringify({target,fetchTimeout:options.timeout}) + '\n'); return {status:()=>200,dispose:async()=>{}};},
            fulfill:async()=>fs.appendFileSync(@CONTROLS@, JSON.stringify({method,target,allowed:true}) + '\n')});
          return { async route(_, callback){route=callback;}, routeWebSocket:async()=>{}, request:{async get(endpoint) {
            const data = endpoint.endsWith('/amount') ? {spend:-1234.5} : {sha: endpoint.endsWith('/stale') ? 'b'.repeat(40) : @BASE@};
            return { ok:()=>true, status:()=>200, json:async()=>data, dispose:async()=>{} };
          }}, async newPage() {
            return { on:(event, handler)=>{events[event]=handler;}, url:()=>url, async goto(target){
              url=target;
              if (url.endsWith('/writes')) {
                await request(new URL('/api/example-write?test=1', target).href, 'POST');
                await request(new URL('/api/example-write', target).href, 'PUT');
                await request(new URL('/api/other', target).href, 'POST');
              }
              if (url.endsWith('/diagnostics')) {
                const blocked = new URL('/preferences?query_fixture=local-value#fragment', target).href;
                const message = (text, source) => events.console({type:()=> 'error', text:()=>text, location:()=>({url:source})});
                await route({request:()=>({url:()=>blocked, method:()=> 'POST'}),
                  abort:async reason=>{if(reason==='blockedbyclient') message('Failed to load resource: net::ERR_BLOCKED_BY_CLIENT', blocked);}});
                message('Fixture widget error\nextra detail', target);
                message('password = fixture-console-secret', target);
              }
              return {ok:()=>true,status:()=>200};
            }, locator:selector=>({
                async count(){return selector === '#missing' || (selector === '#ready' && url.endsWith('/loading')) ? 0 : selector === '#multiple' ? 2 : 1;},
                async isVisible(){return selector !== '#hidden';},
                async innerText(){return selector === '#whitespace' ? 'alpha   beta' : selector === '#amount' ? 'Сумма −1 234,50 ₽ (за период)' : selector === '#result' ? '—' : String(checked);},
                async fill(value){fs.appendFileSync(@CONTROLS@, JSON.stringify({selector,fill:value}) + '\n');},
                async hover(){fs.appendFileSync(@CONTROLS@, JSON.stringify({selector,hover:true}) + '\n');},
                async press(value){fs.appendFileSync(@CONTROLS@, JSON.stringify({selector,press:value}) + '\n');},
                async evaluate(){return false;},
                async click(){if(selector === '#multiple') throw Object.assign(new Error('strict'), {name:'TimeoutError'}); if(url.endsWith('/budget-download')) await request(new URL(selector === '#button' ? '/export' : '/after-export', url).href, 'GET'); fs.appendFileSync(@CONTROLS@, JSON.stringify({selector,click:true}) + '\n');},
                async setChecked(state){checked=state;fs.appendFileSync(@CONTROLS@, JSON.stringify({selector,state}) + '\n');},
              }), async waitForEvent(event) {
                if (url.endsWith('/no-event')) throw Object.assign(new Error('event timeout'), {name:'TimeoutError'});
                if (event === 'popup') return {on:()=>{}, url:()=>url.endsWith('/external-popup') ? 'https://outside.test/' : new URL('/popup', url).href,
                  waitForLoadState:async()=>{}, locator:()=>({count:async()=>1,isVisible:async()=>true}), screenshot:async({path})=>fs.writeFileSync(path,png)};
                return {saveAs:async destination=>{if(url.endsWith('/slow-download')) await new Promise(resolve=>setTimeout(resolve, 1500)); if(url.endsWith('/failed-download')) throw new Error('save failed'); if(!url.endsWith('/missing-download')) fs.writeFileSync(destination,'fixture download');}, failure:async()=>null, cancel:async()=>{fs.appendFileSync(@CONTROLS@, JSON.stringify({cancelDownload:true}) + '\n');}};
              }, screenshot:async ({path})=>fs.writeFileSync(path,Buffer.concat([png, Buffer.from(url)])) };
          }};
        }};
      }};
"#;

const ACTIONS_SERVER: &str = r#"import { createServer } from 'node:http';
const server = createServer((req, res) => res.end('local'));
server.listen(0, '127.0.0.1', () => console.log('baseUrl http://127.0.0.1:' + server.address().port));"#;

const LOCAL_SERVER: &str = r#"import fs from 'node:fs';
import path from 'node:path';
import { createServer } from 'node:http';
const server = createServer((req, res) => res.end('local'));
server.listen(0, '127.0.0.1', () => {
  const origin = 'http://127.0.0.1:' + server.address().port;
  fs.writeFileSync(path.join(process.env.ZODCHI_FIXTURE_OUTPUT, 'pid'), String(process.pid));
  fs.writeFileSync(path.join(process.env.ZODCHI_FIXTURE_OUTPUT, 'state.json'), JSON.stringify({cookies: [], origins: [{origin}]}));
  console.log('baseUrl ' + origin);
});"#;

struct BrowserFixture {
    acceptance: Acceptance,
    calls: PathBuf,
    controls: PathBuf,
}

impl BrowserFixture {
    fn create(w: &mut World, script: &str, source: &str, commit: &str) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let calls = w.dir.join("browser-calls");
        let controls = w.dir.join("browser-controls");
        let module = w.dir.join("browser.cjs");
        // Bind paths as JS string literals. Insert the paths in a single pass so
        // a directory containing fixture marker text is handled literally.
        let bindings = [
            ("PNG", PNG.to_owned()),
            ("CALLS", serde_json::to_string(&calls)?),
            ("CONTROLS", serde_json::to_string(&controls)?),
            ("BASE", serde_json::to_string(&flow.base)?),
        ];
        let mut source_parts = BROWSER_MODULE.split('@');
        let mut browser_source = source_parts.next().unwrap_or_default().to_owned();
        for (index, part) in source_parts.enumerate() {
            if index % 2 == 0 {
                let (_, literal) =
                    bindings
                        .iter()
                        .find(|(name, _)| *name == part)
                        .ok_or_else(|| {
                            io::Error::other(format!("unknown browser fixture binding {part}"))
                        })?;
                browser_source.push_str(literal);
            } else {
                browser_source.push_str(part);
            }
        }
        // The original template ends with the indentation of its closing delimiter.
        browser_source.push_str("    ");
        fs::write(&module, browser_source)?;
        fs::write(flow.repo.join(script), source)?;
        git(&flow.repo, &["add", "--", script])?;
        fixture_commit(&flow.repo, &["-qm", commit])?;
        let head = git(&flow.repo, &["rev-parse", "HEAD"])?;
        let open = json!({"id":"open","open":"/dashboard","expect":{"selector":"#summary"}});
        let plan = json!({
            "repo":flow.repo, "head":head, "label":"Dashboard",
            "browser":{"executable":node_path(w)?,"module":module},
            "scenarios":[
                {"id":"first","label":"Required screen","steps":[open]},
                {"id":"second","label":"Secondary screen","steps":[open]},
            ],
            "fixture":{"script":script,"readyPrefix":"baseUrl "}
        });
        Ok(Self {
            acceptance: Acceptance {
                flow,
                args: w.dir.join("acceptance.json"),
                plan,
            },
            calls,
            controls,
        })
    }
}

fn json_lines(content: &str) -> io::Result<Vec<Value>> {
    content
        .trim()
        .lines()
        .map(|line| serde_json::from_str(line).map_err(io::Error::from))
        .collect()
}

fn last_step(result: &Value) -> &Value {
    result["scenarios"][0]["observed"]["steps"]
        .as_array()
        .and_then(|steps| steps.last())
        .unwrap_or(&Value::Null)
}

fn action_step(plan: &mut Value, index: usize) -> &mut Value {
    &mut plan["scenarios"][0]["steps"][index]
}

fn refused_at(result: &Value, location: &str) -> bool {
    result["status"] == "refused"
        && result["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(location))
}

pub fn flow_candidate_browser_actions(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-candidate-browser-actions";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let BrowserFixture {
            mut acceptance,
            controls,
            ..
        } = BrowserFixture::create(
            w,
            "test/actions-fixture.mjs",
            ACTIONS_SERVER,
            "Add actions fixture",
        )?;
        acceptance.plan["fixture"]["allowedWrites"] =
            json!([{"method":"POST","path":"/api/example-write"}]);
        let opening_expectations = json!([
            {"selector":"#missing","count":0},
            {"selector":"#whitespace","text":"alpha beta","normalizeWhitespace":true},
        ]);
        acceptance.plan["scenarios"] = json!([{"id":"actions","steps":[
            {"id":"open","open":"/","expect":opening_expectations},
            {"id":"fill","fill":{"selector":"#date","value":"2026-11-25"},"expect":{"selector":"#summary"}},
            {"id":"hover","hover":"#menu","expect":{"selector":"#summary"}},
            {"id":"press","press":{"selector":"#search","value":"Enter"},"expect":{"selector":"#summary"}},
            {"id":"click","click":"#button","expect":{"selector":"#summary"}}
        ]}]);
        acceptance.expect(
            w,
            exe,
            "verdict",
            "pass",
            "actions and normalized and zero-count assertions pass",
        )?;
        let actions = fs::read_to_string(&controls)?;
        observe(w, observations, "browserActions", json!(actions));
        check(
            w,
            "actions reach the browser",
            ["2026-11-25", "hover", "Enter"]
                .iter()
                .all(|value| actions.contains(*value)),
        )?;

        let first = action_step(&mut acceptance.plan, 0);
        first["expect"] = json!({"selector":"#whitespace","text":" alpha\u{00a0}  beta "});
        first["maxSeconds"] = json!(1);
        acceptance.expect(
            w,
            exe,
            "verdict",
            "fail",
            "exact text keeps expectation whitespace unless normalization is enabled",
        )?;
        action_step(&mut acceptance.plan, 0)["expect"]["normalizeWhitespace"] = json!(true);
        action_step(&mut acceptance.plan, 4)["click"] = json!({"selector":"#button","popup":true});
        acceptance.expect(
            w,
            exe,
            "verdict",
            "pass",
            "opt-in normalization and the same-origin popup pass",
        )?;

        let first = action_step(&mut acceptance.plan, 0);
        first["expect"] = opening_expectations;
        first.as_object_mut().unwrap().remove("maxSeconds");
        first["open"] = json!("/external-popup");
        let (_, external) = acceptance.start(w, exe, None)?;
        check(
            w,
            "external popup fails at its click step",
            external["verdict"] == "fail" && last_step(&external)["id"] == "click",
        )?;

        action_step(&mut acceptance.plan, 0)["open"] = json!("/");
        action_step(&mut acceptance.plan, 4)["click"] =
            json!({"selector":"#button","download":"download-report.csv"});
        let (_, downloaded) = acceptance.start(w, exe, None)?;
        check(w, "download succeeds", downloaded["verdict"] == "pass")?;
        let downloads = &downloaded["scenarios"][0]["downloads"];
        check(
            w,
            "download has pinned evidence",
            downloads.as_array().is_some_and(|rows| rows.len() == 1),
        )?;
        let pin = &downloads[0];
        let path = Path::new(text(pin, "path")?);
        let saved = fs::read_to_string(path)?;
        observe(w, observations, "downloadContents", json!(saved));
        check(
            w,
            "download evidence identifies the saved output and digest",
            path.file_name()
                .is_some_and(|name| name == "download-report.csv")
                && saved == "fixture download"
                && digest(&pin["sha256"]),
        )?;

        action_step(&mut acceptance.plan, 0)["open"] = json!("/budget-download");
        action_step(&mut acceptance.plan, 4)["maxSeconds"] = json!(30);
        acceptance.plan["scenarios"][0]["steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"after-export","click":"#after","expect":{"selector":"#summary"}}));
        let (_, budget_download) = acceptance.start(w, exe, None)?;
        let budget_calls = json_lines(&fs::read_to_string(&controls)?)?;
        check(
            w,
            "download with a longer deadline succeeds",
            budget_download["verdict"] == "pass",
        )?;
        let routed = |suffix: &str, matches: fn(u64) -> bool| {
            budget_calls.iter().any(|row| {
                row["target"]
                    .as_str()
                    .is_some_and(|target| target.ends_with(suffix))
                    && row["fetchTimeout"].as_u64().is_some_and(matches)
            })
        };
        let export_budget = routed("/export", |timeout| (15_001..=30_000).contains(&timeout));
        let later_budget = routed("/after-export", |timeout| timeout == 15_000);
        observe(
            w,
            observations,
            "routedDownloadBudgets",
            json!({
                "exportUsesClickBudget":export_budget, "afterExportUsesDefault":later_budget
            }),
        );
        check(
            w,
            "routed download uses the remaining click budget",
            export_budget,
        )?;
        check(
            w,
            "later requests use the default fetch timeout",
            later_budget,
        )?;

        acceptance.plan["scenarios"][0]["steps"]
            .as_array_mut()
            .unwrap()
            .pop();
        action_step(&mut acceptance.plan, 4)
            .as_object_mut()
            .unwrap()
            .remove("maxSeconds");
        action_step(&mut acceptance.plan, 0)["open"] = json!("/missing-download");
        acceptance.expect(w, exe, "verdict", "fail", "missing download cannot pass")?;
        action_step(&mut acceptance.plan, 0)["open"] = json!("/slow-download");
        action_step(&mut acceptance.plan, 4)["maxSeconds"] = json!(1);
        let (_, slow) = acceptance.start(w, exe, None)?;
        check(
            w,
            "download completion respects the click deadline",
            slow["verdict"] == "fail"
                && slow
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("download did not complete")
                && last_step(&slow)["id"] == "click",
        )?;
        let slow_output = flows(w)
            .join(text(&slow, "runId")?)
            .join("acceptance/actions/browser");
        let mut staging_present = false;
        for entry in fs::read_dir(&slow_output)? {
            staging_present |= entry?
                .file_name()
                .to_string_lossy()
                .starts_with(".download-");
        }
        let timeout_evidence = json!({
            "saved":slow_output.join("download-report.csv").try_exists()?,
            "staging":staging_present,
            "canceled":fs::read_to_string(&controls)?.contains(r#""cancelDownload":true"#),
        });
        observe(
            w,
            observations,
            "timedOutDownload",
            timeout_evidence.clone(),
        );
        check(
            w,
            "timed-out download is canceled and leaves no output or staging file",
            timeout_evidence == json!({"saved":false,"staging":false,"canceled":true}),
        )?;

        action_step(&mut acceptance.plan, 0)["open"] = json!("/failed-download");
        let (_, failed) = acceptance.start(w, exe, None)?;
        let failed_step = last_step(&failed);
        check(
            w,
            "save rejection is reported on the click step",
            failed["verdict"] == "fail"
                && failed_step
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("download failed while saving")
                && failed_step["id"] == "click",
        )?;
        action_step(&mut acceptance.plan, 0)["open"] = json!("/no-event");
        let (_, missing) = acceptance.start(w, exe, None)?;
        check(
            w,
            "missing download event is reported",
            missing["verdict"] == "fail"
                && missing
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("did not produce a download"),
        )?;
        action_step(&mut acceptance.plan, 4)["click"] = json!({"selector":"#button","popup":true});
        let (_, missing) = acceptance.start(w, exe, None)?;
        check(
            w,
            "missing popup event is reported",
            missing["verdict"] == "fail"
                && missing
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("did not produce a popup"),
        )?;

        action_step(&mut acceptance.plan, 4)
            .as_object_mut()
            .unwrap()
            .remove("maxSeconds");
        action_step(&mut acceptance.plan, 0)["open"] = json!("/");
        action_step(&mut acceptance.plan, 4)["click"] = json!("#multiple");
        let (_, multiple) = acceptance.start(w, exe, None)?;
        check(
            w,
            "ambiguous action fails at its locator",
            multiple["verdict"] == "fail" && last_step(&multiple)["target"]["matches"] == 2,
        )?;
        action_step(&mut acceptance.plan, 4)["click"] = json!("#button");
        action_step(&mut acceptance.plan, 0)["open"] = json!("/writes");
        let (_, writes) = acceptance.start(w, exe, None)?;
        let write_controls = json_lines(&fs::read_to_string(&controls)?)?;
        check(
            w,
            "fixture continues after routed writes",
            writes["verdict"] == "pass",
        )?;
        let relevant: Vec<_> = write_controls
            .iter()
            .filter_map(|row| {
                let (_, target) = text(row, "target").ok()?.split_once("://")?;
                let (host, _) = target.split_once('/')?;
                let path = target[host.len()..].split(['?', '#']).next()?;
                let method = row["method"].as_str()?;
                Some(json!({
                    "method":method,"path":path,
                    "allowed":row["allowed"] == true,"blocked":row["blocked"] == true
                }))
            })
            .collect();
        observe(w, observations, "routedWrites", json!(relevant));
        for (method, path, allowed) in [
            ("POST", "/api/example-write", true),
            ("PUT", "/api/example-write", false),
            ("POST", "/api/other", false),
        ] {
            let decision = if allowed { "allowed" } else { "blocked" };
            let evidence =
                json!({"method":method,"path":path,"allowed":allowed,"blocked":!allowed});
            check(
                w,
                &format!("{method} {path} is {decision}"),
                relevant.contains(&evidence),
            )?;
        }

        action_step(&mut acceptance.plan, 0)["open"] = json!("/");
        let click = action_step(&mut acceptance.plan, 4);
        click["id"] = json!("export-report");
        click["click"] = json!({"selector":"#button","download":"../escape"});
        let (_, invalid) = acceptance.start(w, exe, None)?;
        check(
            w,
            "download path refusal identifies scenario and step",
            refused_at(&invalid, "Scenario actions step export-report:"),
        )?;
        let first = action_step(&mut acceptance.plan, 0);
        let original = std::mem::replace(
            first,
            json!({
                "id":"first-input","fill":{"selector":"#date","value":"test"},"expect":{"selector":"#summary"}
            }),
        );
        let (_, invalid) = acceptance.start(w, exe, None)?;
        check(
            w,
            "first action refusal identifies scenario and step",
            refused_at(&invalid, "Scenario actions step first-input:"),
        )?;
        *action_step(&mut acceptance.plan, 0) = original;
        acceptance.plan["scenarios"][0]["ready"] = json!({"selector":"#summary","count":-1});
        let (_, invalid) = acceptance.start(w, exe, None)?;
        check(
            w,
            "readiness refusal identifies scenario",
            refused_at(&invalid, "Scenario actions:"),
        )?;
        acceptance.plan["scenarios"][0]
            .as_object_mut()
            .unwrap()
            .remove("ready");
        action_step(&mut acceptance.plan, 4)["click"] =
            json!({"selector":"#button","popup":true,"download":"download-report.csv"});
        acceptance.expect(
            w,
            exe,
            "status",
            "refused",
            "popup and download cannot be combined",
        )?;

        action_step(&mut acceptance.plan, 4)["click"] = json!("#button");
        acceptance.plan["fixture"]["allowedWrites"] =
            json!([{"method":"POST","path":"/api/../other"}]);
        acceptance.expect(
            w,
            exe,
            "status",
            "refused",
            "non-exact write path is refused",
        )?;
        acceptance.plan["fixture"]["allowedWrites"] = json!([{"method":"POST","path":"/api/*"}]);
        acceptance.expect(
            w,
            exe,
            "status",
            "refused",
            "wildcard write path is refused",
        )?;
        acceptance.plan["fixture"]["allowedWrites"] = json!([]);
        action_step(&mut acceptance.plan, 0)["open"] = json!("/diagnostics");
        let (_, blocked) = acceptance.start(w, exe, None)?;
        let network = &blocked["scenarios"][0]["observed"]["network"];
        check(
            w,
            "undeclared write is blocked",
            network.as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["kind"] == "blocked request" && row["method"] == "POST")
            }),
        )
    })
}

fn fixture_output(w: &World, run: &str, scenario: &str, attempt: u32) -> PathBuf {
    flows(w)
        .join(run)
        .join("acceptance")
        .join(scenario)
        .join("fixture-attempts")
        .join(attempt.to_string())
        .join("fixture-output")
}

fn fixture_pid(output: &Path) -> io::Result<u32> {
    let pid: u32 = fs::read_to_string(output.join("pid"))?
        .trim()
        .parse()
        .map_err(io::Error::other)?;
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(io::Error::other("invalid fixture PID"));
    }
    Ok(pid)
}

// Check for an absent process as in Node's process.kill(pid, 0). On Unix,
// a process that is still present as a zombie must not count as absent.
#[cfg(unix)]
fn stopped(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    const ESRCH: i32 = 3;
    (unsafe { kill(pid as i32, 0) == -1 })
        && io::Error::last_os_error().raw_os_error() == Some(ESRCH)
}

#[cfg(windows)]
fn stopped(pid: u32) -> bool {
    type Handle = *mut std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const STILL_ACTIVE: u32 = 259;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER);
    }
    let mut code = 0;
    let queried = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe { CloseHandle(handle) };
    queried != 0 && code != STILL_ACTIVE
}

fn browser_launches(calls: &Path) -> io::Result<usize> {
    Ok(fs::read_to_string(calls)?.trim().split('\n').count())
}

pub fn flow_candidate_acceptance_fixture(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-candidate-acceptance-fixture";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        const SCRIPT: &str = "test/local-fixture.mjs";
        let BrowserFixture {
            mut acceptance,
            calls,
            ..
        } = BrowserFixture::create(w, SCRIPT, LOCAL_SERVER, "Add local fixture")?;
        acceptance.plan["fixture"]["storageState"] = json!("state.json");
        acceptance.plan["scenarios"][0]["steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"final","open":"/final","expect":{"selector":"#summary"}}));
        acceptance.plan["review"] = json!("Confirm both frames");
        acceptance.flow.answer(
            "visual-review",
            &json!({"verdict":"pass","reason":"Both frames"}),
        )?;

        let (code, _) = acceptance.start(w, exe, Some(FIRST_BROWSER_RECEIPT))?;
        check(w, "stop after the first browser receipt", code == 75)?;
        let id = new_run(w, &[])?;
        let (code, result) = acceptance.resume(w, exe, &id, None)?;
        check(
            w,
            "both managed scenarios pass",
            code == 0
                && result["verdict"] == "pass"
                && result["scenarios"]
                    .as_array()
                    .is_some_and(|rows| rows.len() == 2),
        )?;
        let launches = browser_launches(&calls)?;
        observe(
            w,
            observations,
            "browserLaunchesAfterResume",
            json!(launches),
        );
        check(w, "each scenario launches a browser", launches == 2)?;
        let scenarios = items(&result, "scenarios")?;
        check(
            w,
            "receipts pin checkout and frames",
            scenarios.iter().all(|s| {
                s["head"] == acceptance.plan["head"]
                    && s["tree"] == result["tree"]
                    && s["frames"]
                        .as_array()
                        .is_some_and(|frames| !frames.is_empty())
            }),
        )?;
        check(
            w,
            "generated storage state is pinned in each receipt",
            scenarios.iter().all(|s| {
                s["fixtureStorageState"]["sha256"]
                    .as_str()
                    .is_some_and(|sha| !sha.is_empty())
            }),
        )?;
        let first_pid = fixture_pid(&fixture_output(w, &id, "first", 1))?;
        let second_pid = fixture_pid(&fixture_output(w, &id, "second", 1))?;
        let terminated = [stopped(first_pid), stopped(second_pid)];
        observe(
            w,
            observations,
            "fixtureProcessesStopped",
            json!(terminated),
        );
        check(
            w,
            "both fixture processes terminate after use",
            terminated == [true, true],
        )?;
        let steps = recorded_steps(
            w,
            observations,
            &acceptance.flow,
            "stepsAfterBrowserReceiptResume",
        )?;
        check(
            w,
            "visual review runs once after replay",
            steps == ["visual-review"],
        )?;
        let events = json_lines(&fs::read_to_string(
            flows(w).join(&id).join("events.jsonl"),
        )?)?;
        let review_intent = events
            .iter()
            .find(|event| event["kind"] == "intent" && event["step"] == "visual-review")
            .ok_or_else(|| io::Error::other("missing visual-review intent"))?;
        let frames = items(&scenarios[0], "frames")?;
        let final_frame = &frames[frames.len() - 1];
        check(
            w,
            "opening and final screenshots differ",
            frames[0]["sha256"] != final_frame["sha256"],
        )?;
        observe(
            w,
            observations,
            "visualReviewFrames",
            review_intent["frames"].clone(),
        );
        check(
            w,
            "visual review receives the final managed frame",
            &review_intent["frames"][0] == final_frame,
        )?;

        let (code, _) = acceptance.start(w, exe, Some("fixture recorded before start"))?;
        check(w, "cut before releasing the startup gate", code == 75)?;
        let gate_id = new_run(w, &[&id])?;
        let has_pid = fixture_output(w, &gate_id, "first", 1)
            .join("pid")
            .try_exists()?;
        observe(w, observations, "fixturePidAtClosedGate", json!(has_pid));
        check(
            w,
            "fixture code cannot run before the startup signal",
            !has_pid,
        )?;
        let (_, gate_resume) = acceptance.resume(w, exe, &gate_id, None)?;
        check(
            w,
            "resume after the closed gate succeeds",
            gate_resume["verdict"] == "pass",
        )?;

        let (code, _) = acceptance.start(w, exe, Some("fixture started before readiness"))?;
        check(w, "cut fixture startup before readiness", code == 75)?;
        let readiness_id = new_run(w, &[&id, &gate_id])?;
        let before_calls = browser_launches(&calls)?;
        observe(
            w,
            observations,
            "browserLaunchesBeforeReadinessResume",
            json!(before_calls),
        );
        let (code, resumed) = acceptance.resume(w, exe, &readiness_id, None)?;
        check(
            w,
            "readiness interruption resumes with a fresh fixture",
            code == 0 && resumed["verdict"] == "pass",
        )?;
        let after_calls = browser_launches(&calls)?;
        observe(
            w,
            observations,
            "browserLaunchesAfterReadinessResume",
            json!(after_calls),
        );
        check(
            w,
            "each browser runs exactly once after startup interruption",
            after_calls.checked_sub(before_calls) == Some(2),
        )?;
        let second_attempt = fixture_output(w, &readiness_id, "first", 2).try_exists()?;
        observe(
            w,
            observations,
            "fixtureRetryOutputExists",
            json!(second_attempt),
        );
        check(w, "retry uses a separate output directory", second_attempt)?;

        let (code, _) = acceptance.start(w, exe, Some(FIRST_BROWSER_RECEIPT))?;
        check(w, "create a second interrupted run", code == 75)?;
        let changed_id = new_run(w, &[&id, &gate_id, &readiness_id])?;
        let changed_script = flows(w)
            .join(&changed_id)
            .join("candidate-checkout")
            .join(SCRIPT);
        append(&changed_script, "\n// changed checkout\n")?;
        let (_, changed) = acceptance.resume(w, exe, &changed_id, None)?;
        check(
            w,
            "changed checkout blocks replay",
            changed["verdict"] == "blocked",
        )?;
        acceptance.plan["baseUrl"] = json!("https://example.test");
        acceptance.expect(
            w,
            exe,
            "status",
            "refused",
            "caller supplied origin is refused",
        )?;
        acceptance.plan.as_object_mut().unwrap().remove("baseUrl");

        let external_script = w.dir.join("remote-fixture.mjs");
        fs::write(&external_script, "import fs from 'node:fs'; import path from 'node:path'; fs.writeFileSync(path.join(process.env.ZODCHI_FIXTURE_OUTPUT, 'pid'), String(process.pid)); console.log('baseUrl http://example.test:80'); setInterval(() => {}, 1000);")?;
        acceptance.plan["fixture"]["script"] = json!(external_script);
        let (_, invalid) = acceptance.start(w, exe, None)?;
        check(
            w,
            "remote readiness origin is rejected",
            invalid["verdict"] == "blocked",
        )?;
        let invalid_id = text(&invalid, "runId")?;
        let invalid_pid = fixture_pid(&fixture_output(w, invalid_id, "first", 1))?;
        let invalid_stopped = stopped(invalid_pid);
        observe(
            w,
            observations,
            "invalidFixtureProcessStopped",
            json!(invalid_stopped),
        );
        check(
            w,
            "fixture terminates after invalid readiness",
            invalid_stopped,
        )?;

        fs::write(
            &external_script,
            "throw new Error('fixture-private-secret ' + process.cwd());",
        )?;
        let calls_before = fs::read_to_string(&calls)?;
        observe(
            w,
            observations,
            "browserCallsBeforeFixtureException",
            json!(calls_before),
        );
        let (_, exception) = acceptance.start(w, exe, None)?;
        check(
            w,
            "uncaught fixture exception blocks browser startup",
            exception["verdict"] == "blocked",
        )?;
        let calls_after = fs::read_to_string(&calls)?;
        observe(
            w,
            observations,
            "browserCallsAfterFixtureException",
            json!(calls_after),
        );
        check(
            w,
            "fixture exception never launches the browser",
            calls_before == calls_after,
        )?;
        let exception_id = text(&exception, "runId")?;
        let exception_output = fixture_output(w, exception_id, "first", 1);
        let exception_log = fs::read_to_string(exception_output.with_file_name("fixture.log"))?;
        let leaks = json!({
            "scriptPath":exception_log.contains(external_script.to_string_lossy().as_ref()),
            "checkout":exception_log.contains("candidate-checkout"),
            "secret":exception_log.contains("fixture-private-secret"),
        });
        observe(w, observations, "fixtureExceptionLogLeaks", leaks.clone());
        check(
            w,
            "fixture log excludes exception paths and secrets",
            leaks == json!({"scriptPath":false,"checkout":false,"secret":false}),
        )?;

        fs::copy(acceptance.flow.repo.join(SCRIPT), &external_script)?;
        let (code, _) = acceptance.start(w, exe, Some(FIRST_BROWSER_RECEIPT))?;
        check(
            w,
            "absolute pinned fixture produces a browser receipt",
            code == 75,
        )?;
        let state_id = new_run(
            w,
            &[
                &id,
                &gate_id,
                &readiness_id,
                &changed_id,
                invalid_id,
                exception_id,
            ],
        )?;
        append(
            &fixture_output(w, &state_id, "first", 1).join("state.json"),
            " ",
        )?;
        let (_, changed_state) = acceptance.resume(w, exe, &state_id, None)?;
        check(
            w,
            "changed generated state blocks replay",
            changed_state["verdict"] == "blocked",
        )
    })
}

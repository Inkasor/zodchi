use super::{observe, record_flow};
use crate::{
    flow_world::FlowWorld,
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
};

const RELEASE: &str = "release-acceptance";

struct Fixture {
    flow: FlowWorld,
    args: PathBuf,
    calls: PathBuf,
    controls: PathBuf,
    plan: Value,
}

impl Fixture {
    fn create(w: &mut World) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let calls = w.dir.join("browser-calls");
        let controls = w.dir.join("browser-controls");
        let module = w.dir.join("browser.cjs");

        let executable = if cfg!(windows) { "node.exe" } else { "node" };
        let path = env::var_os("PATH").unwrap_or_default();
        let node = env::split_paths(&path)
            .map(|dir| dir.join(executable))
            .find(|file| file.is_file())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{executable} is required on PATH"),
                )
            })?;
        let node = real_path(&node)?;

        let base_js = serde_json::to_string(&flow.base)?;
        let controls_js = serde_json::to_string(&controls)?;
        let calls_js = serde_json::to_string(&calls)?;
        let sdk: String = BROWSER_SDK
            .split('@')
            .map(|part| match part {
                "BASE_SHA" => base_js.as_str(),
                "BROWSER_CONTROLS" => controls_js.as_str(),
                "BROWSER_CALLS" => calls_js.as_str(),
                text => text,
            })
            .collect();
        fs::write(&module, sdk)?;

        let open = json!({"id": "open", "open": "/dashboard", "expect": {"selector": "#summary"}});
        let plan = json!({
            "repo": flow.repo,
            "head": flow.base,
            "label": "Dashboard",
            "baseUrl": "http://127.0.0.1:9999",
            "health": {"path": "/health", "pointer": "/sha"},
            "browser": {"executable": node, "module": module},
            "scenarios": [
                {"id": "first", "label": "Required screen", "steps": [open]},
                {"id": "second", "label": "Secondary screen", "steps": [open]},
            ],
        });
        Ok(Self {
            flow,
            args: w.dir.join("acceptance.json"),
            calls,
            controls,
            plan,
        })
    }

    fn write(&self) -> io::Result<()> {
        fs::write(&self.args, serde_json::to_vec(&self.plan)?)
    }

    fn invoke(
        &self,
        w: &mut World,
        exe: &Path,
        argv: &[&str],
        overrides: &[(&str, &str)],
    ) -> io::Result<(i32, Value)> {
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let (code, result) = self.flow.command(w, exe, &argv, overrides)?;
        Ok((code, result.unwrap_or(Value::Null)))
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        overrides: &[(&str, &str)],
    ) -> io::Result<(i32, Value)> {
        self.invoke(
            w,
            exe,
            &[RELEASE, "--args", &self.args.to_string_lossy()],
            overrides,
        )
    }
}

pub fn flow_release_acceptance_resume(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-release-acceptance-resume";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut f = Fixture::create(w)?;
        f.plan["choose"] = json!("Check the required screen");
        f.plan["review"] = json!("Confirm the attached frame was captured");
        f.flow.answer("select", &json!({"scenarios": ["first"]}))?;
        f.flow.answer(
            "visual-review",
            &json!({"verdict": "pass", "reason": "Captured"}),
        )?;
        f.write()?;

        let (code, _) = f.start(
            w,
            exe,
            &[("ZODCHI_FLOW_CUT", "acceptance receipt browser:first")],
        )?;
        w.assertion(
            "stop after the tool receipt and before its event".into(),
            code == 75,
        )?;
        let run_id = fs::read_dir(w.zhome.join("flows"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .min()
            .and_then(|name| name.into_string().ok())
            .ok_or_else(|| io::Error::other("missing cut acceptance run ID"))?;

        // Both scenarios in the source fixture share the same opening step.
        f.plan["scenarios"][0]["steps"][0]["open"] = json!("/changed");
        f.plan["scenarios"][1]["steps"][0]["open"] = json!("/changed");
        f.write()?;
        let (code, _) = f.invoke(
            w,
            exe,
            &[
                RELEASE,
                "--resume",
                &run_id,
                "--args",
                &f.args.to_string_lossy(),
            ],
            &[],
        )?;
        w.assertion(
            "a modified caller plan cannot replace the frozen plan".into(),
            code != 0,
        )?;

        let (code, completed) = f.invoke(w, exe, &[RELEASE, "--resume", &run_id], &[])?;
        w.assertion(
            "only the selected scenario passes".into(),
            code == 0
                && completed["verdict"] == "pass"
                && completed["selected"] == json!(["first"]),
        )?;
        let steps = f.flow.steps()?;
        observe(w, observations, "modelStepsAfterResume", json!(steps));
        w.assertion(
            "each model step runs once".into(),
            steps == ["select", "visual-review"],
        )?;
        let calls = fs::read_to_string(&f.calls)?;
        observe(w, observations, "browserCallsAfterResume", json!(calls));
        w.assertion(
            "browser ran once in the headless context".into(),
            calls.trim() == r#"{"headless":true}"#,
        )?;

        let (_, handoff) = f.invoke(w, exe, &["status", &run_id, "--handoff"], &[])?;
        w.assertion(
            "the handoff carries the exact finished scenario".into(),
            handoff["status"] == "finished"
                && handoff["verdict"] == "pass"
                && serde_json::to_vec(&handoff["scenarios"])?.as_slice()
                    == br#"[{"id":"first","status":"pass"}]"#,
        )
    })
}

pub fn flow_release_acceptance_filters(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-release-acceptance-filters";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut f = Fixture::create(w)?;
        let mut stale_plan = f.plan.clone();
        stale_plan["health"]["path"] = json!("/stale");
        let stale_plan = serde_json::to_vec(&stale_plan)?;

        f.plan["scenarios"][0]["steps"][0]["submit"] = json!("#save");
        f.plan["scenarios"][1]["steps"][0]["submit"] = json!("#save");
        f.write()?;
        let (code, refused) = f.start(w, exe, &[])?;
        let launched = f.calls.try_exists()?;
        observe(
            w,
            observations,
            "browserCallsExistAfterUnknownAction",
            json!(launched),
        );
        w.assertion(
            "unknown actions fail the gate before launch".into(),
            code == 2 && refused["status"] == "refused" && !launched,
        )?;

        let mut first = f.plan["scenarios"][0].take();
        first["steps"][0].as_object_mut().unwrap().remove("submit");
        f.plan["scenarios"] = json!([first]);
        let base_url = "https://dashboard.example.test";
        f.plan["baseUrl"] = json!(base_url);
        let cookie = |name: &str, domain: &str| json!({"name": name, "domain": domain, "value": "fixture", "path": "/"});
        let storage = w.dir.join("storage.json");
        fs::write(
            &storage,
            serde_json::to_vec(&json!({
                "cookies": [
                    cookie("parent", ".example.test"),
                    cookie("host", "dashboard.example.test"),
                    cookie("parentHostOnly", "example.test"),
                    cookie("sibling", "sibling.example.test"),
                    cookie("other", ".other.test"),
                ],
                "origins": [{"origin": base_url}, {"origin": "https://sibling.example.test"}],
            }))?,
        )?;
        f.plan["storageState"] = json!(storage);
        f.plan["scenarios"][0]["steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "select-account",
                "check": {"selector": "#account", "checked": "true"},
                "expect": {"selector": "#state", "text": "true"},
            }));
        f.write()?;
        let (code, invalid) = f.start(w, exe, &[])?;
        let launched = f.calls.try_exists()?;
        observe(
            w,
            observations,
            "browserCallsExistAfterInvalidCheckbox",
            json!(launched),
        );
        w.assertion(
            "the gate requires an actual boolean before launching the browser".into(),
            code == 2
                && invalid["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("check.checked must be true or false"))
                && !launched,
        )?;

        let scenario = &mut f.plan["scenarios"][0];
        scenario["steps"][1]["check"]["checked"] = json!(true);
        scenario["steps"].as_array_mut().unwrap().push(json!({
            "id": "exclude-account",
            "check": {"selector": "#account", "checked": false},
            "expect": {"selector": "#state", "text": "false"},
        }));
        scenario["apiCheck"] = json!({
            "selector": "#amount", "path": "/amount", "pointer": "/spend",
            "extract": "first-number", "decimal": ",",
        });
        f.write()?;
        let (code, accepted) = f.start(w, exe, &[])?;
        let comparison = &accepted["scenarios"][0]["observed"]["apiCheck"];
        w.assertion(
            "a localized signed currency amount matches the API".into(),
            code == 0 && accepted["verdict"] == "pass" && comparison["ui"] == -1234.5,
        )?;
        w.assertion(
            "the numeric receipt explains what the visible element contained".into(),
            comparison["matches"] == 1
                && comparison["visible"] == true
                && comparison["text"] == "Сумма −1 234,50 ₽ (за период)",
        )?;
        let controls = fs::read_to_string(&f.controls)?;
        let controls = controls
            .trim()
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        observe(
            w,
            observations,
            "browserControlsAfterFilters",
            json!(controls),
        );
        w.assertion(
            "the adapter retains matching domain cookies and explicitly asks for each checkbox state".into(),
            serde_json::to_vec(&controls)? == serde_json::to_vec(&json!([
                {"cookies": ["parent", "host"], "origins": [base_url]},
                {"selector": "#account", "state": true},
                {"selector": "#account", "state": false},
            ]))?,
        )?;

        fs::write(&f.args, stale_plan)?;
        let (code, stale) = f.start(w, exe, &[])?;
        w.assertion(
            "the SHA guard runs before opening the product page".into(),
            code == 2
                && stale["verdict"] == "fail"
                && stale["scenarios"][0]["observed"]["steps"]
                    .as_array()
                    .is_some_and(Vec::is_empty),
        )
    })
}

pub fn flow_release_acceptance_evidence(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-release-acceptance-evidence";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut f = Fixture::create(w)?;
        let step = |open: &str, expect: Value| json!({"id": "open", "open": open, "expect": expect, "maxSeconds": 1});
        let compare =
            |selector: &str| json!({"selector": selector, "path": "/amount", "pointer": "/spend"});
        f.plan["scenarios"] = json!([
            {
                "id": "loading", "ready": {"selector": "#ready"},
                "steps": [step("/loading", json!({"selector": "#result", "text": "—"}))],
            },
            {
                "id": "hidden", "steps": [step("/dashboard", json!({"selector": "#summary"}))],
                "apiCheck": compare("#hidden"),
            },
            {
                "id": "missing", "steps": [step("/dashboard", json!({"selector": "#summary"}))],
                "apiCheck": compare("#missing"),
            },
            {
                "id": "diagnostics", "ready": {"selector": "#ready"},
                "steps": [step("/diagnostics", json!([{"selector": "#summary"}, {"selector": "#result", "text": "—"}]))],
            },
        ]);
        f.write()?;
        let (code, result) = f.start(w, exe, &[])?;
        let scenarios = result["scenarios"].as_array();
        let statuses = scenarios.map(|rows| {
            rows.iter()
                .map(|row| row["status"].clone())
                .collect::<Vec<_>>()
        });
        w.assertion(
            "the placeholder, hidden amount and missing amount fail while the ready scenario passes".into(),
            code == 2 && json!(statuses) == json!(["fail", "fail", "fail", "pass"]),
        )?;
        let loading = &result["scenarios"][0]["observed"];
        let hidden = &result["scenarios"][1]["observed"]["apiCheck"];
        let missing = &result["scenarios"][2]["observed"]["apiCheck"];
        let diagnostics = &result["scenarios"][3]["observed"];
        w.assertion(
            "the timeout identifies the missing readiness locator".into(),
            loading["steps"][0]["unmet"][0]["matches"] == 0,
        )?;
        w.assertion(
            "an invisible or absent amount never appears as zero".into(),
            hidden["matches"] == 1
                && hidden["visible"] == false
                && hidden["ui"].is_null()
                && missing["matches"] == 0
                && missing["ui"].is_null(),
        )?;
        w.assertion(
            "blocked requests keep their path without query data".into(),
            serde_json::to_vec(&diagnostics["network"])? == serde_json::to_vec(&json!([
                {"kind": "blocked request", "method": "POST", "sameOrigin": true, "path": "/preferences"},
            ]))?,
        )?;
        let console = diagnostics["console"].as_array().map(|rows| {
            rows.iter()
                .map(|row| json!([row["message"], row["causedByAdapter"]]))
                .collect::<Vec<_>>()
        });
        w.assertion(
            "console evidence preserves only a screened first line and attributes the direct transport block".into(),
            json!(console) == json!([
                ["Failed to load resource: net::ERR_BLOCKED_BY_CLIENT", true],
                ["Fixture widget error", false],
                ["[source line withheld]", false],
            ]),
        )?;

        let run_id = result["runId"]
            .as_str()
            .filter(|id| {
                let mut components = Path::new(id).components();
                matches!(components.next(), Some(Component::Normal(_)))
                    && components.next().is_none()
            })
            .ok_or_else(|| io::Error::other("missing or invalid acceptance run ID"))?;
        let local = w
            .zhome
            .join("flows")
            .join(run_id)
            .join("acceptance")
            .join("diagnostics")
            .join("browser")
            .join("browser-result.json");
        let evidence = fs::read_to_string(local)?;
        let private_text_found = ["fixture-console-secret", "query_fixture", "extra detail"]
            .into_iter()
            .any(|text| evidence.contains(text));
        observe(
            w,
            observations,
            "privateTextInDriverEvidence",
            json!(private_text_found),
        );
        w.assertion(
            "the driver evidence on disk never holds raw diagnostic secrets or the second line"
                .into(),
            !private_text_found,
        )
    })
}

// The product's Node driver loads this CommonJS browser SDK from the acceptance plan.
// Only the SDK protocol lives here. Rust owns the plans, CLI commands and assertions.
const BROWSER_SDK: &str = r##"
      const fs = require('node:fs');
      const png = Buffer.from('89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c63e8a908f80f00053c02545f6c61f20000000049454e44ae426082','hex');
      exports.chromium = {async launch(options) {
        fs.appendFileSync(@BROWSER_CALLS@, JSON.stringify({headless:options.headless}) + '\n');
        return { close:async()=>{}, async newContext({ storageState }) {
          let url = 'about:blank';
          let checked = false;
          let route;
          const events = {};
          if (storageState) fs.writeFileSync(@BROWSER_CONTROLS@, JSON.stringify({
            cookies:storageState.cookies.map(cookie => cookie.name), origins:storageState.origins.map(row => row.origin),
          }) + '\n');
          const request = async (target, method) => route({request:()=>({url:()=>target, method:()=>method}),
            abort:async()=>fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({method,target,blocked:true}) + '\n'),
            fetch:async options=>{fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({target,fetchTimeout:options.timeout}) + '\n'); return {status:()=>200,dispose:async()=>{}};},
            fulfill:async()=>fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({method,target,allowed:true}) + '\n')});
          return { async route(_, callback){route=callback;}, routeWebSocket:async()=>{}, request:{async get(endpoint) {
            const data = endpoint.endsWith('/amount') ? {spend:-1234.5} : {sha: endpoint.endsWith('/stale') ? 'b'.repeat(40) : @BASE_SHA@};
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
                async fill(value){fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({selector,fill:value}) + '\n');},
                async hover(){fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({selector,hover:true}) + '\n');},
                async press(value){fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({selector,press:value}) + '\n');},
                async evaluate(){return false;},
                async click(){if(selector === '#multiple') throw Object.assign(new Error('strict'), {name:'TimeoutError'}); if(url.endsWith('/budget-download')) await request(new URL(selector === '#button' ? '/export' : '/after-export', url).href, 'GET'); fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({selector,click:true}) + '\n');},
                async setChecked(state){checked=state;fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({selector,state}) + '\n');},
              }), async waitForEvent(event) {
                if (url.endsWith('/no-event')) throw Object.assign(new Error('event timeout'), {name:'TimeoutError'});
                if (event === 'popup') return {on:()=>{}, url:()=>url.endsWith('/external-popup') ? 'https://outside.test/' : new URL('/popup', url).href,
                  waitForLoadState:async()=>{}, locator:()=>({count:async()=>1,isVisible:async()=>true}), screenshot:async({path})=>fs.writeFileSync(path,png)};
                return {saveAs:async destination=>{if(url.endsWith('/slow-download')) await new Promise(resolve=>setTimeout(resolve, 1500)); if(url.endsWith('/failed-download')) throw new Error('save failed'); if(!url.endsWith('/missing-download')) fs.writeFileSync(destination,'fixture download');}, failure:async()=>null, cancel:async()=>{fs.appendFileSync(@BROWSER_CONTROLS@, JSON.stringify({cancelDownload:true}) + '\n');}};
              }, screenshot:async ({path})=>fs.writeFileSync(path,Buffer.concat([png, Buffer.from(url)])) };
          }};
        }};
      }};
    "##;

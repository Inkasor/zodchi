use super::{observe, record_flow, Observations};
use crate::{
    flow_world::FlowWorld,
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn array(value: &Value) -> io::Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("expected a JSON array"))
}

fn string(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .ok_or_else(|| invalid("expected a JSON string"))
}

fn assert(w: &mut World, name: impl Into<String>, passed: bool) -> io::Result<()> {
    w.assertion(name.into(), passed)
}

fn until(name: &str, mut probe: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if probe()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {name}"),
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

struct ResearchFixture {
    flow: FlowWorld,
    args: PathBuf,
    attachment: PathBuf,
    tmp: PathBuf,
    flows: PathBuf,
}

impl ResearchFixture {
    fn create(w: &mut World, question_count: usize) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let fixture = Self {
            tmp: flow.repo.join(".agent-tmp").join("working-notes"),
            flow,
            args: w.dir.join("research.json"),
            attachment: w.dir.join("source.txt"),
            flows: w.zhome.join("flows"),
        };
        fs::write(&fixture.attachment, "Both shelves are level.")?;
        let questions: Vec<_> = (1..=question_count)
            .map(|n| json!({"file": fixture.flow.brief, "title": format!("Shelf {n}")}))
            .collect();
        write_json(
            &fixture.args,
            &json!({
                "repo": fixture.flow.repo, "tmp": fixture.tmp, "label": "shelves",
                "request": fixture.flow.brief, "questions": questions,
                "attachments": [fixture.attachment], "allowNoScrub": true,
            }),
        )?;
        fixture
            .flow
            .answer("constraints", &json!({"complete": true, "constraints": []}))?;
        Ok(fixture)
    }

    fn run_id(&self) -> io::Result<String> {
        let entries = fs::read_dir(&self.flows)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        entries
            .into_iter()
            .min()
            .ok_or_else(|| invalid("no visible research run"))?
            .into_string()
            .map_err(|_| invalid("research run ID is not UTF-8"))
    }

    fn call(
        &self,
        w: &mut World,
        exe: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> io::Result<(i32, Value)> {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let (code, output) = self.flow.command(w, exe, &args, env)?;
        Ok((code, output.unwrap_or(Value::Null)))
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        observations: &mut Observations,
        env: &[(&str, &str)],
    ) -> io::Result<(i32, Value)> {
        observe(w, observations, "researchArgs", read_json(&self.args)?);
        self.call(
            w,
            exe,
            &["research", "--args", &self.args.to_string_lossy()],
            env,
        )
    }
}

pub fn flow_research_drain_failed_peer(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-research-drain-failed-peer",
        "research-drain",
        |w, exe, observations| {
            let f = ResearchFixture::create(w, 3)?;
            let release = f.flow.codex.join("release");
            let result = (|| -> io::Result<()> {
                f.flow.answer("ask q1", &json!({"flowHang": true}))?;
                write_json(
                    &f.flow.codex.join("fake-flow-transport.json"),
                    &json!({
                        "beforeInitializeCwdSuffix": "-ask-q2",
                        "disconnectOnRelease": {"cwdSuffix": "-ask-q1", "marker": "release"},
                    }),
                )?;
                let (code, _) = f.start(
                    w,
                    exe,
                    observations,
                    &[("ZODCHI_FLOW_CUT", "submit ask q2")],
                )?;
                assert(w, "both experts were submitted", code == 75)?;

                let id = f.run_id()?;
                let key = |q| format!("flow-{id}-ask-q{q}");
                let final_file = |q| {
                    f.flow
                        .repo
                        .join(".agent-tmp")
                        .join("gateway")
                        .join(key(q))
                        .join("final.json")
                };
                until("first expert received its turn", || {
                    Ok(f.flow.steps()?.iter().any(|step| step == "ask q1"))
                })?;
                observe(
                    w,
                    observations,
                    "firstExpertTurnSteps",
                    json!(f.flow.steps()?),
                );
                let peer_file = final_file(2);
                until("peer failed before requesting its turn", || {
                    peer_file.try_exists()
                })?;
                let peer = read_json(&peer_file)?;
                let timing = json!([
                    peer["status"],
                    peer["turnRequestedAt"],
                    peer["turnStartedAt"]
                ]);
                observe(w, observations, "peerFinalBeforeRelease", timing.clone());
                assert(
                    w,
                    "the peer alone qualifies for retry",
                    timing == json!(["failed", null, null]),
                )?;

                fs::write(&release, "")?;
                let first_file = final_file(1);
                until("first transport closed", || first_file.try_exists())?;
                observe(
                    w,
                    observations,
                    "firstFinalAfterRelease",
                    json!(first_file.try_exists()?),
                );
                let (code, output) = f.call(w, exe, &["research", "--resume", &id], &[])?;
                assert(
                    w,
                    "the unknown key stops the round",
                    code == 2 && output["jobKey"] == key(1),
                )?;

                let events = fs::read_to_string(f.flows.join(&id).join("events.jsonl"))?;
                let events = events
                    .trim()
                    .lines()
                    .map(serde_json::from_str::<Value>)
                    .collect::<Result<Vec<_>, _>>()?;
                let intents: Vec<_> = events
                    .iter()
                    .filter(|event| event["kind"] == "intent")
                    .map(|event| &event["step"])
                    .collect();
                observe(w, observations, "intentStepsAfterResume", json!(intents));
                assert(
                    w,
                    "no retry intent or later wave was started",
                    json!(intents) == json!(["constraints", "ask q1", "ask q2"]),
                )
            })();
            // Release a held fake even when a command or assertion above fails.
            let cleanup = fs::write(&release, "");
            result.and(cleanup)
        },
    )
}

pub fn flow_research_mixed_batch(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-research-mixed-batch",
        "research-mixed",
        |w, exe, observations| {
            let f = ResearchFixture::create(w, 1)?;
            fs::write(&f.attachment, "a".repeat(51_000))?;
            let facts: Vec<_> = (1..=12)
                .map(|n| json!({"claim": format!("Shelf {n} is level."), "source": "1-source.txt:1"}))
                .collect();
            f.flow.answer(
                "ask q1",
                &json!({
                    "items": [{"group": "Shelf", "text": "Use two supports.", "replaces": []}],
                    "assumptions": [], "facts": facts,
                }),
            )?;
            let row = |n, verdict| json!({"id": format!("F1.{n}"), "verdict": verdict, "note": "Checked line one."});
            let mut first = vec![
                row(1, "contradicted"),
                row(2, "supported"),
                row(2, "supported"),
                row(99, "supported"),
            ];
            first.extend((4..=10).map(|n| row(n, "supported")));
            f.flow.answer("check f1", &json!({"verdicts": first}))?;
            f.flow.answer(
                "check f2",
                &json!({"verdicts": [row(11, "supported"), row(12, "supported")]}),
            )?;

            let (code, output) = f.start(w, exe, observations, &[])?;
            assert(
                w,
                "a contradiction survives its mixed batch",
                code == 2 && output["stoppedAt"] == "facts contradicted",
            )?;
            let report = read_json(Path::new(string(&output["facts"])?))?;
            observe(w, observations, "factReport", report.clone());
            assert(
                w,
                "unexpected IDs are recorded separately",
                report["extraIds"] == json!(["F1.99"]),
            )?;
            let verdicts = array(&report["verdicts"])?;
            let unchecked: Vec<_> = verdicts
                .iter()
                .filter(|row| row["verdict"] == "unchecked")
                .map(|row| &row["id"])
                .collect();
            assert(
                w,
                "only the duplicate and missing IDs are unchecked",
                json!(unchecked) == json!(["F1.2", "F1.3"]),
            )?;
            assert(
                w,
                "both sized batches keep their supported facts",
                verdicts
                    .iter()
                    .filter(|row| row["verdict"] == "supported")
                    .count()
                    == 9,
            )
        },
    )
}

pub fn flow_research_deferred_fixes(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-research-deferred-fixes",
        "research-fixes",
        |w, exe, observations| {
            let f = ResearchFixture::create(w, 1)?;
            let repo = f.flow.repo.to_string_lossy();
            let tmp_with_dot = if cfg!(windows) {
                format!(r"{repo}/.\.agent-tmp\working-notes")
            } else {
                format!("{repo}/./.agent-tmp/working-notes")
            };
            let mut args = read_json(&f.args)?;
            args["tmp"] = json!(tmp_with_dot);
            write_json(&f.args, &args)?;
            fs::create_dir_all(&f.tmp)?;
            let canonical_tmp = real_path(&f.tmp)?.to_string_lossy().into_owned();
            let ledger = f.tmp.join("decisions.json");
            write_json(
                &ledger,
                &json!({"version": 1, "appliedRounds": [1], "entries": [
                    {"id": "1.1", "n": 1, "round": 1, "kind": "proposal", "state": "accepted",
                     "text": "Use one shelf.", "decidedInRound": 1}
                ]}),
            )?;
            let deny = w.zhome.join("private-words.txt");
            const DENIED_WORD: &str = "opening-only-word";
            fs::write(&deny, DENIED_WORD)?;
            let item = |n, replaces: &[&str]| json!({"text": format!("Shelf plan {n}."), "group": "Shelves", "replaces": replaces});
            f.flow.answer(
                "ask q1",
                &json!({"items": [item(1, &[]), item(2, &[]), item(3, &[]), item(4, &[]), item(5, &["1.1"])],
                        "assumptions": [], "facts": []}),
            )?;

            let (code, _) = f.start(
                w,
                exe,
                observations,
                &[("ZODCHI_FLOW_CUT", "submit constraints")],
            )?;
            assert(w, "cut before the fresh expert request", code == 75)?;
            let id = f.run_id()?;
            fs::write(&deny, "")?;
            let note = w.dir.join("note");
            fs::write(
                &note,
                format!("Use oak.\n{DENIED_WORD}\n{canonical_tmp}\n{tmp_with_dot}"),
            )?;
            observe(
                w,
                observations,
                "ownerRemark",
                json!(fs::read_to_string(&note)?),
            );
            let (code, _) = f.call(
                w,
                exe,
                &["remark", &id, "--file", &note.to_string_lossy()],
                &[],
            )?;
            assert(w, "owner remark recorded after the cut", code == 0)?;
            let (_, waiting) = f.call(w, exe, &["research", "--resume", &id], &[])?;
            assert(w, "owner list ready", waiting["status"] == "waiting")?;
            let request = read_json(
                &f.flows
                    .join(&id)
                    .join("requests")
                    .join(format!("flow-{id}-ask-q1.json")),
            )?;
            let prompt = string(&request["prompt"])?;
            observe(w, observations, "freshRequestPrompt", json!(prompt));
            assert(
                w,
                "the saved fresh request applies pinned privacy to remarks",
                prompt.contains("Use oak.")
                    && [DENIED_WORD, &canonical_tmp, &tmp_with_dot, "working-notes"]
                        .into_iter()
                        .all(|marker| !prompt.contains(marker)),
            )?;

            let reply = w.dir.join("reply.json");
            let fixes: Vec<_> = (0..4)
                .map(|i| json!({"n": i + 1, "verdict": "fix", "text": i.to_string().repeat(500)}))
                .collect();
            write_json(&reply, &json!(fixes))?;
            observe(w, observations, "ownerFixes", read_json(&reply)?);
            let reply_arg = reply.to_string_lossy();
            let (code, _) = f.call(w, exe, &["reply", &id, "--file", &reply_arg], &[])?;
            assert(w, "all four long corrections fit one reply", code == 0)?;
            let (code, _) = f.call(w, exe, &["research", "--resume", &id], &[])?;
            assert(w, "corrections applied", code == 0)?;
            let after_fixes = read_json(&ledger)?;
            observe(w, observations, "ledgerAfterFixes", after_fixes.clone());
            let entries = array(&after_fixes["entries"])?;
            let corrections = entries.iter().skip(1).take(4).map(|entry| &entry["text"]);
            assert(
                w,
                "all owner corrections persisted",
                corrections.eq(fixes.iter().map(|fix| &fix["text"])),
            )?;
            assert(
                w,
                "replacement deferred",
                entries.get(5).is_some_and(|entry| entry["state"] == "open"),
            )?;

            f.flow.answer(
                "ask q1",
                &json!({"items": [item(6, &[])], "assumptions": [], "facts": []}),
            )?;
            fs::write(&deny, DENIED_WORD)?;
            let (_, next) = f.start(w, exe, observations, &[])?;
            assert(w, "next list ready", next["status"] == "waiting")?;
            let next_id = string(&next["runId"])?;
            write_json(&reply, &json!([{"id": "2.5", "verdict": "accept"}]))?;
            observe(w, observations, "ownerAcceptance", read_json(&reply)?);
            let (code, _) = f.call(w, exe, &["reply", next_id, "--file", &reply_arg], &[])?;
            assert(w, "accept the earlier open proposal", code == 0)?;
            let (code, _) = f.call(w, exe, &["research", "--resume", next_id], &[])?;
            assert(w, "next round completed", code == 0)?;

            let done = read_json(&ledger)?;
            observe(w, observations, "ledgerAfterAcceptance", done.clone());
            let entries = &done["entries"];
            assert(
                w,
                "deferred replacement supersedes the original",
                json!([
                    entries[0]["state"],
                    entries[0]["supersededBy"],
                    entries[5]["state"]
                ]) == json!(["superseded", "2.5", "accepted"]),
            )
        },
    )
}

fn text(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|n| n != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn workflow<'a>(entries: &'a [Value], name: &str) -> io::Result<&'a Value> {
    entries
        .iter()
        .find(|entry| entry["name"] == name)
        .ok_or_else(|| invalid(&format!("missing catalog entry {name}")))
}

fn answer_forms(forms: &[Value]) -> bool {
    forms.iter().all(|form| {
        form.is_object()
            && ["kind", "command", "file"]
                .iter()
                .all(|key| text(&form[*key]))
    })
}

fn check_workflow_guidance(w: &mut World, entry: &Value) -> io::Result<()> {
    let name = string(&entry["name"])?;
    for field in ["useWhen", "avoidWhen", "result"] {
        assert(
            w,
            format!("{name} has {field} guidance"),
            text(&entry[field]),
        )?;
    }
    assert(
        w,
        format!("{name} describes each input"),
        entry["inputs"]
            .as_object()
            .is_some_and(|fields| !fields.is_empty() && fields.values().all(text)),
    )?;
    assert(
        w,
        format!("{name} describes launch rules"),
        entry["rules"]
            .as_array()
            .is_some_and(|rules| !rules.is_empty() && rules.iter().all(text)),
    )?;
    assert(
        w,
        format!("{name} gives a reason and fix for each refusal"),
        entry["refusals"].as_array().is_some_and(|refusals| {
            !refusals.is_empty()
                && refusals
                    .iter()
                    .all(|r| r.is_object() && text(&r["reason"]) && text(&r["fix"]))
        }),
    )?;
    assert(
        w,
        format!("{name} declares its answer forms"),
        entry["answerForms"].is_array(),
    )?;
    assert(
        w,
        format!("{name} gives commands to start, resume and inspect"),
        entry["commands"].is_object()
            && ["start", "resume", "inspect"]
                .iter()
                .all(|key| text(&entry["commands"][*key])),
    )?;
    assert(
        w,
        format!("{name} gives a command and file format for each reply"),
        answer_forms(array(&entry["answerForms"])?),
    )?;
    let stages = &entry["stages"];
    if ["code-package", "branch-review", "research", "design-brief"].contains(&name) {
        assert(
            w,
            format!("{name} exposes the engine's stage mapping"),
            stages["coverage"] == "declared",
        )?;
        let unique_labels = stages["labels"].as_array().is_some_and(|labels| {
            !labels.is_empty()
                && labels.iter().all(text)
                && labels
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == labels.len()
        });
        assert(
            w,
            format!("{name} has unique declared stage labels"),
            unique_labels,
        )
    } else {
        assert(
            w,
            format!("{name} derives stage labels from recorded steps"),
            stages["coverage"] == "generic",
        )?;
        assert(
            w,
            format!("{name} describes dynamic stages"),
            stages.get("labels").is_none() && text(&stages["description"]),
        )
    }
}

struct WorkflowHelp {
    cwd: PathBuf,
    home: PathBuf,
    codex: PathBuf,
}

impl WorkflowHelp {
    fn command(
        &self,
        w: &mut World,
        exe: &Path,
        args: &[&str],
    ) -> io::Result<(i32, String, String)> {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let home = self.home.to_string_lossy();
        let codex = self.codex.to_string_lossy();
        w.command_with_env(
            exe,
            &args,
            &self.cwd,
            &[("ZODCHI_HOME", &home), ("CODEX_HOME", &codex)],
        )
    }

    fn flow(&self, w: &mut World, exe: &Path, args: &[&str]) -> io::Result<(i32, String, String)> {
        let args: Vec<_> = std::iter::once("flow")
            .chain(args.iter().copied())
            .collect();
        self.command(w, exe, &args)
    }

    fn guide(
        &self,
        w: &mut World,
        exe: &Path,
        repo: &Path,
        options: &[&str],
    ) -> io::Result<(i32, String, String)> {
        let repo = repo.to_string_lossy();
        let mut args = vec!["guide", "--repo", &repo];
        args.extend_from_slice(options);
        self.flow(w, exe, &args)
    }

    fn home_absent(
        &self,
        w: &mut World,
        observations: &mut Observations,
        checkpoint: &str,
        assertion: &str,
    ) -> io::Result<()> {
        let exists = self.home.try_exists()?;
        observe(w, observations, checkpoint, json!(exists));
        assert(w, assertion, !exists)
    }
}

fn git(w: &mut World, repo: &Path, args: &[&str]) -> io::Result<String> {
    let argv: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let (code, stdout, stderr) = w.command(Path::new("git"), &argv, repo)?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "git {} exited {code}: {stderr}",
            args.join(" ")
        )));
    }
    Ok(stdout)
}

#[derive(PartialEq, Eq)]
struct TreeEntry {
    modified: SystemTime,
    // Retain the bytes for the equality check without depending on a hashing executable.
    bytes: Option<Vec<u8>>,
}

type Tree = Option<BTreeMap<PathBuf, TreeEntry>>;

fn snapshot(directory: &Path) -> io::Result<Tree> {
    fn visit(
        root: &Path,
        directory: &Path,
        entries: &mut BTreeMap<PathBuf, TreeEntry>,
    ) -> io::Result<()> {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            let meta = fs::metadata(&path)?;
            let bytes = if meta.is_dir() {
                visit(root, &path, entries)?;
                None
            } else {
                Some(fs::read(&path)?)
            };
            let name = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .to_owned();
            entries.insert(
                name,
                TreeEntry {
                    modified: meta.modified()?,
                    bytes,
                },
            );
        }
        Ok(())
    }
    if !directory.try_exists()? {
        return Ok(None);
    }
    let mut entries = BTreeMap::new();
    visit(directory, directory, &mut entries)?;
    Ok(Some(entries))
}

fn check_tree(
    w: &mut World,
    observations: &mut Observations,
    directory: &Path,
    before: &Tree,
    checkpoint: &str,
    assertion: &str,
) -> io::Result<()> {
    let after = snapshot(directory)?;
    let old = before.as_ref();
    let new = after.as_ref();
    let paths: BTreeSet<_> = old
        .into_iter()
        .flat_map(BTreeMap::keys)
        .chain(new.into_iter().flat_map(BTreeMap::keys))
        .collect();
    let changed: Vec<_> = paths
        .into_iter()
        .filter(|path| old.and_then(|tree| tree.get(*path)) != new.and_then(|tree| tree.get(*path)))
        .collect();
    observe(
        w,
        observations,
        checkpoint,
        json!({"presentBefore": old.is_some(), "presentAfter": new.is_some(), "changedPaths": changed}),
    );
    assert(w, assertion, *before == after)
}

const GUIDE_SECTIONS: [&str; 6] = [
    "target",
    "routes",
    "project",
    "supervise",
    "recover",
    "work",
];

fn same_path(a: &Path, b: &Path) -> io::Result<bool> {
    let a = real_path(a)?;
    let b = real_path(b)?;
    Ok(if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    })
}

fn seed_guide_run(
    home: &Path,
    id: &str,
    mut record: Value,
    events: &[Value],
    result: Option<&Value>,
) -> io::Result<()> {
    let journal = home.join("flows").join(id);
    fs::create_dir_all(&journal)?;
    record["runId"] = json!(id);
    write_json(&journal.join("run.json"), &record)?;
    let lines: String = events.iter().map(|event| format!("{event}\n")).collect();
    fs::write(journal.join("events.jsonl"), lines)?;
    if let Some(result) = result {
        write_json(&journal.join("result.json"), result)?;
    }
    Ok(())
}

fn sorted_run_ids(rows: &Value) -> io::Result<Vec<&str>> {
    let mut ids = array(rows)?
        .iter()
        .map(|row| string(&row["runId"]))
        .collect::<io::Result<Vec<_>>>()?;
    ids.sort_unstable();
    Ok(ids)
}

pub fn flow_workflow_help(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-workflow-help",
        "flow-workflow-help",
        |w, exe, observations| {
            let help = WorkflowHelp {
                cwd: w.checkout()?,
                home: w.root.join("help-empty-home"),
                codex: w.root.join("help-empty-codex"),
            };
            let (code, stdout, _) = help.flow(w, exe, &["list"])?;
            assert(w, "catalog succeeds without an account", code == 0)?;
            let catalog: Value = serde_json::from_str(&stdout)?;
            let entries = array(&catalog["workflows"])?;
            let expected: BTreeSet<_> = [
                "asset-round",
                "branch-review",
                "candidate-acceptance",
                "code-package",
                "design-brief",
                "incident-triage",
                "method-question",
                "ops-script",
                "player-acceptance",
                "release-acceptance",
                "release-sequence",
                "repo-audit",
                "research",
                "rubric-probe",
                "unity-check",
                "verify",
                "video",
                "voiceover",
                "workspace-audit",
                "youtube-publish",
            ]
            .into_iter()
            .collect();
            let actual: BTreeSet<_> = entries
                .iter()
                .filter_map(|entry| entry["name"].as_str())
                .collect();
            assert(
                w,
                "all workflows remain available",
                actual == expected && entries.len() == expected.len(),
            )?;

            let (code, stdout, _) = help.flow(w, exe, &["--help"])?;
            assert(w, "general help succeeds", code == 0)?;
            let general: Value = serde_json::from_str(&stdout)?;
            assert(
                w,
                "general help uses the shared catalog",
                general["catalog"] == catalog,
            )?;

            for entry in entries {
                let name = string(&entry["name"])?;
                let (code, stdout, _) = help.flow(w, exe, &[name, "--help"])?;
                assert(w, format!("{name} help succeeds"), code == 0)?;
                let details: Value = serde_json::from_str(&stdout)?;
                assert(
                    w,
                    format!("{name} help is the catalog entry"),
                    details == *entry,
                )?;
                assert(
                    w,
                    format!("{name} describes its contract"),
                    truthy(&entry["purpose"])
                        && truthy(&entry["limits"])
                        && entry["required"]
                            .as_array()
                            .is_some_and(|fields| !fields.is_empty())
                        && truthy(&entry["docs"]),
                )?;
            }

            for name in [
                "candidate-acceptance",
                "release-acceptance",
                "player-acceptance",
            ] {
                let example = &workflow(entries, name)?["example"];
                assert(
                    w,
                    format!("{name} has a structural check example"),
                    truthy(&example["repo"])
                        && truthy(&example["label"])
                        && truthy(&example["scenarios"][0]["steps"][0]["expect"]),
                )?;
                if name != "player-acceptance" {
                    assert(
                        w,
                        format!("{name} pins Chromium explicitly"),
                        truthy(&example["browser"]["executable"]),
                    )?;
                }
            }
            let candidate = workflow(entries, "candidate-acceptance")?;
            assert(
                w,
                "candidate unconditional fields exclude fixture",
                candidate["required"]
                    == json!(["repo", "head", "label", "browser.executable", "scenarios"]),
            )?;
            assert(
                w,
                "candidate describes committed tests and fixture steps separately",
                candidate["conditional"]
                    == json!([
                        {"when": {"fixture": "absent"}, "required": ["scenarios[].test"]},
                        {"when": {"fixture": "present"}, "required": ["fixture.script", "scenarios[].steps"]},
                    ]),
            )?;

            let branch_forms = json!([["base", "author"], ["sourceRun", "head"]]);
            for (name, alternatives) in [
                ("branch-review", branch_forms.clone()),
                ("method-question", json!([["realLife"], ["games"]])),
                (
                    "asset-round",
                    json!([["package"], ["check"], ["export"], ["unity"], ["rubric"]]),
                ),
                ("video", json!([["brief", "variants"], ["adopt"]])),
            ] {
                assert(
                    w,
                    format!("{name} describes input alternatives"),
                    workflow(entries, name)?["anyOf"] == alternatives,
                )?;
            }

            let (_, stdout, _) = help.flow(w, exe, &["branch-review", "--help"])?;
            let branch: Value = serde_json::from_str(&stdout)?;
            assert(
                w,
                "branch review requires only common fields unconditionally",
                branch["required"] == json!(["repo", "label"]),
            )?;
            assert(
                w,
                "branch review help describes initial and repeat forms",
                branch["anyOf"] == branch_forms,
            )?;
            assert(
                w,
                "repeat review help makes additional authors optional",
                string(&branch["limits"])?.contains("author may name additional authors"),
            )?;
            let (_, stdout, _) = help.flow(w, exe, &["code-package", "--help"])?;
            let code_package: Value = serde_json::from_str(&stdout)?;
            check_workflow_guidance(w, &code_package)?;
            check_workflow_guidance(w, &branch)?;
            for name in [
                "research",
                "design-brief",
                "verify",
                "workspace-audit",
                "incident-triage",
                "ops-script",
                "candidate-acceptance",
                "release-acceptance",
                "player-acceptance",
            ] {
                check_workflow_guidance(w, workflow(entries, name)?)?;
            }
            let verify = workflow(entries, "verify")?;
            assert(
                w,
                "verify starts with a positional commit",
                string(&verify["commands"]["start"])?
                    .starts_with("zodchi flow verify <commit-or-ref>"),
            )?;
            assert(
                w,
                "verify distinguishes its positional commit from JSON overrides",
                text(&verify["positionals"]["commit-or-ref"])
                    && verify["inputs"].get("commit-or-ref").is_none(),
            )?;
            assert(
                w,
                "package help covers protected check changes",
                text(&code_package["inputs"]["allowCheckChanges"]),
            )?;
            assert(
                w,
                "branch review help names the previous review input",
                text(&branch["inputs"]["previousReview"]),
            )?;
            let forms = array(&code_package["answerForms"])?;
            assert(
                w,
                "package help describes the command and answer file for waiting runs",
                !forms.is_empty() && answer_forms(forms),
            )?;
            assert(
                w,
                "branch review has no waiting questions",
                branch["answerForms"] == json!([]),
            )?;
            assert(
                w,
                "package help gives preview and apply commands",
                text(&code_package["commands"]["dryRun"])
                    && text(&code_package["commands"]["apply"]),
            )?;
            let template = &code_package["briefTemplate"];
            assert(
                w,
                "package help gives a template as lines",
                template
                    .as_array()
                    .is_some_and(|lines| lines.iter().all(text)),
            )?;
            let headings: Vec<_> = array(template)?
                .iter()
                .filter_map(Value::as_str)
                .filter(|line| line.starts_with('#'))
                .collect();
            assert(
                w,
                "package brief template has all seven headings",
                headings
                    == [
                        "# Brief: <package name>",
                        "## Goal",
                        "## Files",
                        "## Done",
                        "## Checks",
                        "## Verify",
                        "## Review boundary",
                    ],
            )?;
            let (code, _, _) = help.flow(w, exe, &["not-a-workflow", "--help"])?;
            assert(w, "unknown workflow is rejected", code == 1)?;
            help.home_absent(
                w,
                observations,
                "homeAfterHelp",
                "help does not create a journal or check an account",
            )?;

            let repo = w.root.join("help-domain-repo");
            let settings = repo.join(".zodchi");
            fs::create_dir_all(&settings)?;
            let config = settings.join("workflows.json");
            write_json(&config, &json!({"domains": ["video"]}))?;
            write_json(&settings.join("models.json"), &json!({"roles": {}}))?;
            git(w, &repo, &["init", "-q"])?;
            git(
                w,
                &repo,
                &["add", ".zodchi/workflows.json", ".zodchi/models.json"],
            )?;
            git(
                w,
                &repo,
                &[
                    "-c",
                    "user.name=Flow Test",
                    "-c",
                    "user.email=flow-test",
                    "commit",
                    "-qm",
                    "configure domains",
                ],
            )?;
            let (code, stdout, _) =
                help.flow(w, exe, &["list", "--repo", &repo.to_string_lossy()])?;
            assert(w, "repository catalog succeeds", code == 0)?;
            let project: Value = serde_json::from_str(&stdout)?;
            let enabled: Vec<_> = entries
                .iter()
                .filter(|entry| entry["domain"] == "core" || entry["domain"] == "video")
                .collect();
            assert(
                w,
                "repository catalog contains exactly core and configured video entries",
                project["workflows"] == json!(enabled),
            )?;
            check_guide(w, exe, observations, &help, &repo, &project)
        },
    )
}

fn check_guide(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    help: &WorkflowHelp,
    repo: &Path,
    project: &Value,
) -> io::Result<()> {
    write_json(
        &repo.join(".zodchi/workflows.json"),
        &json!({"domains": ["web-apps"]}),
    )?;
    write_json(
        &repo.join(".zodchi/verify.json"),
        &json!({"env": {"FIXTURE": "private-plan-value"}}),
    )?;
    let initial_repo = snapshot(repo)?;
    let (code, raw, _) = help.guide(w, exe, repo, &["--json"])?;
    assert(
        w,
        "guide works before account or journal creation",
        code == 0,
    )?;
    let report: Value = serde_json::from_str(&raw)?;
    let keys: Vec<_> = report
        .as_object()
        .ok_or_else(|| invalid("expected a guide object"))?
        .keys()
        .map(String::as_str)
        .collect();
    assert(
        w,
        "guide has six versioned sections",
        keys.into_iter()
            .eq(std::iter::once("schemaVersion").chain(GUIDE_SECTIONS)),
    )?;
    assert(w, "guide schema version", report["schemaVersion"] == 1)?;
    assert(
        w,
        "guide resolves the selected repository",
        same_path(Path::new(string(&report["target"]["repo"])?), repo)?,
    )?;
    let head = git(w, repo, &["rev-parse", "HEAD"])?;
    assert(
        w,
        "guide identifies the selected commit",
        report["target"]["head"] == head.trim(),
    )?;
    let (_, version, _) = help.command(w, exe, &["--version"])?;
    assert(
        w,
        "guide identifies the running build",
        format!("zodchi {}", string(&report["target"]["build"]["version"])?) == version.trim(),
    )?;
    let project_settings = &report["project"];
    assert(
        w,
        "guide uses the committed domain configuration",
        project_settings["enabledDomains"] == json!(["core", "video"]),
    )?;
    assert(
        w,
        "guide identifies an installed disabled domain",
        array(&project_settings["disabledDomains"])?
            .iter()
            .any(|domain| domain == "web-apps"),
    )?;
    let settings_at_head = array(&project_settings["settingsAtHead"])?;
    let verify_setting = settings_at_head
        .iter()
        .find(|setting| setting["path"] == ".zodchi/verify.json");
    assert(
        w,
        "an uncommitted plan does not appear as project policy",
        verify_setting.is_some_and(|setting| setting["state"] == "absent"),
    )?;
    assert(
        w,
        "guide inventories the committed repository role table",
        settings_at_head
            .iter()
            .filter(|setting| setting["path"] == ".zodchi/models.json")
            .map(|setting| &setting["state"])
            .eq([&json!("committed")]),
    )?;
    let routes = array(&report["routes"]["workflows"])?;
    assert(
        w,
        "guide routes match the enabled catalog",
        routes
            .iter()
            .map(|entry| &entry["name"])
            .eq(array(&project["workflows"])?
                .iter()
                .map(|entry| &entry["name"])),
    )?;
    let verify_route = workflow(routes, "verify")?;
    let command = array(&verify_route["command"])?;
    assert(
        w,
        "verify takes a positional commit",
        command.get(..5)
            == Some(array(&json!([
                "zodchi",
                "flow",
                "verify",
                "<commit-or-ref>",
                "--repo"
            ]))?),
    )?;
    assert(
        w,
        "preview is an argument array",
        report["supervise"]["dryRun"]
            == json!([
                "zodchi",
                "flow",
                "code-package",
                "--args",
                "<file.json>",
                "--dry-run"
            ]),
    )?;
    assert(
        w,
        "guide supplies the stage cursor command",
        report["supervise"]["wait"]
            == json!([
                "zodchi", "flow", "wait", "<run-id>", "--on", "stage", "--after", "<cursor>",
                "--json"
            ]),
    )?;
    assert(
        w,
        "the resume template uses the existing run ID",
        report["recover"]["resume"]
            == json!(["zodchi", "flow", "<workflow>", "--resume", "<run-id>"]),
    )?;

    let (code, plain, _) = help.guide(w, exe, repo, &[])?;
    assert(w, "guide defaults to text", code == 0)?;
    let sections = plain.lines().filter(|line| GUIDE_SECTIONS.contains(line));
    assert(
        w,
        "text has the same six sections",
        sections.eq(GUIDE_SECTIONS),
    )?;
    let mut needles = vec![string(&report["target"]["head"])?.to_owned()];
    for route in routes {
        needles.push(string(&route["purpose"])?.to_owned());
    }
    for command in [
        &report["supervise"]["wait"],
        &report["recover"]["reply"],
        &report["recover"]["resume"],
    ] {
        let args = array(command)?
            .iter()
            .map(string)
            .collect::<io::Result<Vec<_>>>()?;
        needles.push(args.join(" "));
    }
    for needle in needles {
        assert(w, format!("text shows {needle}"), plain.contains(&needle))?;
    }
    assert(
        w,
        "guide omits raw project config",
        !raw.contains("private-plan-value") && !plain.contains("private-plan-value"),
    )?;
    let repo_arg = repo.to_string_lossy();
    let missing = repo.join("missing");
    let missing = missing.to_string_lossy();
    for flags in [
        vec![],
        vec!["--repo"],
        vec!["--repo", &repo_arg, "--repo", &repo_arg],
        vec!["--repo", &repo_arg, "--json", "--json"],
        vec!["--repo", &repo_arg, "--detach"],
        vec!["--repo", &missing],
    ] {
        let mut args = vec!["guide"];
        args.extend_from_slice(&flags);
        let (code, stdout, _) = help.flow(w, exe, &args)?;
        let label = if flags.is_empty() {
            "missing --repo".to_owned()
        } else {
            flags.join(" ")
        };
        assert(
            w,
            format!("guide rejects {label}"),
            code == 1 && stdout.is_empty(),
        )?;
    }
    let broken = w.root.join("guide broken repo");
    fs::create_dir(&broken)?;
    fs::write(broken.join(".git"), "gitdir: missing-git-directory\n")?;
    let (code, stdout, stderr) = help.guide(w, exe, &broken, &["--json"])?;
    assert(
        w,
        "guide rejects an unreadable Git worktree",
        code == 1 && stdout.is_empty(),
    )?;
    assert(
        w,
        "guide identifies the invalid scope",
        stderr.contains("readable Git worktree"),
    )?;
    check_tree(
        w,
        observations,
        repo,
        &initial_repo,
        "repoAfterGuide",
        "guide leaves the repository tree and Git metadata unchanged",
    )?;
    help.home_absent(
        w,
        observations,
        "homeAfterGuide",
        "guide leaves a missing home absent",
    )?;

    let empty = w.root.join("guide empty repo");
    fs::create_dir(&empty)?;
    git(w, &empty, &["init", "-q"])?;
    let empty_before = snapshot(&empty)?;
    let (code, unborn, _) = help.guide(w, exe, &empty, &["--json"])?;
    assert(
        w,
        "guide works in a Git project before the first commit",
        code == 0,
    )?;
    let empty_report: Value = serde_json::from_str(&unborn)?;
    assert(
        w,
        "empty project has no selected commit",
        empty_report["target"].get("head") == Some(&Value::Null),
    )?;
    assert(
        w,
        "empty project has no committed settings",
        array(&empty_report["project"]["settingsAtHead"])?
            .iter()
            .all(|setting| setting["state"] == "absent"),
    )?;
    assert(
        w,
        "all installed domains are enabled by default",
        empty_report["project"]["disabledDomains"] == json!([]),
    )?;
    let (_, repeat, _) = help.guide(w, exe, &empty, &["--json"])?;
    assert(w, "empty project JSON is stable", repeat == unborn)?;
    check_tree(
        w,
        observations,
        &empty,
        &empty_before,
        "emptyRepoAfterGuide",
        "guide leaves the empty Git project unchanged",
    )?;
    help.home_absent(
        w,
        observations,
        "homeAfterEmptyGuide",
        "guide still leaves a missing home absent",
    )?;

    // Use real journal readers without starting model jobs.
    for (id, directory) in [
        ("guide-selected", repo),
        ("guide-unrelated", empty.as_path()),
    ] {
        let resolved = real_path(directory)?;
        seed_guide_run(
            &help.home,
            id,
            json!({"workflow": "code-package", "repo": resolved,
                   "label": "private-journal-label", "inputs": {"args": {"repo": resolved}}}),
            &[json!({"kind": "waiting", "step": "write", "question": "private-journal-question"})],
            None,
        )?;
    }
    let initial_home = snapshot(&help.home)?;
    let (code, with_work, with_work_stderr) = help.guide(w, exe, repo, &["--json"])?;
    assert(
        w,
        "guide succeeds even when work needs attention",
        code == 0,
    )?;
    let work_report: Value = serde_json::from_str(&with_work)?;
    let work = &work_report["work"];
    let (_, work_text, _) = help.guide(w, exe, repo, &[])?;
    for name in ["runs", "attention"] {
        let (expected_code, state_key) = if name == "runs" {
            (0, "status")
        } else {
            (2, "kind")
        };
        let (code, stdout, _) = help.flow(w, exe, &[name, "--repo", &repo_arg])?;
        assert(
            w,
            format!("scoped {name} opens the selected journal"),
            code == expected_code,
        )?;
        let rows: Value = serde_json::from_str(&stdout)?;
        let summaries: Vec<_> = array(&rows)?
            .iter()
            .map(|row| [&row["runId"], &row["workflow"], &row[state_key]])
            .collect();
        assert(
            w,
            format!("scoped {name} reports only the selected waiting run"),
            json!(summaries) == json!([["guide-selected", "code-package", "waiting"]]),
        )?;

        let (code, stdout, _) = help.flow(w, exe, &[name])?;
        assert(
            w,
            format!("unscoped {name} preserves its exit code"),
            code == expected_code,
        )?;
        let rows: Value = serde_json::from_str(&stdout)?;
        assert(
            w,
            format!("unscoped {name} still reads both repositories"),
            sorted_run_ids(&rows)? == ["guide-selected", "guide-unrelated"],
        )?;

        let (code, stdout, _) = help.flow(w, exe, &[name, "--repo", &repo_arg, "--short"])?;
        assert(
            w,
            format!("scoped {name} text preserves its exit code"),
            code == expected_code,
        )?;
        assert(
            w,
            format!("scoped {name} renders the selected run as text"),
            // The text view opens with the printed-at stamp line ("at HH:MM …").
            stdout
                .lines()
                .find(|line| !line.starts_with("at "))
                .is_some_and(|line| {
                    line.starts_with("private-journal-label  guide-selected  code-package  waiting")
                })
                && !stdout.contains("guide-unrelated"),
        )?;

        assert(
            w,
            format!("guide includes the {name} section"),
            work[name].is_object() && report["work"][name].is_object(),
        )?;
        // Match the original's serialized object comparison, including field order.
        let expected_work = json!({
            "command": ["zodchi", "flow", name, "--repo", report["target"]["repo"]],
            "state": "available",
            "items": [{"runId": "guide-selected", "workflow": "code-package", "state": "waiting"}],
        });
        assert(
            w,
            format!("guide reports the scoped {name}"),
            serde_json::to_vec(&work[name])? == serde_json::to_vec(&expected_work)?,
        )?;
        let expected_empty = json!({
            "command": work[name]["command"], "state": "available", "items": [],
        });
        assert(
            w,
            format!("guide distinguishes an empty {name} result from an unavailable reader"),
            serde_json::to_vec(&report["work"][name])? == serde_json::to_vec(&expected_empty)?,
        )?;
        assert(
            w,
            "text shows the matching work item",
            work_text.contains("guide-selected  code-package  waiting"),
        )?;
    }
    let (code, stdout, _) = help.flow(
        w,
        exe,
        &["attention", "--repo", &repo_arg, "--short", "--json"],
    )?;
    assert(
        w,
        "explicit attention JSON preserves the attention exit code",
        code == 2,
    )?;
    let rows: Value = serde_json::from_str(&stdout)?;
    assert(
        w,
        "explicit JSON takes precedence over short text",
        array(&rows)?
            .iter()
            .map(|row| &row["runId"])
            .eq([&json!("guide-selected")]),
    )?;
    let home = help.home.to_string_lossy();
    for output in [&with_work, &with_work_stderr, &work_text] {
        assert(
            w,
            "guide output omits unrelated activity and private journal details",
            [
                "guide-unrelated",
                "private-journal-label",
                "private-journal-question",
                &home,
            ]
            .into_iter()
            .all(|marker| !output.contains(marker)),
        )?;
    }
    check_tree(
        w,
        observations,
        &help.home,
        &initial_home,
        "homeAfterGuideWithWork",
        "guide leaves existing journals and the home unchanged",
    )?;
    check_tree(
        w,
        observations,
        repo,
        &initial_repo,
        "repoAfterGuideWithWork",
        "guide with existing work still leaves the repository unchanged",
    )?;

    check_mixed_guide_work(w, exe, help, repo, &empty, &report["target"]["head"])?;

    let unreadable_help = WorkflowHelp {
        cwd: help.cwd.clone(),
        home: w.root.join("guide-unreadable-home"),
        codex: help.codex.clone(),
    };
    fs::create_dir(&unreadable_help.home)?;
    fs::write(unreadable_help.home.join("flows"), "private-journal-store")?;
    let (code, stdout, _) = unreadable_help.guide(w, exe, repo, &["--json"])?;
    assert(
        w,
        "guide can describe a valid repository when the journal store cannot be read",
        code == 0,
    )?;
    let unreadable: Value = serde_json::from_str(&stdout)?;
    for name in ["runs", "attention"] {
        let section = &unreadable["work"][name];
        assert(
            w,
            format!("guide includes the unavailable {name} section"),
            section.is_object(),
        )?;
        let expected = json!({"command": work[name]["command"], "state": "unavailable"});
        assert(
            w,
            format!("guide marks failed {name} reads as unavailable"),
            serde_json::to_vec(section)? == serde_json::to_vec(&expected)?,
        )?;
    }
    Ok(())
}

fn check_mixed_guide_work(
    w: &mut World,
    exe: &Path,
    help: &WorkflowHelp,
    repo: &Path,
    other: &Path,
    head: &Value,
) -> io::Result<()> {
    let finished = json!({"kind": "finished", "step": "result"});
    let approved = json!({"approved": true});
    for (id, directory, label) in [
        ("selected-candidate", repo, "selected-node"),
        ("foreign-candidate", other, "foreign-node"),
    ] {
        seed_guide_run(
            &help.home,
            id,
            json!({"workflow": "code-package", "repo": real_path(directory)?,
                   "inputs": {"args": {"isolated": true, "label": label}}}),
            std::slice::from_ref(&finished),
            Some(&approved),
        )?;
    }
    seed_guide_run(
        &help.home,
        "mixed-wave",
        json!({"workflow": "wave", "inputs": {"repo": real_path(other)?}}),
        &[
            json!({"kind": "wave-launch-run", "node": "selected", "attempt": 1, "runId": "selected-candidate"}),
            json!({"kind": "wave-launch-intent", "node": "foreign", "attempt": 1, "label": "foreign-node"}),
            json!({"kind": "stop", "stoppedAt": "wave checks"}),
        ],
        None,
    )?;

    for (directory, ids) in [
        (repo, &["guide-selected", "selected-candidate"][..]),
        (
            other,
            &["foreign-candidate", "guide-unrelated", "mixed-wave"][..],
        ),
    ] {
        let directory = directory.to_string_lossy();
        let (code, stdout, _) = help.flow(w, exe, &["runs", "--repo", &directory])?;
        assert(
            w,
            "runs can scope a home with a mixed wave record",
            code == 0,
        )?;
        let rows: Value = serde_json::from_str(&stdout)?;
        assert(
            w,
            "a wave row follows its frozen target and package rows follow their own repositories",
            sorted_run_ids(&rows)?.as_slice() == ids,
        )?;

        let (code, stdout, _) =
            help.flow(w, exe, &["attention", "--repo", &directory, "--json"])?;
        assert(
            w,
            "scoped attention reports the mixed wave's actionable work",
            code == 2,
        )?;
        let rows: Value = serde_json::from_str(&stdout)?;
        assert(
            w,
            "wave ownership does not add rows from another repository",
            sorted_run_ids(&rows)?.as_slice() == ids,
        )?;
        assert(
            w,
            "a wave-owned candidate points to its owner even when the wave row is outside the scope",
            array(&rows)?
                .iter()
                .filter(|row| row["kind"] == "candidate")
                .map(|row| &row["commands"])
                .eq([&json!(["zodchi flow wave status mixed-wave"])]),
        )?;
    }

    let reference = "refs/zodchi/integration/guide-fixture";
    seed_guide_run(
        &help.home,
        "integrated-candidate",
        json!({"workflow": "code-package", "repo": real_path(repo)?,
               "inputs": {"args": {"isolated": true}}}),
        std::slice::from_ref(&finished),
        Some(&approved),
    )?;
    let integration = help.home.join("integrations/guide-fixture");
    fs::create_dir_all(&integration)?;
    write_json(
        &integration.join("state.json"),
        &json!({"reference": reference, "status": "red",
                "integrated": [{"runId": "integrated-candidate", "commit": head}]}),
    )?;
    let (code, stdout, _) = help.flow(
        w,
        exe,
        &["attention", "--repo", &repo.to_string_lossy(), "--json"],
    )?;
    assert(w, "a red integration remains in attention", code == 2)?;
    let rows: Value = serde_json::from_str(&stdout)?;
    assert(
        w,
        "attention opens the integration record when landing would be refused",
        array(&rows)?
            .iter()
            .filter(|row| row["kind"] == "integrated")
            .map(|row| &row["commands"])
            .eq([&json!([format!(
                "zodchi flow integrate --status {reference}"
            )])]),
    )?;

    let (code, stdout, _) = help.guide(w, exe, repo, &["--json"])?;
    assert(w, "guide reports scoped work from a mixed home", code == 0)?;
    let mixed_work: Value = serde_json::from_str(&stdout)?;
    let mut states = array(&mixed_work["work"]["attention"]["items"])?
        .iter()
        .map(|item| Ok((string(&item["runId"])?, string(&item["state"])?)))
        .collect::<io::Result<Vec<_>>>()?;
    states.sort_unstable();
    assert(
        w,
        "guide preserves integrated state and omits other repositories' rows",
        states
            == [
                ("guide-selected", "waiting"),
                ("integrated-candidate", "integrated"),
                ("selected-candidate", "candidate"),
            ],
    )
}

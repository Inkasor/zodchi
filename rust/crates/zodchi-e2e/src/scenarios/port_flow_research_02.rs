use super::{observe, record_flow, Observations};
use crate::{flow_world::FlowWorld, harness::World};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use zodchi_flow_engine::video_media::stamp;

const STEPS: [&str; 3] = ["constraints", "ask q1", "check f1"];
const EXPERT_MODEL: &str = "fixture-expert";
const EXPERT_EFFORT: &str = "medium";

struct Research {
    flow: FlowWorld,
    args: PathBuf,
    decisions: PathBuf,
    private_words: PathBuf,
    executor: Option<PathBuf>,
}

impl Research {
    fn create(w: &mut World) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let request = w.dir.join("request.md");
        let question = w.dir.join("question.md");
        let attachment = w.dir.join("tools.txt");
        let private_words = w.zhome.join("private-words.txt");
        let decisions = w.dir.join("decisions");
        let args = w.dir.join("args.json");
        fs::write(&request, "A shelf for a workshop.\nDENY-THIS-WORD-62")?;
        fs::write(&question, "Where should the shelf supports go?")?;
        fs::write(&attachment, "Width 40 cm.\nA support at either edge.\n")?;
        fs::write(&private_words, "DENY-THIS-WORD-62\n")?;
        write_json(
            &args,
            &json!({
                "repo": flow.repo, "tmp": decisions, "label": "workshop", "request": request,
                "questions": [{"file": question, "title": "Supports"}],
                "attachments": [attachment],
            }),
        )?;
        flow.answer(
            "constraints",
            &json!({"complete": true, "constraints": [
                {"text": "Hold one small box.", "status": "unconfirmed", "decision": ""}
            ]}),
        )?;
        let mut edge = proposal("Use a support at each edge.");
        edge["facts"] = json!([
            {"claim": "The drawing places a support at each edge.", "source": "1-tools.txt:2"}
        ]);
        flow.answer("ask q1", &edge)?;
        flow.answer(
            "check f1",
            &json!({"verdicts": [
                {"id": "F1.1", "verdict": "supported", "note": "Checked the second line."}
            ]}),
        )?;
        Ok(Self {
            flow,
            args,
            decisions,
            private_words,
            executor: None,
        })
    }

    fn command(
        &self,
        w: &mut World,
        exe: &Path,
        argv: &[&str],
        extra: &[(&str, &str)],
    ) -> io::Result<(i32, Option<Value>)> {
        let argv: Vec<_> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let mut overrides = Vec::new();
        let executor = self.executor.as_ref().map(|path| path.to_string_lossy());
        if let Some(executor) = &executor {
            overrides.push(("ZODCHI_CODEX_BIN", executor.as_ref()));
        }
        overrides.extend_from_slice(extra);
        self.flow.command(w, exe, &argv, &overrides)
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        cut: Option<&str>,
    ) -> io::Result<(i32, Option<Value>)> {
        self.command(
            w,
            exe,
            &["research", "--args", &self.args.to_string_lossy()],
            cut.map(|step| ("ZODCHI_FLOW_CUT", step)).as_slice(),
        )
    }

    fn resume(
        &self,
        w: &mut World,
        exe: &Path,
        id: &str,
        overrides: &[(&str, &str)],
    ) -> io::Result<(i32, Option<Value>)> {
        self.command(w, exe, &["research", "--resume", id], overrides)
    }

    fn add_private_words(&self, words: &str) -> io::Result<()> {
        OpenOptions::new()
            .append(true)
            .open(&self.private_words)?
            .write_all(words.as_bytes())
    }
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn proposal(text: &str) -> Value {
    json!({
        "items": [{"text": text, "group": "Supports", "replaces": []}],
        "assumptions": [], "facts": [],
    })
}

fn assert(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    w.assertion(name.into(), passed)
}

fn has_text(reply: &Option<Value>, field: &str, text: &str) -> bool {
    reply
        .as_ref()
        .and_then(|value| value.get(field))
        .and_then(Value::as_str)
        .is_some_and(|value| value.contains(text))
}

fn field<'a>(reply: &'a Option<Value>, field: &str) -> Option<&'a Value> {
    reply.as_ref().and_then(|value| value.get(field))
}

fn waiting(code: i32, reply: &Option<Value>) -> bool {
    code == 2 && field(reply, "status").and_then(Value::as_str) == Some("waiting")
}

fn visible_run(w: &World, observations: &mut Observations) -> io::Result<String> {
    let mut entries = fs::read_dir(w.zhome.join("flows"))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    let id = entries
        .into_iter()
        .next()
        .and_then(|name| name.into_string().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no visible research run ID"))?;
    observe(w, observations, "runId", json!(id));
    Ok(id)
}

fn observe_steps(
    w: &World,
    observations: &mut Observations,
    name: &str,
    fixture: &Research,
    sort: bool,
) -> io::Result<Vec<String>> {
    let mut steps = fixture.flow.steps()?;
    if sort {
        steps.sort();
    }
    observe(w, observations, name, json!(steps));
    Ok(steps)
}

fn until<T>(what: &str, mut probe: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = probe()? {
            return Ok(value);
        }
        if Instant::now() > deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {what}"),
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Disconnect {
    HeldTurn,
    BeforeInitialize,
}

struct CutResearch {
    fixture: Research,
    id: String,
    first_key: String,
}

impl CutResearch {
    fn events(&self, w: &World) -> io::Result<Vec<Value>> {
        let path = w.zhome.join("flows").join(&self.id).join("events.jsonl");
        fs::read_to_string(path)?
            .trim()
            .split('\n')
            .map(|line| serde_json::from_str(line).map_err(Into::into))
            .collect()
    }

    fn resume(&self, w: &mut World, exe: &Path) -> io::Result<(i32, Option<Value>)> {
        self.fixture.resume(w, exe, &self.id, &[])
    }
}

fn observe_events(w: &World, observations: &mut Observations, name: &str, events: &[Value]) {
    let sequence: Vec<_> = events
        .iter()
        .map(|event| {
            json!({
                "kind": event["kind"], "step": event["step"], "key": event["key"],
                "model": event["model"], "effort": event["effort"],
            })
        })
        .collect();
    observe(w, observations, name, json!(sequence));
}

fn cut_with_final(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    disconnect: Disconnect,
) -> io::Result<CutResearch> {
    let mut fixture = Research::create(w)?;
    let mut args = read_json(&fixture.args)?;
    args["models"] = json!({"researchExpert": {"candidates": [
        {"provider": "codex", "model": EXPERT_MODEL, "effort": EXPERT_EFFORT}
    ]}});
    let question = args["questions"][0]["file"].clone();
    args["questions"]
        .as_array_mut()
        .expect("fixture questions are an array")
        .extend([
            json!({"file": question, "title": "Second"}),
            json!({"file": question, "title": "Third"}),
        ]);
    write_json(&fixture.args, &args)?;

    // The adapter changes only the first expert's transport. The existing Flow
    // protocol fixture still handles account probes, peers and retry attempts.
    let release = w.dir.join("disconnect");
    let executor = w.dir.join("disconnect-expert.mjs");
    let protocol = w.checkout()?.join("scripts/e2e/fake-codex-flow.mjs");
    let before_initialize = disconnect == Disconnect::BeforeInitialize;
    fs::write(
        &executor,
        format!(
            r#"import fs from "node:fs";
import path from "node:path";
import {{ pathToFileURL }} from "node:url";
if (path.basename(process.cwd()).endsWith("-ask-q1")) {{
  if ({before_initialize}) process.exit(1);
  setInterval(() => {{ if (fs.existsSync({release_arg})) process.exit(1); }}, 25).unref();
}}
await import(pathToFileURL({protocol_arg}).href);
"#,
            release_arg = serde_json::to_string(&release)?,
            protocol_arg = serde_json::to_string(&protocol)?,
        ),
    )?;
    fixture.executor = Some(executor);
    if disconnect == Disconnect::HeldTurn {
        fixture.flow.answer("ask q1", &json!({"flowHang": true}))?;
    }
    fixture.flow.answer("ask q2", &proposal("Add a bracket."))?;

    let mut released = false;
    let outcome = (|| -> io::Result<CutResearch> {
        let (code, _) = fixture.start(w, exe, Some("submit ask q2"))?;
        assert(w, "cut after the second expert submission", code == 75)?;
        let id = visible_run(w, observations)?;
        let first_key = format!("flow-{id}-ask-q1");
        let second_key = format!("flow-{id}-ask-q2");
        let cut = CutResearch {
            fixture,
            id,
            first_key,
        };
        let before = cut.events(w)?;
        observe_events(w, observations, "eventsAfterSecondSubmission", &before);
        let intents: Vec<_> = before
            .iter()
            .filter(|event| {
                event["kind"] == "intent"
                    && event["step"]
                        .as_str()
                        .is_some_and(|step| step.starts_with("ask q"))
            })
            .collect();
        let keys: Vec<_> = intents.iter().map(|event| event["key"].as_str()).collect();
        assert(
            w,
            "each expert has a separate durable key",
            keys == [Some(cut.first_key.as_str()), Some(second_key.as_str())],
        )?;
        assert(
            w,
            "the second submission precedes collection of the first answer",
            before.iter().any(|event| {
                event["kind"] == "submitted" && event["key"] == cut.first_key.as_str()
            }) && !before
                .iter()
                .any(|event| event["kind"] == "done" && event["step"] == "ask q1"),
        )?;
        assert(
            w,
            "both expert intents use the operator's model selection",
            intents
                .iter()
                .all(|event| event["model"] == EXPERT_MODEL && event["effort"] == EXPERT_EFFORT),
        )?;

        let peer = until("the peer's fake expert turn started", || {
            Ok(cut
                .fixture
                .flow
                .steps()?
                .into_iter()
                .find(|step| step == "ask q2"))
        })?;
        observe(w, observations, "peerTurn", json!(peer));
        let final_path = cut
            .fixture
            .flow
            .repo
            .join(".agent-tmp/gateway")
            .join(&cut.first_key)
            .join("final.json");
        if disconnect == Disconnect::HeldTurn {
            until("the first expert entered its held turn", || {
                Ok(cut
                    .fixture
                    .flow
                    .steps()?
                    .into_iter()
                    .find(|step| step == "ask q1"))
            })?;
            observe_steps(w, observations, "stepsBeforeDisconnect", &cut.fixture, true)?;
            let final_exists = final_path.try_exists()?;
            observe(
                w,
                observations,
                "finalBeforeDisconnect",
                json!(final_exists),
            );
            assert(
                w,
                "both experts received turns before the first job ended",
                !final_exists,
            )?;
            fs::write(&release, "")?;
            released = true;
        }
        until("the fake expert job is final", || {
            Ok(final_path.try_exists()?.then_some(()))
        })?;
        let final_state = read_json(&final_path)?;
        observe(
            w,
            observations,
            "firstExpertFinal",
            json!({
                "status": final_state["status"],
                "turnRequested": final_state.get("turnRequestedAt").map(|at| !at.is_null()),
                "turnStarted": final_state.get("turnStartedAt").map(|at| !at.is_null()),
            }),
        );
        if before_initialize {
            assert(
                w,
                "the gateway recorded a transport failure before requesting a turn",
                final_state["status"] == "failed"
                    && final_state.get("turnRequestedAt") == Some(&Value::Null)
                    && final_state.get("turnStartedAt") == Some(&Value::Null),
            )?;
            let steps = observe_steps(
                w,
                observations,
                "stepsAfterFailedTransport",
                &cut.fixture,
                true,
            )?;
            assert(
                w,
                "the failed transport never received a turn",
                !steps.iter().any(|step| step == "ask q1"),
            )?;
        } else {
            assert(
                w,
                "losing the live transport leaves the gateway outcome unknown",
                final_state["status"] == "unknown"
                    && final_state["turnRequestedAt"]
                        .as_str()
                        .is_some_and(|at| !at.is_empty()),
            )?;
        }
        Ok(cut)
    })();
    if disconnect == Disconnect::HeldTurn && !released {
        // Release even when an assertion or probe fails while the worker is held.
        if let Err(error) = fs::write(&release, "") {
            return match outcome {
                Ok(_) => Err(error),
                Err(original) => Err(io::Error::new(
                    original.kind(),
                    format!(
                        "{original}; could not write disconnect marker {}: {error}",
                        release.display()
                    ),
                )),
            };
        }
    }
    outcome
}

pub fn flow_research_unknown(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-research-unknown",
        "flow-research-unknown-outcome",
        |w, exe, observations| {
            let unknown = cut_with_final(w, exe, observations, Disconnect::HeldTurn)?;
            unknown.fixture.add_private_words("Second\n1-tools.txt\n")?;
            let (code, stopped) = unknown.resume(w, exe)?;
            assert(
                w,
                "the unknown outcome retains its key",
                code == 2
                    && field(&stopped, "jobKey").and_then(Value::as_str)
                        == Some(unknown.first_key.as_str()),
            )?;
            assert(
                w,
                "the recorded result identifies the unknown outcome",
                has_text(&stopped, "reason", "unknown"),
            )?;
            let stopped_events = unknown.events(w)?;
            observe_events(w, observations, "eventsAfterUnknownStop", &stopped_events);
            assert(
                w,
                "the peer's successful result is durable",
                stopped_events
                    .iter()
                    .any(|event| event["kind"] == "done" && event["step"] == "ask q2"),
            )?;
            assert(
                w,
                "no later wave starts",
                !stopped_events.iter().any(|event| event["step"] == "ask q3"),
            )?;
            let receipt = unknown.events(w)?;
            let (_, resumed) = unknown.resume(w, exe)?;
            assert(
                w,
                "resume returns the recorded terminal outcome",
                serde_json::to_vec(&resumed)? == serde_json::to_vec(&stopped)?,
            )?;
            let (code, _) = unknown.fixture.command(
                w,
                exe,
                &["research", "--resume", &unknown.id, "--rerun", "ask q1"],
                &[],
            )?;
            assert(w, "rerun is refused", code != 0)?;
            let events = unknown.events(w)?;
            observe_events(w, observations, "eventsAfterRerunRefusal", &events);
            assert(
                w,
                "resume and rerun leave the stopped journal intact",
                serde_json::to_vec(&events)? == serde_json::to_vec(&receipt)?,
            )?;
            let steps = observe_steps(
                w,
                observations,
                "stepsAfterRerunRefusal",
                &unknown.fixture,
                true,
            )?;
            assert(
                w,
                "neither expert is asked again",
                steps == ["ask q1", "ask q2", "constraints"],
            )?;

            *w = w.next_fixture("flow-research-private-retry")?;
            let denied = cut_with_final(w, exe, observations, Disconnect::BeforeInitialize)?;
            denied.fixture.add_private_words("1-tools.txt\n")?;
            let (code, blocked) = denied.resume(w, exe)?;
            assert(
                w,
                "the failed expert keeps its original key",
                code == 2
                    && field(&blocked, "jobKey").and_then(Value::as_str)
                        == Some(denied.first_key.as_str()),
            )?;
            assert(
                w,
                "the new rule blocks retrying the saved prompt",
                has_text(&blocked, "reason", "privacy at ask q1"),
            )?;
            let events = denied.events(w)?;
            observe_events(w, observations, "eventsAfterPrivateRetry", &events);
            assert(
                w,
                "the peer is collected before the retry decision",
                events
                    .iter()
                    .any(|event| event["kind"] == "done" && event["step"] == "ask q2"),
            )?;
            let intents: Vec<_> = events
                .iter()
                .filter(|event| event["kind"] == "intent")
                .map(|event| event["step"].as_str())
                .collect();
            assert(
                w,
                "no retry or later wave is submitted",
                intents == [Some("constraints"), Some("ask q1"), Some("ask q2")],
            )?;
            let steps = observe_steps(
                w,
                observations,
                "stepsAfterPrivateRetry",
                &denied.fixture,
                true,
            )?;
            assert(
                w,
                "no model receives the denied retry",
                steps == ["ask q2", "constraints"],
            )?;

            *w = w.next_fixture("flow-research-private-submission")?;
            let fresh = Research::create(w)?;
            let (code, _) = fresh.start(w, exe, Some("submit constraints"))?;
            assert(w, "cut before the first expert submission", code == 75)?;
            let id = visible_run(w, observations)?;
            fresh.add_private_words("1-tools.txt\n")?;
            let (code, refused) = fresh.resume(w, exe, &id, &[])?;
            assert(
                w,
                "a newly private attachment alias blocks the first expert intent",
                code == 2
                    && field(&refused, "stoppedAt").and_then(Value::as_str) == Some("ask q1")
                    && field(&refused, "jobKey") == Some(&Value::Null),
            )?;
            assert(
                w,
                "the refusal identifies the private alias",
                has_text(&refused, "reason", "attachment alias"),
            )?;
            let steps = observe_steps(
                w,
                observations,
                "stepsAfterPrivateSubmission",
                &fresh,
                false,
            )?;
            assert(
                w,
                "only the previously submitted turn runs",
                steps == ["constraints"],
            )?;

            *w = w.next_fixture("flow-research-before-turn")?;
            let retry = cut_with_final(w, exe, observations, Disconnect::BeforeInitialize)?;
            retry
                .fixture
                .flow
                .answer("ask q3", &proposal("Use a level."))?;
            let (code, ready) = retry.resume(w, exe)?;
            assert(
                w,
                "a before-turn failure may be retried",
                waiting(code, &ready),
            )?;
            let retry_key = format!("{}-r2", retry.first_key);
            let retry_exists = retry
                .fixture
                .flow
                .repo
                .join(".agent-tmp/gateway")
                .join(&retry_key)
                .try_exists()?;
            observe(w, observations, "retryJobExists", json!(retry_exists));
            assert(w, "the retry uses a new key", retry_exists)?;
            let events = retry.events(w)?;
            observe_events(w, observations, "eventsAfterEligibleRetry", &events);
            let keys: Vec<_> = events
                .iter()
                .filter(|event| event["kind"] == "intent" && event["step"] == "ask q1")
                .map(|event| event["key"].as_str())
                .collect();
            assert(
                w,
                "only the eligible failed attempt receives a retry",
                keys == [Some(retry.first_key.as_str()), Some(retry_key.as_str())],
            )?;
            let steps = observe_steps(
                w,
                observations,
                "stepsAfterEligibleRetry",
                &retry.fixture,
                true,
            )?;
            assert(
                w,
                "recovery collects the original peer",
                steps.iter().filter(|step| *step == "ask q2").count() == 1,
            )
        },
    )
}

fn sha256(path: &Path) -> io::Result<String> {
    let stamp = stamp(path).map_err(io::Error::other)?;
    stamp["sha256"].as_str().map(str::to_owned).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "artifact stamp has no SHA-256 digest",
        )
    })
}

pub fn flow_research_legacy(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-research-legacy",
        "flow-research-legacy",
        |w, exe, observations| {
            let legacy = Research::create(w)?;
            let round = legacy.decisions.join("rounds/1");
            fs::create_dir_all(&round)?;
            fs::write(round.join("list.json"), "{}\n")?;
            let (code, stopped) = legacy.start(w, exe, None)?;
            assert(w, "a pending list prevents a new round", code == 2)?;
            assert(
                w,
                "the refusal explains the legacy list",
                has_text(&stopped, "refused", "pending legacy list"),
            )?;
            let steps = observe_steps(w, observations, "stepsAfterPendingList", &legacy, false)?;
            assert(w, "no model turn was submitted", steps.is_empty())?;

            *w = w.next_fixture("flow-research-legacy-inconsistent-reply")?;
            let old = Research::create(w)?;
            let round = old.decisions.join("rounds/1");
            fs::create_dir_all(&round)?;
            let ledger = old.decisions.join("decisions.json");
            let markdown = old.decisions.join("decisions.md");
            let receipt_path = round.join("reply.json");
            write_json(
                &ledger,
                &json!({"version": 1, "appliedRounds": [1], "entries": []}),
            )?;
            fs::write(&markdown, "Prior decisions\n")?;
            write_json(
                &receipt_path,
                &json!({"outcome": {"decisionsSha256": "different", "decisionsMdSha256": "different"}}),
            )?;
            let (code, inconsistent) = old.start(w, exe, None)?;
            assert(
                w,
                "an inconsistent legacy reply prevents opening a new round",
                code == 2,
            )?;
            assert(
                w,
                "the refusal identifies the inconsistent receipt",
                has_text(&inconsistent, "refused", "legacy reply"),
            )?;
            let steps = observe_steps(w, observations, "stepsAfterInconsistentReply", &old, false)?;
            assert(
                w,
                "the receipt is checked before any model turn",
                steps.is_empty(),
            )?;

            let receipt = serde_json::to_vec(&json!({"outcome": {
                "decisionsSha256": sha256(&ledger)?, "decisionsMdSha256": sha256(&markdown)?,
            }}))?;
            fs::write(&receipt_path, &receipt)?;
            observe(
                w,
                observations,
                "legacyReplyBeforeNextRound",
                json!(fs::read(&receipt_path)?),
            );
            let (code, resumed) = old.start(w, exe, None)?;
            assert(
                w,
                "a matching legacy reply allows the next round",
                waiting(code, &resumed)
                    && field(&resumed, "round").and_then(Value::as_u64) == Some(2),
            )?;
            let actual = fs::read(&receipt_path)?;
            observe(w, observations, "legacyReplyAfterNextRound", json!(actual));
            assert(w, "the legacy owner reply is preserved", actual == receipt)
        },
    )
}

pub fn flow_research_lock_cuts(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-research-lock-cuts",
        "flow-research-lock-research-lock-prepared",
        |w, exe, observations| {
            for cut in ["research lock prepared", "research lock published"] {
                if cut == "research lock published" {
                    *w = w.next_fixture("flow-research-lock-research-lock-published")?;
                }
                let fixture = Research::create(w)?;
                let (code, _) = fixture.start(w, exe, Some(cut))?;
                assert(w, &format!("cut at {cut}"), code == 75)?;
                let id = visible_run(w, observations)?;
                let (code, ready) = fixture.resume(w, exe, &id, &[])?;
                assert(w, &format!("resume after {cut}"), waiting(code, &ready))?;
                let steps =
                    observe_steps(w, observations, "stepsAfterLockRecovery", &fixture, false)?;
                assert(w, "each model turn runs once", steps == STEPS)?;
            }

            *w = w.next_fixture("flow-research-lock-release")?;
            let fixture = Research::create(w)?;
            let (code, ready) = fixture.start(w, exe, None)?;
            assert(w, "the list is ready for a reply", waiting(code, &ready))?;
            let id = field(&ready, "runId")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "waiting research has no runId")
                })?;
            observe(w, observations, "runId", json!(id));
            let reply = w.dir.join("reply.json");
            write_json(&reply, &json!([{"n": 1, "verdict": "accept"}]))?;
            observe(w, observations, "ownerReply", json!(fs::read(&reply)?));
            let (code, _) = fixture.command(
                w,
                exe,
                &["reply", id, "--file", &reply.to_string_lossy()],
                &[],
            )?;
            assert(w, "record the decision", code == 0)?;
            let (code, _) =
                fixture.resume(w, exe, id, &[("ZODCHI_FLOW_CUT", "research lock released")])?;
            assert(
                w,
                "cut after releasing the lock and recording the result",
                code == 75,
            )?;
            let (code, done) = fixture.resume(w, exe, id, &[])?;
            assert(
                w,
                "recover the recorded result after lock removal",
                code == 0 && field(&done, "runId").and_then(Value::as_str) == Some(id),
            )?;
            let ledger = read_json(&fixture.decisions.join("decisions.json"))?;
            let entries = ledger["entries"].as_array().map(Vec::len);
            observe(
                w,
                observations,
                "decisionsAfterLockRelease",
                json!({"appliedRounds": ledger["appliedRounds"], "entryCount": entries}),
            );
            assert(
                w,
                "the decision is applied exactly once",
                ledger["appliedRounds"] == json!([1]) && entries == Some(1),
            )?;
            let steps = observe_steps(w, observations, "stepsAfterLockRelease", &fixture, false)?;
            assert(w, "no model turn is repeated", steps == STEPS)
        },
    )
}

pub fn flow_research_config_pin(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-research-config-pin",
        "flow-research-config-pin",
        |w, exe, observations| {
            let fixture = Research::create(w)?;
            let (code, _) = fixture.start(w, exe, Some("submit constraints"))?;
            assert(w, "cut after the first submission", code == 75)?;
            let id = visible_run(w, observations)?;
            let different_codex = w.dir.join("different-codex");
            let (code, changed) = fixture.resume(
                w,
                exe,
                &id,
                &[("ZODCHI_CODEX_BIN", &different_codex.to_string_lossy())],
            )?;
            assert(
                w,
                "a different executor stops the run",
                code == 2
                    && field(&changed, "stoppedAt").and_then(Value::as_str) == Some("constraints"),
            )?;
            assert(
                w,
                "the stop explains the configuration change",
                has_text(&changed, "reason", "configuration changed"),
            )?;
            // Constraints was submitted before the cut and can still be in flight.
            let received_expert = fixture.flow.steps()?.iter().any(|step| step == "ask q1");
            observe(
                w,
                observations,
                "expertTurnAfterExecutorChange",
                json!(received_expert),
            );
            assert(
                w,
                "no later model turn receives the saved material",
                !received_expert,
            )
        },
    )
}

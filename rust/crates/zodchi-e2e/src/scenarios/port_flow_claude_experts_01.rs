use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub fn flow_branch_review_claude(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-branch-review-claude";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let expert = ClaudeExpert::create(w)?;
            let f = &expert.flow;
            fs::write(f.repo.join("src/math.mjs"), FIXED)?;
            git(&f.repo, &["add", "--", "src/math.mjs"])?;
            fixture_commit(&f.repo, &["-qm", "Fix clamp for review"])?;
            expert.answer("review", &FlowWorld::review("approved", vec![]))?;
            let args = w.dir.join("args.json");
            write_json(
                &args,
                &json!({
                    "repo": f.repo, "base": f.base, "label": "review", "author": ["codex/opus"],
                    "models": {"reviewer": opus()},
                }),
            )?;

            let (code, _) = expert.command(
                w,
                exe,
                &["branch-review", "--args", &args.to_string_lossy()],
                Some("submit review"),
            )?;
            w.assertion(
                "the engine was cut after Claude saved its result".into(),
                code == 75,
            )?;
            let id = expert.first_run()?;
            let run = expert.flows.join(&id);
            observe(w, observations, "runIdAfterCut", json!(id));
            let intent = claude_intent(w, observations, &run, "review", "reviewIntentsAfterCut")?;
            let receipt = read_json(
                &run.join("claude")
                    .join(field(&intent, "key")?)
                    .join("final.json"),
            )?;
            observe(
                w,
                observations,
                "reviewReceiptAfterCut",
                json!({"status": receipt["status"], "account": receipt["account"]}),
            );
            w.assertion(
                "the original Claude job has a successful receipt".into(),
                receipt["status"] == "succeeded",
            )?;
            let review_done = read_jsonl(&run.join("events.jsonl"))?
                .iter()
                .any(|row| row["kind"] == "done" && row["step"] == "review");
            observe(w, observations, "reviewDoneAfterCut", json!(review_done));
            w.assertion(
                "the cut precedes the step's done event".into(),
                !review_done,
            )?;

            let (code, resumed) =
                expert.command(w, exe, &["branch-review", "--resume", &id], None)?;
            w.assertion(
                "the original review finishes".into(),
                code == 0 && resumed["runId"] == id && resumed["verdict"] == "approved",
            )?;
            let account = receipt["account"]
                .as_str()
                .and_then(|s| s.strip_prefix("claude-"));
            w.assertion(
                "the receipt names the account pinned at the gate".into(),
                account.is_some_and(|hash| {
                    hash.len() == 16
                        && hash
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                }) && resumed["models"]["reviewer"]["account"] == receipt["account"],
            )?;
            claude_intent(w, observations, &run, "review", "reviewIntentsAfterResume")?;
            let turns = expert.turns()?;
            observe(w, observations, "executorStepsAfterResume", turns.clone());
            w.assertion(
                "resume spent no second turn".into(),
                turns == json!([["preflight", "review"], []]),
            )?;
            let calls = expert.calls()?;
            let prompt = calls
                .get(1)
                .and_then(|row| row.get("prompt"))
                .unwrap_or(&Value::Null);
            observe(w, observations, "reviewPrompt", prompt.clone());
            w.assertion(
                "Claude saw the committed change".into(),
                prompt
                    .as_str()
                    .is_some_and(|text| text.contains("Math.max(lo, x)")),
            )
        },
    )
}

pub fn flow_research_claude(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    const PRIVATE_WORD: &str = "WITHHOLD-RESEARCH-741";
    const PROPOSAL: &str = "Use one support at each edge.";

    let scenario = "flow-research-claude";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let expert = ClaudeExpert::create(w)?;
            let f = &expert.flow;
            let request = w.dir.join("request.md");
            let question = w.dir.join("question.md");
            let attachment = w.dir.join("drawing.txt");
            let decisions = w.dir.join("decisions");
            let denylist = w.zhome.join("private-words.txt");
            fs::write(&denylist, format!("{PRIVATE_WORD}\n"))?;
            fs::write(&request, format!("Plan a workshop shelf.\n{PRIVATE_WORD}"))?;
            fs::write(&question, "Where should the supports go?")?;
            fs::write(
                &attachment,
                "Width 40 cm.\nSupports are shown at the edges.\n",
            )?;
            let args = w.dir.join("args.json");
            write_json(
                &args,
                &json!({
                    "repo": f.repo, "tmp": decisions, "label": "shelf", "request": request,
                    "questions": [{"file": question, "title": "Supports"}],
                    "attachments": [attachment], "models": {"researchExpert": opus()},
                }),
            )?;
            f.answer("constraints", &json!({"complete": true, "constraints": []}))?;
            expert.answer(
            "ask q1",
            &json!({
                "items": [{"text": PROPOSAL, "group": "Supports", "replaces": []}],
                "assumptions": [],
                "facts": [{"claim": "The drawing places a support at each edge.", "source": "1-drawing.txt:2"}],
            }),
        )?;
            f.answer(
            "check f1",
            &json!({"verdicts": [{"id": "F1.1", "verdict": "supported", "note": "The drawing agrees."}]}),
        )?;

            let (code, _) = expert.command(
                w,
                exe,
                &["research", "--args", &args.to_string_lossy()],
                Some("submit constraints"),
            )?;
            w.assertion(
                "the engine was cut before asking the expert".into(),
                code == 75,
            )?;
            let id = expert.first_run()?;
            observe(w, observations, "runIdAfterCut", json!(id));
            fs::write(&denylist, "")?;
            let remark = w.dir.join("remark.txt");
            let decisions_path = decisions.to_string_lossy();
            fs::write(
                &remark,
                format!(
                    "Use the smaller drawing.\n{PRIVATE_WORD}\nResearch folder {decisions_path}"
                ),
            )?;
            let (code, _) = expert.command(
                w,
                exe,
                &["remark", &id, "--file", &remark.to_string_lossy()],
                None,
            )?;
            w.assertion(
                "an owner remark arrives before the expert call".into(),
                code == 0,
            )?;

            let (code, ready) = expert.command(w, exe, &["research", "--resume", &id], None)?;
            w.assertion(
                "the Claude answer reaches the owner".into(),
                code == 2 && ready["status"] == "waiting",
            )?;
            let run = expert.flows.join(&id);
            let intent = claude_intent(
                w,
                observations,
                &run,
                "ask q1",
                "questionIntentsAfterResume",
            )?;
            let stored = read_json(&run.join(field(&intent, "request")?))?;
            let calls = expert.calls()?;
            let question_call = calls
                .iter()
                .find(|row| row["step"] == "ask q1")
                .unwrap_or(&Value::Null);
            for (name, prompt) in [
                ("storedQuestionPrompt", &stored["prompt"]),
                ("sentQuestionPrompt", &question_call["prompt"]),
            ] {
                observe(w, observations, name, prompt.clone());
                let prompt = prompt.as_str();
                w.assertion(
                    "the request includes the screened owner remark".into(),
                    prompt.is_some_and(|text| {
                        text.contains("Use the smaller drawing.") && text.contains("<research>")
                    }),
                )?;
                w.assertion(
                    "pinned privacy rules still cover the owner remark".into(),
                    prompt.is_some_and(|text| {
                        !text.contains(PRIVATE_WORD) && !text.contains(decisions_path.as_ref())
                    }),
                )?;
            }

            let reply = w.dir.join("reply.json");
            write_json(&reply, &json!([{"n": 1, "verdict": "accept"}]))?;
            let (code, _) = expert.command(
                w,
                exe,
                &["reply", &id, "--file", &reply.to_string_lossy()],
                None,
            )?;
            w.assertion("the owner accepts the Claude proposal".into(), code == 0)?;
            let (code, completed) = expert.command(w, exe, &["research", "--resume", &id], None)?;
            w.assertion(
                "the round finishes".into(),
                code == 0 && completed["approved"] == true,
            )?;
            let ledger = read_json(&decisions.join("decisions.json"))?;
            let entry = &ledger["entries"][0];
            let accepted_proposal = json!([entry["state"], entry["text"]]);
            observe(
                w,
                observations,
                "firstLedgerEntry",
                accepted_proposal.clone(),
            );
            w.assertion(
                "the proposal from the Claude expert reaches the ledger".into(),
                accepted_proposal == json!(["accepted", PROPOSAL]),
            )?;
            let turns = expert.turns()?;
            observe(w, observations, "executorStepsAfterApproval", turns.clone());
            w.assertion(
                "each role goes to the pinned executor once".into(),
                turns == json!([["preflight", "ask q1"], ["constraints", "check f1"]]),
            )
        },
    )
}

struct ClaudeExpert {
    flow: FlowWorld,
    home: PathBuf,
    fake: PathBuf,
    flows: PathBuf,
}

impl ClaudeExpert {
    fn create(w: &mut World) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let home = w.dir.join("claude-home");
        fs::create_dir_all(home.join("answers"))?;
        write_json(&home.join("fake-auth.json"), &json!({}))?;
        write_json(&w.zhome.join("flow.json"), &json!({"claude": true}))?;
        Ok(Self {
            flow,
            home,
            fake: w.checkout()?.join("scripts/e2e/fake-claude.mjs"),
            flows: w.zhome.join("flows"),
        })
    }

    fn command(
        &self,
        w: &mut World,
        exe: &Path,
        args: &[&str],
        cut: Option<&str>,
    ) -> io::Result<(i32, Value)> {
        let fake = self.fake.to_string_lossy();
        let home = self.home.to_string_lossy();
        let mut env = vec![
            ("ZODCHI_CLAUDE_BIN", fake.as_ref()),
            ("FAKE_CLAUDE_HOME", home.as_ref()),
        ];
        if let Some(step) = cut {
            env.push(("ZODCHI_FLOW_CUT", step));
        }
        let argv: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let (code, result) = self.flow.command(w, exe, &argv, &env)?;
        Ok((code, result.unwrap_or(Value::Null)))
    }

    fn answer(&self, step: &str, answer: &Value) -> io::Result<()> {
        let file = self
            .home
            .join("answers")
            .join(format!("{}.json", step.replace(' ', "-")));
        write_json(&file, answer)
    }

    fn first_run(&self) -> io::Result<String> {
        let entries = fs::read_dir(&self.flows)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        entries
            .into_iter()
            .min()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no flow run after the cut"))?
            .into_string()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "flow run ID is not UTF-8"))
    }

    fn calls(&self) -> io::Result<Vec<Value>> {
        Ok(read_jsonl(&self.home.join("calls.jsonl"))?
            .into_iter()
            .filter(|row| row["kind"] == "call")
            .collect())
    }

    fn turns(&self) -> io::Result<Value> {
        let calls = self.calls()?;
        let steps: Vec<_> = calls.iter().map(|row| &row["step"]).collect();
        Ok(json!([steps, self.flow.steps()?]))
    }
}

fn claude_intent(
    w: &mut World,
    observations: &mut Observations,
    run: &Path,
    step: &str,
    checkpoint: &str,
) -> io::Result<Value> {
    let intents: Vec<_> = read_jsonl(&run.join("events.jsonl"))?
        .into_iter()
        .filter(|event| event["kind"] == "intent" && event["step"] == step)
        .collect();
    let observed: Vec<_> = intents.iter().map(|intent| {
        json!({
            "key": intent["key"], "request": intent["request"],
            "executor": intent["executor"], "model": intent["model"], "effort": intent["effort"],
        })
    }).collect();
    observe(w, observations, checkpoint, json!(observed));
    w.assertion(
        "the step has one intent naming the Claude executor, model and effort".into(),
        matches!(intents.as_slice(), [intent] if intent["executor"] == "claude"
            && intent["model"] == "opus" && intent["effort"] == "high"),
    )?;
    intents
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("missing Claude intent"))
}

fn opus() -> Value {
    json!({"candidates": [{"provider": "claude", "model": "opus", "effort": "high"}]})
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key].as_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("missing string field {key}"),
        )
    })
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn read_jsonl(path: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).map_err(io::Error::from))
        .collect()
}

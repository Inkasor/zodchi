use super::{observe, record_flow, Observations};
use crate::{
    flow_world::FlowWorld,
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

const PRIVATE_WORD: &str = "DENY-THIS-WORD-62";
const PROPOSAL: &str = "Use a support at each edge.";
const VISIBLE_CLAIM: &str = "The drawing places a support at each edge.";
const WITHHELD_CLAIM: &str = "The browser stores the access token in an httpOnly cookie.";
const WITHHELD_REASON: &str = "The fact checker did not receive the complete claim.";
const NORMAL_STEPS: [&str; 3] = ["constraints", "ask q1", "check f1"];

struct Research {
    flow: FlowWorld,
    args: PathBuf,
    tmp: PathBuf,
}

impl Research {
    fn create(w: &mut World, proposal: &str) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let tmp = w.dir.join("decisions");
        let request = w.dir.join("request.md");
        let question = w.dir.join("question.md");
        let attachment = w.dir.join("tools.txt");
        fs::write(&request, format!("A shelf for a workshop.\n{PRIVATE_WORD}"))?;
        fs::write(&question, "Where should the shelf supports go?")?;
        fs::write(&attachment, "Width 40 cm.\nA support at either edge.\n")?;
        fs::write(
            w.zhome.join("private-words.txt"),
            format!("{PRIVATE_WORD}\n"),
        )?;
        let args = w.dir.join("args.json");
        write_json(
            &args,
            &json!({
                "repo": flow.repo, "tmp": tmp, "label": "workshop", "request": request,
                "questions": [{"file": question, "title": "Supports"}], "attachments": [attachment],
            }),
        )?;
        flow.answer(
            "constraints",
            &json!({
                "complete": true,
                "constraints": [{"text": "Hold one small box.", "status": "unconfirmed", "decision": ""}],
            }),
        )?;
        flow.answer(
            "ask q1",
            &expert(
                vec![item(proposal, "Supports")],
                vec![fact(VISIBLE_CLAIM, "1-tools.txt:2")],
            ),
        )?;
        flow.answer("check f1", &json!({"verdicts": [supported()]}))?;
        Ok(Self { flow, args, tmp })
    }

    fn command(
        &self,
        w: &mut World,
        exe: &Path,
        args: &[&str],
        cut: Option<&str>,
        roles: Option<&Path>,
    ) -> io::Result<(i32, Value)> {
        let argv: Vec<_> = args.iter().map(|&arg| arg.to_owned()).collect();
        let roles = roles.map(Path::to_string_lossy);
        let mut env = Vec::new();
        if let Some(cut) = cut {
            env.push(("ZODCHI_FLOW_CUT", cut));
        }
        if let Some(roles) = &roles {
            env.push(("ZODCHI_ROLES", roles.as_ref()));
        }
        let (code, receipt) = self.flow.command(w, exe, &argv, &env)?;
        Ok((code, receipt.unwrap_or(Value::Null)))
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        cut: Option<&str>,
        roles: Option<&Path>,
    ) -> io::Result<(i32, Value)> {
        self.command(
            w,
            exe,
            &["research", "--args", &self.args.to_string_lossy()],
            cut,
            roles,
        )
    }

    fn resume(
        &self,
        w: &mut World,
        exe: &Path,
        id: &str,
        cut: Option<&str>,
        roles: Option<&Path>,
    ) -> io::Result<(i32, Value)> {
        self.command(w, exe, &["research", "--resume", id], cut, roles)
    }

    fn owner_command(
        &self,
        w: &mut World,
        exe: &Path,
        verb: &str,
        id: &str,
        file: &Path,
    ) -> io::Result<i32> {
        let (code, _) = self.command(
            w,
            exe,
            &[verb, id, "--file", &file.to_string_lossy()],
            None,
            None,
        )?;
        Ok(code)
    }

    fn decisions(&self) -> io::Result<Value> {
        read_json(&self.tmp.join("decisions.json"))
    }
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    w.assertion(name.into(), passed)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn string<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("missing string field {field}")))
}

fn array<'a>(value: &'a Value, field: &str) -> io::Result<&'a [Value]> {
    value[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(format!("missing array field {field}")))
}

fn project(rows: &[Value], field: &str) -> Value {
    Value::Array(rows.iter().map(|row| row[field].clone()).collect())
}

fn local_path(w: &World, path: &Path) -> io::Result<PathBuf> {
    let path = real_path(path)?;
    if !path.starts_with(&w.dir) {
        return Err(io::Error::other("research output lies outside its fixture"));
    }
    Ok(path)
}

fn output_path(w: &World, receipt: &Value, field: &str) -> io::Result<PathBuf> {
    local_path(w, Path::new(string(receipt, field)?))
}

fn report(w: &World, receipt: &Value) -> io::Result<Value> {
    read_json(&output_path(w, receipt, "facts")?)
}

fn first_run(w: &World) -> io::Result<String> {
    let entries = fs::read_dir(w.zhome.join("flows"))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    entries
        .into_iter()
        .min()
        .and_then(|name| name.into_string().ok())
        .ok_or_else(|| io::Error::other("no visible research run ID"))
}

fn journal(w: &World, id: &str) -> io::Result<PathBuf> {
    local_path(w, &w.zhome.join("flows").join(id))
}

fn json_lines(path: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(path)?
        .trim()
        .lines()
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn events(journal: &Path) -> io::Result<Vec<Value>> {
    json_lines(&journal.join("events.jsonl"))
}

fn item(text: impl Into<Value>, group: &str) -> Value {
    let text: Value = text.into();
    json!({"text": text, "group": group, "replaces": []})
}

fn fact(claim: &str, source: &str) -> Value {
    json!({"claim": claim, "source": source})
}

fn expert(items: Vec<Value>, facts: Vec<Value>) -> Value {
    json!({"items": items, "assumptions": [], "facts": facts})
}

fn verdict(id: &str, verdict: &str, note: &str) -> Value {
    json!({"id": id, "verdict": verdict, "note": note})
}

fn supported() -> Value {
    verdict("F1.1", "supported", "Checked the second line.")
}

pub fn flow_research_owner_resume(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-research-owner-resume";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let proposal = "Use a support at each edge. Keep the access token in an httpOnly cookie.";
        let f = Research::create(w, proposal)?;
        let supported = supported();
        let extra = verdict("F1.2", "contradicted", "Outside the batch.");
        f.flow
            .answer("check f1", &json!({"verdicts": [extra, supported]}))?;
        let (code, _) = f.start(w, exe, Some("submit ask q1"), None)?;
        check(
            w,
            "after the expert's submit the original CLI was cut",
            code == 75,
        )?;
        let id = first_run(w)?;
        observe(w, obs, "runAfterExpertSubmit", json!(id));
        let (code, ready) = f.resume(w, exe, &id, None, None)?;
        check(
            w,
            "the resumed run waits for a list decision",
            code == 2 && ready["status"] == "waiting",
        )?;
        let steps = f.flow.steps()?;
        observe(w, obs, "stepsWhileWaiting", json!(steps));
        check(w, "the three roles ran once", steps == NORMAL_STEPS)?;
        let turns = fs::read_to_string(w.codex.join("fake-turns.jsonl"))?;
        let private_word_present = turns.contains(PRIVATE_WORD);
        observe(
            w,
            obs,
            "privateWordInFakeTurns",
            json!(private_word_present),
        );
        check(
            w,
            "no private material reaches a model",
            !private_word_present,
        )?;
        let list = fs::read_to_string(output_path(w, &ready, "list")?)?;
        observe(w, obs, "ownerListWhileWaiting", json!(list));
        check(
            w,
            "the owner sees the complete proposal, including ordinary credential vocabulary",
            list.contains(proposal),
        )?;
        let facts = report(w, &ready)?;
        observe(w, obs, "factsWhileWaiting", facts.clone());
        check(
            w,
            "an extra ID is reported and the complete batch is accepted",
            facts["verdicts"] == json!([supported]) && facts["extraIds"] == json!([extra["id"]]),
        )?;

        let response = w.dir.join("owner.json");
        write_json(&response, &json!([{"n": 1, "verdict": "accept"}]))?;
        let code = f.owner_command(w, exe, "reply", &id, &response)?;
        check(w, "record the exact owner choice", code == 0)?;
        let (code, _) = f.resume(w, exe, &id, Some("research decisions"), None)?;
        check(w, "cut after the atomic decision write", code == 75)?;
        let (code, completed) = f.resume(w, exe, &id, None, None)?;
        check(
            w,
            "the last CLI approves and closes the same round",
            code == 0 && completed["runId"] == id && completed["approved"] == true,
        )?;
        let ledger = f.decisions()?;
        observe(w, obs, "ledgerAfterAcceptance", ledger.clone());
        let entries = array(&ledger, "entries")?;
        check(
            w,
            "exactly one accepted decision was applied",
            ledger["appliedRounds"] == json!([1])
                && entries.len() == 1
                && entries[0]["state"] == "accepted",
        )?;
        check(
            w,
            "the ledger keeps the complete proposal",
            entries[0]["text"] == proposal,
        )?;
        let steps = f.flow.steps()?;
        observe(w, obs, "stepsAfterReply", json!(steps));
        check(
            w,
            "no model is called during the reply",
            steps == NORMAL_STEPS,
        )?;
        scrubbed_reply(w, exe, obs)?;
        let normal_steps = f.flow.steps()?;
        expert_line_lengths(w, exe, obs, &normal_steps)
    })
}

fn scrubbed_reply(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-research-scrubbed-reply")?;
    let f = Research::create(w, PROPOSAL)?;
    let items: Vec<_> = (1..=30)
        .map(|n| item(format!("Shelf {n}"), "Supports"))
        .collect();
    let item_count = items.len();
    f.flow.answer("ask q1", &expert(items, vec![]))?;
    let (code, ready) = f.start(w, exe, None, None)?;
    check(
        w,
        "all thirty proposals reach the owner",
        code == 2 && ready["status"] == "waiting",
    )?;
    let id = string(&ready, "runId")?;
    let reply = w.dir.join("owner.json");
    let full = "🪵".repeat(600);
    write_json(
        &reply,
        &json!([{"n": 1, "verdict": "fix", "text": format!("{full}x")}]),
    )?;
    let code = f.owner_command(w, exe, "reply", id, &reply)?;
    check(w, "reject a 601-character owner correction", code != 0)?;
    let raw = format!(
        "{}{}Use oak.",
        format!("{PRIVATE_WORD}\n").repeat(30),
        "sk-x\n".repeat(10)
    );
    let expected = format!(
        "{}{}Use oak.",
        "[private text removed]\n".repeat(30),
        "sk-x\n".repeat(10)
    );
    let fixes: Vec<_> = (1..=item_count)
        .map(|n| json!({"n": n, "verdict": "fix", "text": if n == 1 { &raw } else { &full }}))
        .collect();
    write_json(&reply, &json!(fixes))?;
    let code = f.owner_command(w, exe, "reply", id, &reply)?;
    check(w, "record every bounded correction", code == 0)?;
    let rows = events(&journal(w, id)?)?;
    let answer = rows
        .iter()
        .find_map(|row| row["ownerAnswer"].as_str().filter(|text| !text.is_empty()))
        .ok_or_else(|| io::Error::other("missing research owner answer"))?;
    let recorded: Vec<Value> = serde_json::from_str(answer)?;
    observe(w, obs, "recordedCorrections", json!(recorded));
    check(
        w,
        "the journal contains the expanded, scrubbed correction",
        recorded.first().is_some_and(|row| row["text"] == expected),
    )?;
    let (code, _) = f.resume(w, exe, id, None, None)?;
    check(w, "resume applies the recorded reply", code == 0)?;
    let ledger = f.decisions()?;
    let applied = project(array(&ledger, "entries")?, "text");
    observe(w, obs, "appliedCorrections", applied.clone());
    check(
        w,
        "all thirty corrections are applied verbatim",
        applied == project(&recorded, "text"),
    )?;
    let steps = f.flow.steps()?;
    observe(w, obs, "stepsAfterCorrections", json!(steps));
    check(
        w,
        "a fact-free round only calls the constraint checker and expert once",
        steps == ["constraints", "ask q1"],
    )
}

fn shortenings(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter(|row| row["kind"] == "expert line shortened")
        .cloned()
        .collect()
}

fn expert_line_lengths(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
    normal_steps: &[String],
) -> io::Result<()> {
    *w = w.next_fixture("flow-research-expert-line-lengths")?;
    let f = Research::create(w, PROPOSAL)?;
    let limit = 600;
    let marker = " […]";
    let kept = limit - marker.chars().count();
    let tail = " \"хвост\"\r\n  ";
    let cyrillic = format!("{}{tail}", "я".repeat(2 * limit - tail.chars().count()));
    let exact = "🪵".repeat(limit);
    let one_over = format!("{exact}я");
    let claim = "д".repeat(limit + 1);
    let support = |text: &str| item(text, "Supports");
    f.flow.answer(
        "ask q1",
        &expert(
            [&*cyrillic, &*exact, &*one_over]
                .into_iter()
                .map(support)
                .collect(),
            vec![fact(&claim, "1-tools.txt:2")],
        ),
    )?;

    let source_roles = w.checkout()?.join("roles");
    let role_dir = w.dir.join("roles");
    fs::create_dir_all(&role_dir)?;
    for role in [
        "research-constraints",
        "research-expert",
        "research-fact-check",
    ] {
        for ext in [".json", ".md", ".schema.json"] {
            let file = format!("{role}{ext}");
            fs::copy(source_roles.join(&file), role_dir.join(file))?;
        }
    }
    let schema_file = role_dir.join("research-expert.schema.json");
    let schema = fs::read(&schema_file)?;
    let mut legacy: Value = serde_json::from_slice(&schema)?;
    legacy["properties"]["items"]["items"]["properties"]["text"]["maxLength"] = json!(limit);
    legacy["properties"]["facts"]["items"]["properties"]["claim"]["maxLength"] = json!(limit);
    write_json(&schema_file, &legacy)?;

    let (code, _) = f.start(w, exe, Some("submit check f1"), Some(&role_dir))?;
    check(
        w,
        "the round collects the long lines and submits the fact check",
        code == 75,
    )?;
    let id = first_run(w)?;
    let journal = journal(w, &id)?;
    let before = events(&journal)?;
    let shortened = shortenings(&before);
    let lines: Vec<_> = shortened
        .iter()
        .map(|row| {
            json!([
                row["question"],
                row["section"],
                row["line"],
                row["originalChars"],
                row["originalText"]
            ])
        })
        .collect();
    observe(w, obs, "shorteningsBeforeResume", json!(shortened));
    check(
        w,
        "collect journals only shortened lines, with their positions, lengths and full originals",
        json!(lines)
            == json!([
                [1, "items", 1, 2 * limit, cyrillic],
                [1, "items", 3, limit + 1, one_over],
                [1, "facts", 1, limit + 1, claim],
            ]),
    )?;
    let intent = before
        .iter()
        .find(|row| row["kind"] == "intent" && row["step"] == "ask q1")
        .ok_or_else(|| io::Error::other("missing first expert intent"))?;
    let request_path = local_path(w, &journal.join(string(intent, "request")?))?;
    let request = read_json(&request_path)?;
    let sent = &request["role"]["outputSchema"]["properties"];
    let item_schema = &sent["items"]["items"]["properties"]["text"];
    let claim_schema = &sent["facts"]["items"]["properties"]["claim"];
    observe(
        w,
        obs,
        "sentExpertLineSchemas",
        json!([item_schema, claim_schema]),
    );
    check(
        w,
        "the executor receives a schema that permits the long lines",
        item_schema
            .as_object()
            .is_some_and(|schema| !schema.contains_key("maxLength"))
            && claim_schema
                .as_object()
                .is_some_and(|schema| !schema.contains_key("maxLength")),
    )?;

    fs::write(&schema_file, schema)?;
    let (code, ready) = f.resume(w, exe, &id, None, Some(&role_dir))?;
    check(
        w,
        "the resumed round reaches the owner list after the schema update",
        code == 2 && ready["status"] == "waiting",
    )?;
    let list = read_json(&journal.join("list.json"))?;
    let texts = project(array(&list, "lines")?, "text");
    observe(w, obs, "boundedOwnerLines", texts.clone());
    check(
        w,
        "collect keeps the 600-character line and shortens both longer lines to 600 characters",
        texts
            == json!([
                format!("{}{marker}", "я".repeat(kept)),
                exact,
                format!("{}{marker}", "🪵".repeat(kept))
            ]),
    )?;
    let bounded_claim = &list["facts"]["facts"][0]["claim"];
    observe(w, obs, "boundedFactClaim", bounded_claim.clone());
    check(
        w,
        "the fact report uses the bounded claim",
        bounded_claim == &json!(format!("{}{marker}", "д".repeat(kept))),
    )?;
    let resumed = shortenings(&events(&journal)?);
    observe(w, obs, "shorteningsAfterResume", json!(resumed));
    check(
        w,
        "resume preserves the original journal events without duplicating them",
        resumed == shortened,
    )?;
    let steps = f.flow.steps()?;
    observe(w, obs, "stepsAfterShortening", json!(steps));
    check(
        w,
        "shortening and resume use the same executor turns as a normal answer",
        steps.as_slice() == normal_steps,
    )?;

    for (name, invalid) in [
        ("blank", support(&" ".repeat(limit + 1))),
        ("wrong-type", item(42, "Supports")),
        ("missing-field", json!({"text": cyrillic, "replaces": []})),
    ] {
        *w = w.next_fixture(&format!("flow-research-expert-line-{name}"))?;
        let bad = Research::create(w, PROPOSAL)?;
        bad.flow.answer("ask q1", &expert(vec![invalid], vec![]))?;
        let (code, stopped) = bad.start(w, exe, None, None)?;
        check(
            w,
            &format!("{name} keeps the original collect error"),
            code == 2
                && stopped["stoppedAt"] == "collect"
                && stopped["reason"] == "Question 1 has an invalid items line.",
        )?;
    }

    let mut replaces_missing = support(&one_over);
    replaces_missing["replaces"] = json!(["missing"]);
    for (name, peer_items, reason, recorded_questions) in [
        (
            "peer-error",
            vec![replaces_missing],
            "A proposal replaces an unavailable decision.",
            json!([1]),
        ),
        (
            "line-budget",
            vec![support(&one_over), support("Add a bracket.")],
            "The proposals and assumptions exceed the round line budget.",
            json!([1, 2]),
        ),
    ] {
        *w = w.next_fixture(&format!("flow-research-expert-line-{name}"))?;
        let wave = Research::create(w, PROPOSAL)?;
        let mut spec = read_json(&wave.args)?;
        let mut peer = spec["questions"][0].clone();
        peer["title"] = json!("Brackets");
        spec["questions"]
            .as_array_mut()
            .ok_or_else(|| io::Error::other("missing research questions"))?
            .push(peer);
        spec["maxLines"] = json!(2);
        write_json(&wave.args, &spec)?;
        wave.flow
            .answer("ask q1", &expert(vec![support(&one_over)], vec![]))?;
        wave.flow.answer("ask q2", &expert(peer_items, vec![]))?;
        let (code, stopped) = wave.start(w, exe, None, None)?;
        check(
            w,
            &format!("{name} stops collection"),
            code == 2 && stopped["stoppedAt"] == "collect" && stopped["reason"] == reason,
        )?;
        let rows = events(&output_path(w, &stopped, "journal")?)?;
        let records = shortenings(&rows);
        observe(w, obs, "collectedShortenings", json!(records));
        check(
            w,
            &format!("{name} retains the validated answers' shortening records"),
            project(&records, "question") == recorded_questions,
        )?;
        let first_seq = records.first().and_then(|row| row["seq"].as_u64());
        let peer_seq = rows
            .iter()
            .find(|row| row["kind"] == "done" && row["step"] == "ask q2")
            .and_then(|row| row["seq"].as_u64());
        observe(
            w,
            obs,
            "shorteningAndPeerSequence",
            json!([first_seq, peer_seq]),
        );
        check(
            w,
            &format!("{name} records the first answer before collecting the peer"),
            first_seq
                .zip(peer_seq)
                .is_some_and(|(first, peer)| first < peer),
        )?;
    }
    Ok(())
}

fn fact_wave(f: &Research, first_claim: &str, other_claim: &str) -> io::Result<Vec<String>> {
    let mut spec = read_json(&f.args)?;
    let questions: Vec<_> = (1..=3)
        .map(|n| {
            let mut question = spec["questions"][0].clone();
            question["title"] = json!(format!("Shelf {n}"));
            question
        })
        .collect();
    spec["questions"] = json!(questions);
    write_json(&f.args, &spec)?;

    let mut ids = Vec::new();
    for q in 1..=3 {
        let facts = (1..=12)
            .map(|n| {
                ids.push(format!("F{q}.{n}"));
                let claim = if q == 1 && n == 1 {
                    first_claim
                } else {
                    other_claim
                };
                fact(claim, "1-tools.txt:2")
            })
            .collect();
        f.flow.answer(
            &format!("ask q{q}"),
            &expert(vec![item("Use two supports.", "Supports")], facts),
        )?;
    }
    Ok(ids)
}

fn check_wave_events(
    w: &mut World,
    obs: &mut Observations,
    journal: &Path,
    message: &str,
) -> io::Result<()> {
    let rows = events(journal)?;
    let fact_events: Vec<_> = rows
        .iter()
        .filter(|row| {
            row["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("check f"))
                && matches!(row["kind"].as_str(), Some("submitted" | "done"))
        })
        .map(|row| json!([row["kind"], row["step"]]))
        .collect();
    observe(w, obs, "factWaveJournalOrder", json!(fact_events));
    check(
        w,
        message,
        json!(fact_events)
            == json!([
                ["submitted", "check f1"],
                ["submitted", "check f2"],
                ["done", "check f1"],
                ["done", "check f2"],
            ]),
    )
}

pub fn flow_research_contradicted(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-research-contradicted";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = Research::create(w, PROPOSAL)?;
        let claim = "The drawing shows two supports.";
        let ids = fact_wave(&f, claim, claim)?;
        let checked: Vec<_> = ids[..30]
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let result = if i == 0 { "contradicted" } else { "supported" };
                verdict(id, result, "Checked the cited line.")
            })
            .collect();
        for (i, batch) in checked.chunks(15).enumerate() {
            let reversed: Vec<_> = batch.iter().rev().collect();
            f.flow
                .answer(&format!("check f{}", i + 1), &json!({"verdicts": reversed}))?;
        }

        let (code, wave) = f.start(w, exe, None, None)?;
        check(
            w,
            "a contradiction stops the next fact wave",
            code == 2 && wave["stoppedAt"] == "facts contradicted",
        )?;
        let run_id = string(&wave, "runId")?;
        let journal = journal(w, run_id)?;
        let list_exists = journal.join("list.json").try_exists()?;
        observe(w, obs, "decisionListExists", json!(list_exists));
        check(w, "no decision list was built", !list_exists)?;
        check_wave_events(
            w,
            obs,
            &journal,
            "both fact jobs are submitted before either result is collected",
        )?;
        let report = report(w, &wave)?;
        let verdicts = array(&report, "verdicts")?;
        observe(w, obs, "verdictsAfterContradiction", json!(verdicts));
        check(
            w,
            "the report keeps the checked verdicts in fact order",
            verdicts.get(..30) == Some(checked.as_slice()),
        )?;
        let unchecked: Vec<_> = verdicts
            .iter()
            .filter(|row| row["verdict"] == "unchecked")
            .map(|row| &row["id"])
            .collect();
        check(
            w,
            "only facts in the unstarted wave are unchecked",
            json!(unchecked) == json!(&ids[30..]),
        )?;
        let (code, _) = f.resume(w, exe, run_id, None, None)?;
        let mut steps = f.flow.steps()?;
        steps.sort();
        observe(w, obs, "stepsAfterStoppedResume", json!(steps));
        check(
            w,
            "no stopped model step is repeated",
            code == 2
                && steps
                    == [
                        "ask q1",
                        "ask q2",
                        "ask q3",
                        "check f1",
                        "check f2",
                        "constraints",
                    ],
        )
    })
}

pub fn flow_research_unchecked(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-research-unchecked";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = Research::create(w, PROPOSAL)?;
        f.flow.answer("check f1", &json!({"verdicts": []}))?;
        let (code, stopped) = f.start(w, exe, None, None)?;
        check(
            w,
            "an unchecked fact stops the round",
            code == 2 && stopped["stoppedAt"] == "facts",
        )?;
        let journal = journal(w, string(&stopped, "runId")?)?;
        let list_exists = journal.join("list.json").try_exists()?;
        observe(w, obs, "ownerListExists", json!(list_exists));
        check(w, "no owner list is built", !list_exists)?;
        let facts = report(w, &stopped)?;
        let first = &facts["verdicts"][0];
        observe(w, obs, "uncheckedFactReport", facts.clone());
        check(
            w,
            "the report identifies the unchecked fact",
            first["id"] == "F1.1" && first["verdict"] == "unchecked",
        )?;
        check(
            w,
            "the report explains why it is unchecked",
            string(first, "note")?.contains("one verdict"),
        )?;
        withheld_claim(w, exe, obs)?;
        withheld_claim_wave(w, exe, obs)?;
        replanned_batch(w, exe, obs)
    })
}

fn withheld_claim(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-research-withheld-claim")?;
    let f = Research::create(w, PROPOSAL)?;
    writeln!(
        OpenOptions::new()
            .append(true)
            .open(w.dir.join("tools.txt"))?,
        "{WITHHELD_CLAIM}"
    )?;
    f.flow.answer(
        "ask q1",
        &expert(
            vec![item(PROPOSAL, "Supports")],
            vec![
                fact(WITHHELD_CLAIM, "1-tools.txt:3"),
                fact(VISIBLE_CLAIM, "1-tools.txt:2"),
            ],
        ),
    )?;
    let verdicts = ["F1.1", "F1.2"].map(|id| verdict(id, "supported", "Checked the cited line."));
    f.flow.answer("check f1", &json!({"verdicts": verdicts}))?;
    let (code, _) = f.start(w, exe, Some("submit check f1"), None)?;
    check(
        w,
        "cut after submitting the scrubbed checker prompt",
        code == 75,
    )?;
    let id = first_run(w)?;
    let (code, stopped) = f.resume(w, exe, &id, None, None)?;
    check(
        w,
        "the withheld assertion stays unchecked after resume",
        code == 2 && stopped["stoppedAt"] == "facts",
    )?;
    let steps = f.flow.steps()?;
    observe(w, obs, "stepsAfterWithheldClaimResume", json!(steps));
    check(
        w,
        "resume reuses the submitted checker prompt",
        steps == NORMAL_STEPS,
    )?;
    let turns = json_lines(&w.codex.join("fake-turns.jsonl"))?;
    let checker = turns
        .iter()
        .find(|turn| turn["step"] == "check f1")
        .ok_or_else(|| io::Error::other("missing fact checker turn"))?;
    let prompt = string(checker, "prompt")?;
    observe(w, obs, "checkerPrompt", json!(prompt));
    check(
        w,
        "the checker sees the scrubbed claim and the full second claim",
        prompt.contains("\"claim\": \"[source line withheld]\"")
            && !prompt.contains(WITHHELD_CLAIM)
            && prompt.contains(VISIBLE_CLAIM),
    )?;
    let facts = report(w, &stopped)?;
    observe(w, obs, "withheldClaimReport", facts.clone());
    check(
        w,
        "the owner sees both complete assertions",
        project(array(&facts, "facts")?, "claim") == json!([WITHHELD_CLAIM, VISIBLE_CLAIM]),
    )?;
    check(
        w,
        "only the full assertion can receive a supported verdict",
        facts["verdicts"] == json!([verdict("F1.1", "unchecked", WITHHELD_REASON), verdicts[1]]),
    )
}

fn withheld_claim_wave(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-research-withheld-wave")?;
    let f = Research::create(w, PROPOSAL)?;
    let ids = fact_wave(&f, WITHHELD_CLAIM, VISIBLE_CLAIM)?;
    let verdicts: Vec<_> = ids
        .iter()
        .map(|id| verdict(id, "supported", "Checked the cited line."))
        .collect();
    for (i, batch) in verdicts.chunks(15).enumerate() {
        f.flow
            .answer(&format!("check f{}", i + 1), &json!({"verdicts": batch}))?;
    }
    let (code, stopped) = f.start(w, exe, None, None)?;
    check(
        w,
        "a withheld claim stops the round",
        code == 2 && stopped["stoppedAt"] == "facts" && stopped["reason"] == WITHHELD_REASON,
    )?;
    let journal = journal(w, string(&stopped, "runId")?)?;
    check_wave_events(
        w,
        obs,
        &journal,
        "the started peer is drained and check f3 is never submitted",
    )?;
    let facts = report(w, &stopped)?;
    observe(
        w,
        obs,
        "verdictsAfterWithheldWave",
        facts["verdicts"].clone(),
    );
    let unchecked = |id: &str| verdict(id, "unchecked", WITHHELD_REASON);
    let mut expected = vec![unchecked(&ids[0])];
    expected.extend_from_slice(&verdicts[1..30]);
    expected.extend(ids[30..].iter().map(|id| unchecked(id)));
    check(
        w,
        "only the withheld claim and the unstarted facts are unchecked",
        facts["verdicts"] == json!(expected),
    )
}

fn replanned_batch(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-research-replan")?;
    let f = Research::create(w, PROPOSAL)?;
    let mut spec = read_json(&f.args)?;
    spec["allowNoScrub"] = json!(true);
    write_json(&f.args, &spec)?;
    fs::write(w.zhome.join("private-words.txt"), "")?;
    // Four excerpts leave less room in the prompt than the new owner remark needs.
    let attachment = spec["attachments"][0]
        .as_str()
        .ok_or_else(|| io::Error::other("missing research attachment"))?;
    fs::write(local_path(w, Path::new(attachment))?, "w".repeat(130_800))?;
    let facts = vec![fact("Width.", "1-tools.txt:1"); 8];
    let verdicts: Vec<_> = (1..=facts.len())
        .map(|n| verdict(&format!("F1.{n}"), "supported", "Measured."))
        .collect();
    f.flow
        .answer("ask q1", &expert(vec![item("Measure it.", "Width")], facts))?;
    f.flow
        .answer("check f1", &json!({"verdicts": &verdicts[..4]}))?;
    f.flow
        .answer("check f2", &json!({"verdicts": &verdicts[4..7]}))?;
    f.flow
        .answer("check f3", &json!({"verdicts": &verdicts[7..]}))?;

    let (code, _) = f.start(w, exe, Some("submit check f1"), None)?;
    check(w, "cut after the first fact submission", code == 75)?;
    let id = first_run(w)?;
    let remark = w.dir.join("remark.txt");
    fs::write(&remark, "r".repeat(1800))?;
    let code = f.owner_command(w, exe, "remark", &id, &remark)?;
    check(w, "owner context grows before resume", code == 0)?;
    let (code, ready) = f.resume(w, exe, &id, None, None)?;
    check(
        w,
        "all three batches fit after replanning",
        code == 2 && ready["status"] == "waiting",
    )?;
    let facts = report(w, &ready)?;
    observe(w, obs, "verdictsAfterReplan", facts["verdicts"].clone());
    check(
        w,
        "all eight IDs get their expected verdict",
        facts["verdicts"] == json!(verdicts),
    )?;
    let mut checks = f.flow.steps()?;
    checks.retain(|step| step.starts_with("check f"));
    checks.sort();
    observe(w, obs, "factStepsAfterReplan", json!(checks));
    check(
        w,
        "each batch ran once",
        checks == ["check f1", "check f2", "check f3"],
    )
}

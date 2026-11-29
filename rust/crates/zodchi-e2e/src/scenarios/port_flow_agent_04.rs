use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{copy_flow_files, FlowWorld, FIXED, STUB},
    harness::{real_path, selected_codex_fixture, World},
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const CHECK: &str = "test/math.test.mjs";
const OUTSIDE: &str = "outside.txt";
const OTHER_EDIT: &str = "export const other = 2;\n";
const AGENT: &[(&str, &str)] = &[("ZODCHI_AGENT", "1")];
const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";

pub fn flow_agent_scope(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-agent-scope";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let summary =
            "The math change is ready and outside.txt was added in the private workspace.";
        let mut answer = report("done", json!({(MATH): FIXED, (OUTSIDE): "out\n"}));
        answer["summary"] = json!(summary);
        f.answer("write", &answer)?;
        let (code, waiting) = start(w, &f, exe, observations, json!({}), &[])?;
        let commits = commits(w, &f, observations, "commitsWhileWaiting")?;
        equal(
            w,
            "the owner has a decision before the claim publishes any file",
            json!([code, waiting["status"], waiting["outsideClaim"], commits]),
            json!([2, "waiting", [OUTSIDE], 0]),
        )?;
        let original = read_text(w, observations, "mathWhileWaiting", &f.repo.join(MATH))?;
        check(
            w,
            "the claimed original stays intact",
            original.replace("\r\n", "\n") == STUB,
        )?;

        let id = field(&waiting, "runId")?;
        let cwd = w.dir.clone();
        let status = invoke(w, exe, &cwd, &["flow", "status", id], &[])?;
        check(
            w,
            "status exposes the pending decision",
            contains(&status.json["question"], OUTSIDE),
        )?;
        let input = w.dir.join("reply.txt");
        write_input(
            w,
            observations,
            "replyInput",
            &input,
            b"Drop the extra file and continue with the original scope.",
        )?;
        let reply = invoke(
            w,
            exe,
            &cwd,
            &["flow", "reply", id, "--file", path_arg(&input)?],
            &[],
        )?;
        check(
            w,
            "the owner can resume the existing code package",
            reply.code == 0,
        )?;

        f.answer("write", &report("done", json!({(OUTSIDE): null})))?;
        approve(&f)?;
        let (code, resumed) = resume(w, &f, exe, id)?;
        let outside_exists = f.repo.join(OUTSIDE).try_exists()?;
        observe(
            w,
            observations,
            "outsideFileAfterResume",
            json!(outside_exists),
        );
        equal(
            w,
            "the package approves only its declared change",
            json!([code, resumed["runId"], resumed["approved"], outside_exists]),
            json!([0, id, true, false]),
        )?;
        let turns = turns(w, &f, observations, "turnsAfterReply")?;
        let continued = turn(&turns, 1)?;
        equal(
            w,
            "the owner reply opens a new ephemeral thread",
            json!([continued["ephemeral"], continued["resumed"]]),
            json!([true, null]),
        )?;
        check(
            w,
            "the owner reply preserves the private workspace",
            same_cwd(&turns[0], continued)?,
        )?;
        check(
            w,
            "the new thread receives the prior summary and the owner's reply",
            contains(&continued["prompt"], summary)
                && contains(&continued["prompt"], "Drop the extra file"),
        )?;

        *w = w.next_fixture("flow-agent-cli-sign-in")?;
        check_sign_in(w, exe, observations)
    })
}

pub fn flow_agent_timeout(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-agent-timeout";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let roles = w.roles.clone();
        copy_flow_files(&w.checkout()?.join("roles"), &roles)?;
        let role = roles.join("flow-work.json");
        let mut settings: Value = serde_json::from_slice(&fs::read(&role)?)?;
        settings["timeoutMin"] = json!(0.025);
        settings["keepThread"] = json!(true);
        fs::write(&role, serde_json::to_vec(&settings)?)?;
        observe(
            w,
            observations,
            "writerRole",
            serde_json::from_slice(&fs::read(role)?)?,
        );

        let mut answer = report("more", json!({(MATH): FIXED}));
        answer["flowHang"] = json!(true);
        f.answer("write", &answer)?;
        f.answer("write continue 1", &report("done", json!({})))?;
        approve(&f)?;
        let (code, result) = start(
            w,
            &f,
            exe,
            observations,
            json!({}),
            &[("ZODCHI_ROLES", path_arg(&roles)?)],
        )?;
        let commits = commits(w, &f, observations, "commitsAfterTimeout")?;
        equal(
            w,
            "the saved edit is applied once",
            json!([code, result["approved"], commits]),
            json!([0, true, 1]),
        )?;
        let turns = turns(w, &f, observations, "turnsAfterTimeout")?;
        let threads: Vec<_> = turns
            .iter()
            .map(|t| json!([t["step"], t["ephemeral"], t["resumed"]]))
            .collect();
        equal(
            w,
            "the Flow overrides a role requesting a kept thread and opens ephemeral threads throughout",
            json!(threads),
            json!([["write", true, null], ["write continue 1", true, null], ["review 1", true, null]]),
        )?;
        let continued = turn(&turns, 1)?;
        check(
            w,
            "the continuation gets the timeout handoff and reuses the original writable copy",
            same_cwd(&turns[0], continued)?
                && contains(&continued["prompt"], "writer's turn timed out"),
        )
    })
}

pub fn flow_agent_scope_approved(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-agent-scope-approved";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        f.answer(
            "write",
            &report("done", json!({(MATH): FIXED, (OTHER): OTHER_EDIT})),
        )?;
        approve(&f)?;
        let (_, initial) = start(w, &f, exe, observations, json!({}), &[])?;
        equal(
            w,
            "the detected scope change is named",
            initial["outsideClaim"].clone(),
            json!([OTHER]),
        )?;
        let id = field(&initial, "runId")?;
        let allowed = w.dir.join("approved.json");
        write_input(
            w,
            observations,
            "allowedFilesInput",
            &allowed,
            &serde_json::to_vec(&[OTHER])?,
        )?;
        let reply = invoke(
            w,
            exe,
            &f.repo,
            &["flow", "reply", id, "--allow-files", path_arg(&allowed)?],
            &[],
        )?;
        check(
            w,
            "the owner approves the exact extra path",
            reply.code == 0,
        )?;
        let (code, resumed) = resume(w, &f, exe, id)?;
        let steps = steps(w, &f, observations, "stepsAfterScopeApproval")?;
        equal(
            w,
            "the engine applies the recorded workspace changes and reviews them in the original run",
            json!([code, resumed["claimAdded"], steps]),
            json!([0, [OTHER], ["write", "review 1"]]),
        )?;

        *w = w.next_fixture("flow-agent-scope-in-advance")?;
        scope_in_advance(w, exe, observations)
    })
}

fn scope_in_advance(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    git(w, &f, &["config", "core.autocrlf", "false"])?;
    let check_path = f.repo.join(CHECK);
    let original = read_text(w, observations, "checkBeforeApproval", &check_path)?;
    let amended = format!("{original}// Keep the existing range assertions.\n");
    let mut question = report("question", json!({}));
    question["questions"] =
        json!([{"text":format!("May I edit {CHECK} and {OTHER}?"),"options":[]}]);
    f.answer("write", &question)?;
    let (code, waiting) = start(
        w,
        &f,
        exe,
        observations,
        json!({"isolated": true, "rounds": 2}),
        &[],
    )?;
    check(
        w,
        "the writer asks before making the extra changes",
        code == 2 && waiting["status"] == "waiting" && waiting.get("outsideClaim").is_none(),
    )?;
    let id = field(&waiting, "runId")?;
    let answer = w.dir.join("reply.txt");
    let scope = w.dir.join("approved.json");
    write_input(
        w,
        observations,
        "replyInput",
        &answer,
        b"Keep the test assertions and update the other module when closing the review.",
    )?;
    write_input(
        w,
        observations,
        "allowedFilesInput",
        &scope,
        &serde_json::to_vec(&[CHECK, OTHER])?,
    )?;
    let reply = invoke(
        w,
        exe,
        &f.repo,
        &[
            "flow",
            "reply",
            id,
            "--file",
            path_arg(&answer)?,
            "--allow-files",
            path_arg(&scope)?,
        ],
        &[],
    )?;
    equal(
        w,
        "one reply records the answer and the named paths",
        json!([reply.code, reply.json["allowFiles"]]),
        json!([0, [CHECK, OTHER]]),
    )?;
    let events = journal(w, &waiting)?;
    let approval = events
        .last()
        .map(|e| &e["scopeApproval"])
        .unwrap_or(&Value::Null);
    observe(w, observations, "scopeApproval", approval.clone());
    equal(
        w,
        "the journal records the round's scope approval and its exact check allowances",
        json!([
            approval["round"],
            approval["files"],
            approval["allowCheckChanges"]
        ]),
        json!([1, [CHECK, OTHER], [CHECK, OTHER]]),
    )?;

    f.answer(
        "write",
        &report("done", json!({(MATH): FIXED, (CHECK): amended})),
    )?;
    f.answer(
        "review 1",
        &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
    )?;
    f.answer("close 1", &report("done", json!({(OTHER): OTHER_EDIT})))?;
    f.answer("review 2", &FlowWorld::review("approved", vec![]))?;
    let (code, resumed) = resume(w, &f, exe, id)?;
    let steps = steps(w, &f, observations, "stepsAfterAdvanceApproval")?;
    equal(
        w,
        "the write and later step of the round use only the pre-approved paths and run verification",
        json!([code, resumed["approved"], resumed["claimAdded"], steps]),
        json!([0, true, [CHECK, OTHER], ["write", "write", "review 1", "close 1", "review 2"]]),
    )?;
    let turns = turns(w, &f, observations, "turnsAfterAdvanceApproval")?;
    check(
        w,
        "the restarted writer also sees the text reply",
        contains(&turn(&turns, 1)?["prompt"], "Keep the test assertions"),
    )?;
    let applied = invoke(w, exe, &f.repo, &["flow", "apply", id], &[])?;
    check(
        w,
        "the exact protected path is authorized when applying the approved isolated candidate",
        applied.code == 0,
    )?;
    let actual = read_text(w, observations, "checkAfterApply", &check_path)?;
    check(
        w,
        "the authorized test edit lands with its assertions intact",
        actual == amended,
    )
}

pub fn flow_agent_protected_decision(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-agent-protected-decision",
        "flow-agent-protected-allow",
        |w, exe, observations| {
            protected_decision(w, exe, observations, true)?;
            *w = w.next_fixture("flow-agent-protected-drop")?;
            protected_decision(w, exe, observations, false)
        },
    )
}

fn protected_decision(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    allow: bool,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let check_path = f.repo.join(CHECK);
    let original = read_text(w, observations, "checkBeforeWrite", &check_path)?;
    let amended = format!("{original}// Retain the existing assertions.\n");
    f.answer(
        "write",
        &report("done", json!({(MATH): FIXED, (CHECK): amended})),
    )?;
    approve(&f)?;
    let (code, waiting) = start(
        w,
        &f,
        exe,
        observations,
        json!({"files": [MATH, CHECK]}),
        &[],
    )?;
    equal(
        w,
        "the protected change requires a decision",
        json!([code, waiting["status"], waiting["protectedChanged"]]),
        json!([2, "waiting", [CHECK]]),
    )?;
    check(
        w,
        "claimed protected files are not reported outside the claim",
        waiting.is_object() && waiting.get("outsideClaim").is_none(),
    )?;
    check(
        w,
        "the stop identifies the protected change",
        contains(&waiting["stoppedAt"], "protected checks changed"),
    )?;
    let id = field(&waiting, "runId")?;
    let (_, status) = f.status(w, exe, id, &[])?;
    let status = status.unwrap_or(Value::Null);
    check(
        w,
        "status identifies the protected change",
        status["protectedChanged"] == json!([CHECK]) && status.get("outsideClaim").is_none(),
    )?;
    let events = journal(w, &waiting)?;
    let prepared = events
        .iter()
        .find(|e| e["kind"] == "writer prepared")
        .ok_or_else(|| io::Error::other("missing writer prepared journal event"))?;
    let workspace = field(&prepared["snapshot"], "workspace")?;
    observe(w, observations, "preparedWorkspace", json!(workspace));
    let private_check = fixture_path(w, &Path::new(workspace).join(CHECK))?;
    let private = read_text(w, observations, "savedWriterCheck", &private_check)?;
    check(
        w,
        "the refused writer result remains available",
        private == amended,
    )?;
    let live = read_text(w, observations, "liveCheckWhileWaiting", &check_path)?;
    check(w, "the protected file was not applied", live == original)?;

    let answer = w.dir.join("decision.txt");
    let (flag, bytes) = if allow {
        ("--allow-files", serde_json::to_vec(&[CHECK])?)
    } else {
        ("--file", b"drop".to_vec())
    };
    write_input(w, observations, "decisionInput", &answer, &bytes)?;
    let reply = invoke(
        w,
        exe,
        &f.repo,
        &["flow", "reply", id, flag, path_arg(&answer)?],
        &[],
    )?;
    check(w, "the owner decision is recorded", reply.code == 0)?;
    let (_, ready) = f.status(w, exe, id, &[])?;
    check(
        w,
        "the owner decision makes the run ready before resume",
        ready.unwrap_or(Value::Null)["status"] == "ready",
    )?;
    let (code, resumed) = resume(w, &f, exe, id)?;
    let steps = steps(w, &f, observations, "stepsAfterDecision")?;
    equal(
        w,
        "the saved writer result resumes without another writer call",
        json!([code, resumed["approved"], steps]),
        json!([0, true, ["write", "review 1"]]),
    )?;
    let live = read_text(w, observations, "liveCheckAfterDecision", &check_path)?;
    check(
        w,
        "the owner controls the protected edit",
        live == if allow { amended } else { original },
    )
}

fn check_sign_in(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let auth = f.codex.join("fake-auth.json");
    let args = w.dir.join(ARGS_FILE);
    f.args(&args, &json!({"mode": "agent"}))?;
    observe(
        w,
        observations,
        "args",
        serde_json::from_slice(&fs::read(&args)?)?,
    );
    let start = ["flow", "code-package", "--args", path_arg(&args)?];
    let brief = path_arg(&f.brief)?;

    fs::remove_file(&auth)?;
    let unsigned = invoke(
        w,
        exe,
        &f.repo,
        &job_args("unsigned-codex", "60", brief, "text"),
        AGENT,
    )?;
    assert_sign_in(w, &unsigned, "unsigned Codex job")?;
    check(
        w,
        "run still prints the terminal job record",
        unsigned.json["job"]["status"] == "auth_required",
    )?;
    for command in ["wait", "job"] {
        let seen = invoke(
            w,
            exe,
            &f.repo,
            &[command, "--key", "unsigned-codex"],
            AGENT,
        )?;
        equal(
            w,
            &format!("{command} reports a terminal job status"),
            json!([seen.code, seen.json["job"]["status"], seen.stderr]),
            json!([2, "auth_required", ""]),
        )?;
    }
    let refused = invoke(w, exe, &f.repo, &start, AGENT)?;
    assert_sign_in(w, &refused, "unsigned Flow start")?;
    check(
        w,
        "the Flow gate still prints its refusal result",
        contains(&refused.json["refused"], "Codex is not signed in"),
    )?;
    let plain = invoke(w, exe, &f.repo, &start, &[("ZODCHI_AGENT", "0")])?;
    equal(
        w,
        "plain mode keeps the existing Flow refusal and exit code",
        json!([plain.code, plain.stdout, plain.stderr]),
        json!([2, refused.stdout, ""]),
    )?;
    let claim = f.claim()?;
    observe(w, observations, "claimWithoutSignIn", json!(claim));
    let steps = steps(w, &f, observations, "stepsWithoutSignIn")?;
    check(
        w,
        "no claim or model turn without sign-in",
        claim.is_none() && steps.is_empty(),
    )?;

    fs::write(auth, "{}")?;
    f.answer(
        "write",
        &json!({"flowError": {"codexErrorInfo": "unauthorized", "message": "Expired private-token-fixture"}}),
    )?;
    let stopped = invoke(w, exe, &f.repo, &start, AGENT)?;
    assert_sign_in(w, &stopped, "sign-in expires during a Flow run")?;
    check(
        w,
        "the Flow result keeps the gateway stop",
        stopped.json["stoppedAt"] == "gateway auth_required at write",
    )?;
    let id = field(&stopped.json, "runId")?;
    let waited = invoke(
        w,
        exe,
        &f.repo,
        &["flow", "wait", id, "--timeout-min", "0"],
        AGENT,
    )?;
    assert_sign_in(
        w,
        &waited,
        "wait observes a Flow run stopped for auth_required",
    )?;
    check(
        w,
        "wait still prints the observed run",
        waited.json["runId"] == id,
    )?;

    let accounts = w.zhome.join("accounts.json");
    let expired = w.dir.join("expired-codex");
    fs::create_dir(&expired)?;
    let account_input = json!({"accounts": [
        {"name": "expired", "codexHome": expired},
        {"name": "default", "codexHome": f.codex},
    ]});
    fs::write(&accounts, serde_json::to_vec(&account_input)?)?;
    observe(
        w,
        observations,
        "rpcAccounts",
        serde_json::from_slice(&fs::read(&accounts)?)?,
    );
    let rpc_fixture = w.dir.join("fake-codex-auth-rpc.mjs");
    fs::write(&rpc_fixture, AUTH_RPC_FIXTURE)?;
    let rpc = invoke(
        w,
        exe,
        &f.repo,
        &job_args("codex-auth-rpc", "60", brief, "text"),
        &[AGENT[0], ("ZODCHI_CODEX_BIN", path_arg(&rpc_fixture)?)],
    )?;
    assert_sign_in(w, &rpc, "Codex RPC authentication failure")?;
    let rpc_job = &rpc.json["job"];
    equal(
        w,
        "the gateway skips an unauthorized account/read and records unauthorized thread/start as auth_required",
        json!([rpc_job["status"], rpc_job["account"], rpc_job["accountsSkipped"]]),
        json!(["auth_required", "default", [{"account": "expired", "reason": "not signed in to a ChatGPT subscription"}]]),
    )?;
    check(
        w,
        "the job result retains its provider diagnostic",
        rpc_job["error"] == "thread/start: Expired private-token-fixture",
    )?;
    fs::remove_file(&accounts)?;

    let prompt = w.dir.join("held-prompt.txt");
    let role = w.dir.join("kept-thread.json");
    write_input(
        w,
        observations,
        "heldPrompt",
        &prompt,
        b"HOLD:agent-exit-code",
    )?;
    let role_input =
        json!({"mode": "work", "model": "fake-model", "effort": "low", "sandbox": "read-only"});
    fs::write(&role, serde_json::to_vec(&role_input)?)?;
    observe(
        w,
        observations,
        "keptThreadRole",
        serde_json::from_slice(&fs::read(&role)?)?,
    );
    let fake = selected_codex_fixture(false)?;
    let agent_fake = [AGENT[0], ("ZODCHI_CODEX_BIN", path_arg(&fake)?)];
    let role = path_arg(&role)?;
    let key = "held-codex";
    let mut run = job_args(key, "0", path_arg(&prompt)?, role).to_vec();
    run.push("--keep-thread");
    let pending = (|| -> io::Result<()> {
        let seen = invoke(w, exe, &f.repo, &run, &agent_fake)?;
        equal(
            w,
            "a live job returns code 3 with no sign-in envelope",
            json!([seen.code, seen.stderr]),
            json!([3, ""]),
        )?;
        check(w, "the stdout job record is pending", job_pending(&seen))?;
        for argv in [
            &["job", "--key", key][..],
            &["wait", "--key", key, "--wait-sec", "0"][..],
        ] {
            let seen = invoke(w, exe, &f.repo, argv, AGENT)?;
            equal(
                w,
                &format!("{} retains code 3 for a pending job", argv[0]),
                json!([seen.code, seen.stderr]),
                json!([3, ""]),
            )?;
            check(
                w,
                &format!("{} prints the pending job record", argv[0]),
                job_pending(&seen),
            )?;
        }
        Ok(())
    })();
    // Always release the fixture worker, including when a pending assertion fails.
    let released = w.release("agent-exit-code");
    pending?;
    released?;
    let finished = invoke(
        w,
        exe,
        &f.repo,
        &["wait", "--key", key, "--wait-sec", "60"],
        AGENT,
    )?;
    equal(
        w,
        "the pending job finishes and keeps its thread on the selected account",
        json!([
            finished.code,
            finished.json["job"]["account"],
            finished.json["job"]["threadId"]
        ]),
        json!([0, "default", "thread-1"]),
    )?;

    let account_input = json!({"accounts": [{"name": "replacement", "codexHome": f.codex}]});
    fs::write(&accounts, serde_json::to_vec(&account_input)?)?;
    observe(
        w,
        observations,
        "replacementAccounts",
        serde_json::from_slice(&fs::read(&accounts)?)?,
    );
    let mut run = job_args("removed-thread-account", "60", brief, role).to_vec();
    run.extend(["--resume", key]);
    let missing = invoke(w, exe, &f.repo, &run, &agent_fake)?;
    equal(
        w,
        "a removed resume account retains the terminal status without a sign-in envelope",
        json!([missing.code, missing.json["job"]["status"], missing.stderr]),
        json!([2, "auth_required", ""]),
    )?;
    check(
        w,
        "the job result explains how the account is missing",
        contains(
            &missing.json["job"]["error"],
            "accounts.json no longer lists",
        ),
    )
}

// The shared fake does not emit RPC-level authorization errors for these methods.
// This app-server fixture serves only the protocol needed by the authentication case.
const AUTH_RPC_FIXTURE: &str = r#"import path from "node:path";
import readline from "node:readline";

if (process.argv[2] !== "app-server") process.exit(0);
const expired = path.basename(process.env.CODEX_HOME) === "expired-codex";
const results = {
  initialize: {},
  "account/read": { account: { type: "chatgpt" } },
  "account/rateLimits/read": { ordinaryUsageAllowed: true },
  "config/read": { config: {} },
};
for await (const line of readline.createInterface({ input: process.stdin })) {
  const { id, method } = JSON.parse(line);
  if (id == null) continue;
  const denied = (expired && method === "account/read") || method === "thread/start";
  const error = denied
    ? { code: -32000, message: "Expired private-token-fixture", data: { codexErrorInfo: "unauthorized" } }
    : { code: -32601, message: "Unexpected fixture method " + method };
  const response = !denied && Object.hasOwn(results, method) ? { id, result: results[method] } : { id, error };
  console.log(JSON.stringify(response));
}
"#;

fn assert_sign_in(w: &mut World, result: &Invocation, note: &str) -> io::Result<()> {
    let line = result
        .stderr
        .strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    check(
        w,
        &format!("{note}: stderr has one line"),
        line.is_some_and(|line| !line.is_empty() && !line.contains(['\r', '\n'])),
    )?;
    let envelope: Value = serde_json::from_str(&result.stderr)?;
    let error = &envelope["error"];
    equal(
        w,
        &format!("{note}: code 3 is a sign-in failure"),
        json!([result.code, error["kind"], error["exitCode"]]),
        json!([3, "sign-in", 3]),
    )?;
    check(
        w,
        &format!("{note}: the sign-in hint omits provider diagnostics"),
        contains(&error["hint"], "codex login") && !result.stderr.contains("private-token-fixture"),
    )
}

fn job_pending(result: &Invocation) -> bool {
    matches!(
        result.json["job"]["status"].as_str(),
        Some("queued" | "running")
    )
}

fn job_args<'a>(key: &'a str, seconds: &'a str, prompt: &'a str, role: &'a str) -> [&'a str; 9] {
    [
        "run",
        "--role",
        role,
        "--key",
        key,
        "--prompt",
        prompt,
        "--wait-sec",
        seconds,
    ]
}

struct Invocation {
    code: i32,
    stdout: String,
    stderr: String,
    json: Value,
}

fn invoke(
    w: &mut World,
    exe: &Path,
    cwd: &Path,
    argv: &[&str],
    overrides: &[(&str, &str)],
) -> io::Result<Invocation> {
    let argv: Vec<_> = argv.iter().map(|arg| (*arg).to_owned()).collect();
    let (code, stdout, stderr) = w.command_with_env(exe, &argv, cwd, overrides)?;
    let json = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    Ok(Invocation {
        code,
        stdout,
        stderr,
        json,
    })
}

fn report(status: &str, writes: Value) -> Value {
    json!({
        "status": status, "flowWrites": writes, "summary": status, "criteria": [],
        "questions": [], "changedFiles": [], "checks": [],
    })
}

fn approve(f: &FlowWorld) -> io::Result<()> {
    f.answer("review 1", &FlowWorld::review("approved", vec![]))
}

fn start(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    observations: &mut Observations,
    mut extra: Value,
    overrides: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    extra["mode"] = json!("agent");
    let args = w.dir.join(ARGS_FILE);
    f.args(&args, &extra)?;
    observe(
        w,
        observations,
        "args",
        serde_json::from_slice(&fs::read(&args)?)?,
    );
    let (code, result) = f.run(w, exe, &args, overrides)?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn resume(w: &mut World, f: &FlowWorld, exe: &Path, id: &str) -> io::Result<(i32, Value)> {
    let (code, result) = f.resume(w, exe, id, &[])?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn git(w: &mut World, f: &FlowWorld, argv: &[&str]) -> io::Result<String> {
    let mut args = vec!["-C".into(), path_arg(&f.repo)?.into()];
    args.extend(argv.iter().map(|arg| (*arg).to_owned()));
    let (code, stdout, stderr) = w.command(Path::new("git"), &args, &f.repo)?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "git {} failed ({code}): {}",
            argv.join(" "),
            stderr.trim()
        )));
    }
    Ok(stdout)
}

fn commits(
    w: &mut World,
    f: &FlowWorld,
    observations: &mut Observations,
    name: &str,
) -> io::Result<usize> {
    let stdout = git(w, f, &["rev-list", &format!("{}..HEAD", f.base)])?;
    let count = stdout.lines().filter(|line| !line.is_empty()).count();
    observe(w, observations, name, json!(count));
    Ok(count)
}

fn steps(
    w: &World,
    f: &FlowWorld,
    observations: &mut Observations,
    name: &str,
) -> io::Result<Vec<String>> {
    let steps = f.steps()?;
    observe(w, observations, name, json!(steps));
    Ok(steps)
}

fn turns(
    w: &World,
    f: &FlowWorld,
    observations: &mut Observations,
    name: &str,
) -> io::Result<Vec<Value>> {
    let turns = FlowWorld::journal(&f.codex.join("fake-turns.jsonl"))?;
    let observed: Vec<_> = turns
        .iter()
        .map(|turn| {
            // Presence is significant for the recorded thread/start arguments.
            let mut observed = serde_json::Map::new();
            for key in ["step", "ephemeral", "resumed", "cwd", "prompt"] {
                if let Some(value) = turn.get(key) {
                    observed.insert(key.to_owned(), value.clone());
                }
            }
            observed
        })
        .collect();
    observe(w, observations, name, json!(observed));
    Ok(turns)
}

fn turn(turns: &[Value], index: usize) -> io::Result<&Value> {
    turns
        .get(index)
        .ok_or_else(|| io::Error::other(format!("missing fake turn {index}")))
}

fn same_cwd(first: &Value, next: &Value) -> io::Result<bool> {
    fn cwd(turn: &Value) -> io::Result<std::path::PathBuf> {
        let path = Path::new(field(turn, "cwd")?);
        // Finished Flow runs may already have removed the workspace.
        real_path(path).or_else(|_| std::path::absolute(path))
    }
    let first = cwd(first)?;
    let next = cwd(next)?;
    if cfg!(windows) {
        Ok(first.to_string_lossy().to_lowercase() == next.to_string_lossy().to_lowercase())
    } else {
        Ok(first == next)
    }
}

fn journal(w: &World, result: &Value) -> io::Result<Vec<Value>> {
    let file = Path::new(field(result, "journal")?).join("events.jsonl");
    FlowWorld::journal(&fixture_path(w, &file)?)
}

fn fixture_path(w: &World, path: &Path) -> io::Result<std::path::PathBuf> {
    let path = real_path(path)?;
    if !path.starts_with(&w.root) {
        return Err(io::Error::other(format!(
            "path outside the fixture: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn read_text(
    w: &World,
    observations: &mut Observations,
    name: &str,
    path: &Path,
) -> io::Result<String> {
    let bytes = fs::read(path)?;
    observe(w, observations, name, json!(bytes));
    String::from_utf8(bytes).map_err(io::Error::other)
}

fn write_input(
    w: &World,
    observations: &mut Observations,
    name: &str,
    path: &Path,
    bytes: &[u8],
) -> io::Result<()> {
    fs::write(path, bytes)?;
    observe(w, observations, name, json!(fs::read(path)?));
    Ok(())
}

fn path_arg(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other(format!("non-UTF-8 path: {}", path.display())))
}

fn field<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value[name]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing {name} in fixture output")))
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|value| value.contains(text))
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    let recorded = name.split_once(": ").map_or(name, |(prefix, _)| prefix);
    w.assertion(recorded.into(), passed)
        .map_err(|_| io::Error::other(format!("assertion failed: {name}")))
}

fn equal(w: &mut World, name: &str, actual: Value, expected: Value) -> io::Result<()> {
    check(w, name, actual == expected)
}

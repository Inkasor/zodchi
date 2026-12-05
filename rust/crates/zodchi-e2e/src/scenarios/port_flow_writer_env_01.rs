use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    env, fs, io,
    path::{Path, PathBuf},
};

const ID: &str = "flow-writer-env";
const SCRIPT: &str = "writer-env-fixture.mjs";
const VERIFY: &str = "node writer-env-fixture.mjs verify";
const PRIVATE_WORD: &str = "fixturewriterlabel";
const PRIVATE_NAME: &str = "FIXTUREWRITERLABEL_BUILD_MODE";
const PRIVATE_VALUE: &str = "fixture-mode";
const WRITERS: [&str; 2] = ["write", "write continue 1"];
const ENV_SET: &str = "shell_environment_policy.set";
const ROOTS: &str = "sandbox_workspace_write.writable_roots";

// Preserve JSON.stringify's field order in the committed fixture.
const VERIFY_CONFIG: &str = concat!(
    r#"{"env":{"FLOW_CHECK_CACHE":"{cache}","CARGO_BUILD_JOBS":"6"},"#,
    r#""writerEnv":{"CARGO_TARGET_DIR":"{writerCache}/target","CARGO_BUILD_JOBS":"4","FIXTUREWRITERLABEL_BUILD_MODE":"fixture-mode"},"#,
    r#""writerBlockedTools":["cargo","rustc","cargo"],"#,
    r#""setup":["node writer-env-fixture.mjs setup"]}"#,
);

const NESTED_RUSTC_SOURCE: &str = r#"const { spawnSync } = require("node:child_process");
const child = spawnSync("rustc", ["--version", "private-fixture-tool-arg"], { encoding: "utf8" });
process.stderr.write(child.stderr || child.error?.message || "");
process.exit(child.status ?? 1);"#;

// The Flow app-server fixture runs this through its flowNodeTest interface.
// Setup and verification use the same checked-in fixture script via the real check runner.
const NODE_FIXTURE: &str = r#"import assert from "node:assert/strict";
      import fs from "node:fs";
      import path from "node:path";
      import { spawnSync } from "node:child_process";
      const { CARGO_BUILD_JOBS: jobs, CARGO_TARGET_DIR: target, FLOW_CHECK_CACHE: checkCache } = process.env;
      const spawn = (tool, args, env) => spawnSync(tool, args, { env, encoding: "utf8", timeout: 15000, windowsHide: true });
      if (process.argv[2] === "setup") {
        assert.ok(path.isAbsolute(checkCache));
        assert.equal(jobs, "4");
        assert.equal(path.normalize(target), path.join(checkCache, "writer", "target"));
        assert.ok(fs.statSync(path.dirname(target)).isDirectory());
        fs.writeFileSync(path.join(path.dirname(target), "setup-ready"), "ready");
      } else if (process.argv[2] === "verify") {
        assert.ok(path.isAbsolute(checkCache));
        assert.equal(jobs, "6");
        assert.equal(path.normalize(target), path.join(checkCache, "check", "target"));
        for (const tool of ["cargo", "rustc"]) {
          const expected = fs.realpathSync.native(path.join(__FIXTURE_TOOLS__, tool + __FIXTURE_EXT__));
          const allowed = spawn(tool, ["-p", "require('node:fs').realpathSync.native(process.execPath)"], process.env);
          assert.equal(allowed.status, 0, allowed.stderr || allowed.error?.message);
          assert.equal(allowed.stdout.trim(), expected, tool + " resolves to the permitted fixture executable");
        }
        for (const step of ["write", "write continue 1"]) {
          assert.equal(fs.readFileSync(path.join(checkCache, "writer", step + "-guarded"), "utf8"), "guarded");
        }
      } else {
        // The fake app-server records thread/start config. Apply its shell settings to real child processes.
        const turn = fs.readFileSync(path.join(process.env.CODEX_HOME, "fake-turns.jsonl"), "utf8")
          .trim().split("\n").map(JSON.parse).at(-1);
        const set = turn.config["shell_environment_policy.set"];
        const env = { ...process.env };
        for (const key of Object.keys(env)) {
          if (process.platform === "win32" && Object.keys(set).some(name => name.toUpperCase() === key.toUpperCase())) {
            delete env[key];
          }
        }
        Object.assign(env, set);
        const denied = (result, tool) => {
          assert.equal(result.status, 126, result.stderr || result.error?.message);
          assert.ok(result.stderr.includes(tool + " is blocked during the writer turn"));
          assert.ok(result.stderr.includes("Flow runs the configured checks after handoff"));
          assert.ok(!result.stderr.includes("receipt could not be recorded"));
        };
        denied(spawn("cargo", ["--version", "private-fixture-tool-arg"], env), "cargo");
        denied(spawn("node", ["-e", __NESTED_RUSTC_SOURCE__], env), "rustc");
        assert.equal(spawn("node", ["-e", "process.stdout.write('benign')"], env).stdout, "benign");
        const inbox = turn.config["sandbox_workspace_write.writable_roots"].at(-1);
        fs.writeFileSync(path.join(inbox, "0".repeat(32) + ".json"), JSON.stringify({ tool: "node", invokedAtMs: Date.now() }));
        fs.writeFileSync(path.join(inbox, "1".repeat(32) + ".json"), JSON.stringify({
          tool: "cargo", invokedAtMs: Date.now(), path: turn.cwd,
        }));
        fs.writeFileSync(path.join(inbox, "." + "2".repeat(32) + ".tmp"), JSON.stringify({ tool: "cargo", invokedAtMs: Date.now() }));
        fs.writeFileSync(path.join(path.dirname(set.CARGO_TARGET_DIR), turn.step + "-guarded"), "guarded");
      }
    "#;

pub fn flow_writer_env(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(bin, out, scratch, ID, ID, run)
}

fn run(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let tool_bin = w.dir.join("fixture-tools");
    let search_path = fixture_tools(&tool_bin)?;
    let env = [("PATH", search_path.as_str())];
    let config = f.repo.join(".zodchi/verify.json");
    fs::write(
        w.zhome.join("private-words.txt"),
        format!("{PRIVATE_WORD}\n"),
    )?;
    fs::create_dir_all(f.repo.join(".zodchi"))?;
    fs::write(&config, VERIFY_CONFIG)?;
    fs::write(
        f.repo.join(SCRIPT),
        NODE_FIXTURE
            .replace(
                "__FIXTURE_EXT__",
                &serde_json::to_string(env::consts::EXE_SUFFIX)?,
            )
            .replace(
                "__NESTED_RUSTC_SOURCE__",
                &serde_json::to_string(NESTED_RUSTC_SOURCE)?,
            )
            .replace("__FIXTURE_TOOLS__", &serde_json::to_string(&tool_bin)?),
    )?;
    git(&f.repo, &["add", "--", ".zodchi/verify.json", SCRIPT])?;
    fixture_commit(
        &f.repo,
        &["-qm", "Declare the writer environment and a setup fixture"],
    )?;

    for (step, status, writes) in [
        (WRITERS[0], "more", json!({"src/math.mjs": FIXED})),
        (WRITERS[1], "done", json!({})),
    ] {
        f.answer(
            step,
            &json!({
                "status": status, "flowWrites": writes, "flowNodeTest": SCRIPT,
                "summary": "Clamp implementation", "criteria": [], "questions": [],
                "changedFiles": [], "checks": [],
            }),
        )?;
    }
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    let args = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
    f.args(&args, &json!({"mode": "agent", "verify": [VERIFY]}))?;
    let (cut, _) = f.run(
        w,
        exe,
        &args,
        &[env[0], ("ZODCHI_FLOW_CUT", "submit write")],
    )?;
    check(
        w,
        "the package reaches its first writer turn after setup",
        cut == 75,
    )?;
    write_json(&config, &json!({"writerEnv": {"CARGO_BUILD_JOBS": "1"}}))?;
    let run_id = fs::read_dir(w.zhome.join("flows"))?
        .next()
        .transpose()?
        .and_then(|entry| entry.file_name().into_string().ok())
        .ok_or_else(|| missing("Flow run directory"))?;
    let (cut, _) = f.resume(
        w,
        exe,
        &run_id,
        &[
            env[0],
            ("ZODCHI_FLOW_CUT", "writer guard completed write continue 1"),
        ],
    )?;
    check(
        w,
        "the continuation invokes the stand-ins before the cut",
        cut == 75,
    )?;
    let status_args = ["status".into(), run_id.clone()];
    let (_, status) = f.command(w, exe, &status_args, &env)?;
    let denials = &status.unwrap_or(Value::Null)["writerToolDenials"];
    observe(w, observations, "denialsAtContinuationCut", denials.clone());
    check(
        w,
        "the first turn projected receipts and the cut interrupted the second projection",
        denials["count"] == 2,
    )?;

    let (exit, result) = f.resume(w, exe, &run_id, &env)?;
    let result = result.unwrap_or(Value::Null);
    check(
        w,
        "the resumed package finishes with passing checks",
        exit == 0 && result["approved"] == true,
    )?;
    let verified = array(&result["verification"]["evidence"], "verification evidence")?
        .iter()
        .filter(|row| row["source"] == "args.verify")
        .map(|row| json!([row["command"], row["exitCode"]]))
        .collect::<Vec<_>>();
    check(
        w,
        "engine verification runs with the check environment",
        json!(verified) == json!([[VERIFY, 0]]),
    )?;

    let journal = Path::new(
        result["journal"]
            .as_str()
            .ok_or_else(|| missing("journal path"))?,
    );
    let run = read_json(&journal.join("run.json"))?;
    let plan = &run["verificationPlan"];
    let check_cache = Path::new(
        plan["env"]["FLOW_CHECK_CACHE"]
            .as_str()
            .ok_or_else(|| missing("FLOW_CHECK_CACHE"))?,
    );
    let cache = check_cache.join("writer");
    observe(w, observations, "pinnedVerificationPlan", plan.clone());
    check(
        w,
        "the run retains and deduplicates the tool policy from the base",
        plan["writerBlockedTools"] == json!(["cargo", "rustc"]),
    )?;
    check(
        w,
        "the check cache is under the Zodchi home",
        check_cache
            .parent()
            .is_some_and(|parent| same_path(parent, &w.zhome.join("flow-cache"))),
    )?;
    check(
        w,
        "the pinned writer cache uses the same repo slug",
        path_matches(&plan["writerCache"], &cache),
    )?;
    let setup_ready = fs::read_to_string(cache.join("setup-ready"))?;
    observe(w, observations, "setupMarker", json!(setup_ready));
    check(
        w,
        "setup writes to the resolved writer cache",
        setup_ready == "ready",
    )?;

    check_turns(w, observations, &f, journal, &cache, &tool_bin)?;
    let events = FlowWorld::journal(&journal.join("events.jsonl"))?;
    let expected_denials = check_denials(w, observations, &events, journal, &run_id)?;
    let (_, status) = f.command(w, exe, &status_args, &env)?;
    let denials = &status.unwrap_or(Value::Null)["writerToolDenials"];
    observe(w, observations, "denialsAfterResume", denials.clone());
    check(
        w,
        "status exposes the projected denials",
        *denials == expected_denials,
    )?;
    let (exit, _) = f.resume(w, exe, &run_id, &env)?;
    check(w, "a finished run can be resumed again", exit == 0)?;
    let (_, status) = f.command(w, exe, &status_args, &env)?;
    let denials = &status.unwrap_or(Value::Null)["writerToolDenials"];
    observe(
        w,
        observations,
        "denialsAfterRepeatedResume",
        denials.clone(),
    );
    check(
        w,
        "repeated resume leaves status unchanged",
        *denials == expected_denials,
    )?;

    let writers = w.zhome.join("flow-writers").join(&run_id);
    let prepared = events.iter().any(|row| row["kind"] == "writer prepared");
    let exists = writers.try_exists()?;
    // Other cleanup records (such as temp leftovers) precede the workspace removal.
    let cleanup = events
        .iter()
        .find(|row| row["kind"] == "cleanup" && row.get("items").is_some());
    observe(
        w,
        observations,
        "writerCleanup",
        json!({
            "prepared": prepared, "workspaceExists": exists, "event": cleanup,
        }),
    );
    check(w, "a writer workspace was prepared", prepared)?;
    check(w, "the finished run has no writer workspace", !exists)?;
    check(
        w,
        "the journal records the workspace and its reclaimed bytes",
        cleanup.is_some_and(|row| {
            row["bytesFreed"].as_u64().is_some_and(|bytes| bytes > 0)
                && row["items"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["kind"] == "writer-workspace"
                            && item["removed"] == true
                            && path_matches(&item["path"], &writers)
                    })
                })
        }),
    )?;
    let (exit, handoff) =
        f.command(w, exe, &["status".into(), run_id, "--handoff".into()], &env)?;
    let handoff = handoff.unwrap_or(Value::Null);
    check(
        w,
        "handoff still reports the approved run",
        exit == 0 && handoff["status"] == "finished" && handoff["verdict"] == "approved",
    )
}

fn check_turns(
    w: &mut World,
    observations: &mut Observations,
    f: &FlowWorld,
    journal: &Path,
    cache: &Path,
    tool_bin: &Path,
) -> io::Result<()> {
    let turns = FlowWorld::journal(&f.codex.join("fake-turns.jsonl"))?;
    let steps = turns.iter().map(|turn| &turn["step"]).collect::<Vec<_>>();
    observe(w, observations, "turnSteps", json!(steps));
    check(
        w,
        "each turn runs once",
        json!(steps) == json!(["write", "write continue 1", "review 1"]),
    )?;
    for (turn, step) in turns.iter().zip(WRITERS) {
        let settings = &turn["config"][ENV_SET];
        let keys = settings
            .as_object()
            .map(|obj| obj.keys().map(String::as_str).collect::<BTreeSet<_>>());
        let roots = array(&turn["config"][ROOTS], "writable roots")?;
        let token = roots
            .get(1)
            .and_then(Value::as_str)
            .and_then(|root| Path::new(root).file_name())
            .and_then(|name| name.to_str())
            .ok_or_else(|| missing("writer inbox token"))?;
        let guard_bin = journal.join("writer-guard-bin").join(token);
        let search = settings["PATH"]
            .as_str()
            .ok_or_else(|| missing("writer PATH"))?;
        let mut paths = env::split_paths(search);
        let guard_path = paths.next();
        let normal_path = paths.next();
        let prompt = turn["prompt"]
            .as_str()
            .ok_or_else(|| missing("fake writer prompt"))?;
        let no_build_rule = prompt.contains("Do not build or run tests");
        let guard_visible =
            prompt.contains(token) || prompt.contains(guard_bin.to_string_lossy().as_ref());
        let names_visible = ["CARGO_TARGET_DIR", "CARGO_BUILD_JOBS"]
            .iter()
            .all(|&name| prompt.contains(name));
        let cache_visible = prompt.contains(cache.to_string_lossy().as_ref());
        let private_visible = prompt.to_lowercase().contains(PRIVATE_WORD);
        observe(
            w,
            observations,
            "writerTurn",
            json!({
                "step": step, "envKeys": keys, "jobs": settings["CARGO_BUILD_JOBS"],
                "target": settings["CARGO_TARGET_DIR"], "guardPath": guard_path, "normalPath": normal_path,
                "roots": roots, "noBuildRule": no_build_rule, "guardVisible": guard_visible,
                "variableNamesVisible": names_visible, "cacheVisible": cache_visible,
                "privateValue": settings[PRIVATE_NAME], "privatePrefixVisible": private_visible,
            }),
        );
        check(
            w,
            &format!("{step} receives the writer variables and native guard settings"),
            keys == Some(BTreeSet::from([
                "CARGO_TARGET_DIR",
                "CARGO_BUILD_JOBS",
                PRIVATE_NAME,
                "PATH",
            ])),
        )?;
        check(
            w,
            &format!("{step} receives the pinned job limit"),
            settings["CARGO_BUILD_JOBS"] == "4",
        )?;
        check(
            w,
            &format!("{step} receives the pinned Cargo target"),
            path_matches(&settings["CARGO_TARGET_DIR"], &cache.join("target")),
        )?;
        check(
            w,
            &format!("{step} prepends the native stand-ins"),
            guard_path
                .as_deref()
                .is_some_and(|path| same_path(path, &guard_bin)),
        )?;
        check(
            w,
            &format!("{step} keeps the normal fixture tools behind the guard"),
            normal_path
                .as_deref()
                .is_some_and(|path| same_path(path, tool_bin)),
        )?;
        check(
            w,
            &format!("{step} adds only the per-turn inbox to the existing writer cache root"),
            roots.len() == 2
                && path_matches(&roots[0], cache)
                && path_matches(&roots[1], &journal.join("writer-guard-inboxes").join(token)),
        )?;
        check(
            w,
            &format!("{step} has the no-build rule with no guard paths or token"),
            no_build_rule && !guard_visible,
        )?;
        check(
            w,
            &format!("{step} names the variables in the prompt"),
            names_visible && !cache_visible,
        )?;
        check(
            w,
            &format!("{step} keeps the screened variable in the shell configuration"),
            settings[PRIVATE_NAME] == PRIVATE_VALUE,
        )?;
        check(
            w,
            &format!("{step} omits the private prefix from the prompt"),
            !private_visible,
        )?;
    }
    let review = &turns[2]["config"];
    observe(w, observations, "reviewConfig", review.clone());
    check(
        w,
        "the review turn receives neither the writer variables nor the writable root",
        *review == json!({}),
    )
}

fn check_denials(
    w: &mut World,
    observations: &mut Observations,
    events: &[Value],
    journal: &Path,
    run_id: &str,
) -> io::Result<Value> {
    let checks = events
        .iter()
        .filter(|row| row["kind"] == "done")
        .filter_map(|row| {
            let first = row["result"]["checks"].as_array()?.first()?;
            Some(json!([row["step"], first["exitCode"]]))
        })
        .collect::<Vec<_>>();
    observe(w, observations, "writerCheckExits", json!(checks));
    check(
        w,
        "the guard fixture passes in both writer workspaces",
        json!(checks) == json!([["write", 0], ["write continue 1", 0]]),
    )?;
    let intents = events
        .iter()
        .filter(|row| row["writerBuildGuard"]["mode"] == "native")
        .collect::<Vec<_>>();
    let steps = intents.iter().map(|row| &row["step"]).collect::<Vec<_>>();
    let tokens = intents
        .iter()
        .map(|row| row["writerBuildGuard"]["token"].as_str())
        .collect::<BTreeSet<_>>();
    observe(
        w,
        observations,
        "nativeGuardIntents",
        json!(intents
            .iter()
            .map(|row| json!({
                "step": row["step"], "guard": row["writerBuildGuard"], "request": row["request"],
            }))
            .collect::<Vec<_>>()),
    );
    check(
        w,
        "both writer turns pin native enforcement",
        json!(steps) == json!(WRITERS),
    )?;
    check(
        w,
        "each turn has a separate inbox",
        tokens.len() == 2 && !tokens.contains(&None),
    )?;
    for intent in intents {
        let request_path = intent["request"]
            .as_str()
            .ok_or_else(|| missing("writer request path"))?;
        let request = read_json(&journal.join(request_path))?;
        let settings = request["role"]["config"][ENV_SET]
            .as_object()
            .ok_or_else(|| missing("pinned writer shell settings"))?;
        let has_path = settings.contains_key("PATH");
        observe(
            w,
            observations,
            "pinnedRequest",
            json!({"step": intent["step"], "hasPath": has_path}),
        );
        check(w, "the pinned request omits inherited PATH", !has_path)?;
    }
    let denials = events
        .iter()
        .filter(|row| row["kind"] == "writer tool denied")
        .collect::<Vec<_>>();
    observe(w, observations, "projectedDenials", json!(denials));
    let mut pairs = denials
        .iter()
        .map(|row| (row["step"].as_str(), row["tool"].as_str()))
        .collect::<Vec<_>>();
    pairs.sort_unstable();
    check(
        w,
        "resume projects the complete direct and nested receipts exactly once",
        pairs
            == [
                (Some(WRITERS[0]), Some("cargo")),
                (Some(WRITERS[0]), Some("rustc")),
                (Some(WRITERS[1]), Some("cargo")),
                (Some(WRITERS[1]), Some("rustc")),
            ],
    )?;
    let ids = denials
        .iter()
        .map(|row| row["id"].as_str())
        .collect::<BTreeSet<_>>();
    check(
        w,
        "each invocation gets a unique receipt",
        ids.len() == 4 && !ids.contains(&None),
    )?;
    let fields = BTreeSet::from([
        "kind",
        "id",
        "runId",
        "step",
        "round",
        "attempt",
        "tool",
        "invokedAtMs",
        "seq",
        "at",
    ]);
    check(
        w,
        "denials contain only the bounded public fields",
        denials.iter().all(|row| {
            row["runId"] == run_id
                && row["round"] == 0
                && row["attempt"] == 1
                && row.as_object().is_some_and(|obj| {
                    obj.keys().map(String::as_str).collect::<BTreeSet<_>>() == fields
                })
        }),
    )?;
    let latest = denials
        .iter()
        .max_by_key(|row| (row["invokedAtMs"].as_i64(), row["seq"].as_i64()));
    Ok(json!({"count": denials.len(), "latest": latest}))
}

fn fixture_tools(dir: &Path) -> io::Result<String> {
    let inherited = env::var_os("PATH").unwrap_or_default();
    let node_name = format!("node{}", env::consts::EXE_SUFFIX);
    let node = env::split_paths(&inherited)
        .map(|entry| entry.join(&node_name))
        .find(|file| {
            let Ok(meta) = fs::metadata(file) else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                meta.is_file() && meta.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            meta.is_file()
        })
        .ok_or_else(|| missing("Node executable on PATH"))?;
    fs::create_dir(dir)?;
    for tool in ["cargo", "rustc"] {
        let target = dir.join(format!("{tool}{}", env::consts::EXE_SUFFIX));
        fs::copy(&node, &target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(target, fs::Permissions::from_mode(0o755))?;
        }
    }
    env::join_paths(std::iter::once(dir.to_owned()).chain(env::split_paths(&inherited)))
        .map_err(io::Error::other)?
        .into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "fixture PATH must be UTF-8"))
}

fn same_path(left: &Path, right: &Path) -> bool {
    fn normalize(path: &Path) -> PathBuf {
        real_path(path).unwrap_or_else(|_| {
            let mut normalized = PathBuf::new();
            for part in path.components() {
                if part == std::path::Component::ParentDir {
                    normalized.pop();
                } else {
                    normalized.push(part.as_os_str());
                }
            }
            normalized
        })
    }
    let (left, right) = (normalize(left), normalize(right));
    if cfg!(windows) {
        left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
    } else {
        left == right
    }
}

fn path_matches(value: &Value, expected: &Path) -> bool {
    value
        .as_str()
        .is_some_and(|actual| same_path(Path::new(actual), expected))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn array<'a>(value: &'a Value, name: &str) -> io::Result<&'a [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| missing(name))
}

fn missing(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("missing {name}"))
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    w.assertion(name.into(), passed)
}

pub(super) const STAGE_FIXTURES: [&str; 2] = [".p-fixture", ".p-deadbeef"];

pub(super) fn write_slot_check(
    repo: &Path,
    project: &str,
    trace: &Path,
    release: &Path,
    background_ready: &Path,
    background_release: &Path,
    background_write: &Path,
) -> io::Result<()> {
    let project = serde_json::to_string(project)?;
    let stage_like_fixtures = serde_json::to_string(&STAGE_FIXTURES)?;
    let trace = serde_json::to_string(trace)?;
    let release = serde_json::to_string(release)?;
    let background_ready = serde_json::to_string(background_ready)?;
    let background_release = serde_json::to_string(background_release)?;
    let background_write = serde_json::to_string(background_write)?;
    // Node is the check tool under test, including its inherited background process on Windows.
    fs::write(
        repo.join("slot-check.mjs"),
        format!(
            r#"
import fs from "node:fs";
import {{ spawn }} from "node:child_process";
const phase = process.argv[2];
const project = {project};
const stageLikeFixtures = {stage_like_fixtures};
const backgroundReady = {background_ready};
const backgroundRelease = {background_release};
const waitFor = async (file) => {{
  const deadline = Date.now() + 45000;
  while (!fs.existsSync(file)) {{
    if (Date.now() >= deadline) throw new Error("Timed out waiting for " + file);
    await new Promise(resolve => setTimeout(resolve, 25));
  }}
}};
if (phase === "descendant") {{
  await waitFor(backgroundRelease);
  process.exit(0);
}}
if (phase === "background") {{
  const descendants = backgroundReady + ".descendants";
  const spawnDescendant = () => {{
    const child = spawn(process.execPath, [process.argv[1], "descendant"], {{ stdio: "ignore", windowsHide: true }});
    child.unref();
    fs.appendFileSync(descendants, String(child.pid) + "\n");
  }};
  spawnDescendant();
  let spawnedDuringRelease = 0;
  const timer = setInterval(() => {{
    if (fs.existsSync({release}) && spawnedDuringRelease < 8) {{
      spawnDescendant();
      spawnedDuringRelease++;
    }}
  }}, 25);
  const ready = backgroundReady + ".tmp";
  fs.writeFileSync(ready, String(process.pid));
  fs.renameSync(ready, backgroundReady);
  await waitFor(backgroundRelease);
  clearInterval(timer);
  fs.writeFileSync({background_write}, "a previous check is still running");
  process.exit(0);
}}
const cache = process.env.CHECK_SLOT_CACHE;
if (!cache || !fs.statSync(cache).isDirectory()) throw new Error("Expected the declared cache directory");
const record = event => fs.appendFileSync({trace}, JSON.stringify({{ project, phase, event, at: Date.now() }}) + "\n");
record("start");
if (project === "first" && phase === "check") {{
  fs.writeFileSync("../fixture", "created by the cheap check");
  for (const fixture of stageLikeFixtures) {{
    fs.mkdirSync("../" + fixture);
    fs.writeFileSync("../" + fixture + "/input", fixture);
  }}
}}
if (project === "first" && phase === "verify") {{
  if (fs.readFileSync("../fixture", "utf8") !== "created by the cheap check") throw new Error("The original checkout was lost");
  for (const fixture of stageLikeFixtures) {{
    if (fs.readFileSync("../" + fixture + "/input", "utf8") !== fixture) throw new Error("The sibling fixture was lost");
  }}
  if (process.platform === "win32") {{
    spawn(process.execPath, [process.argv[1], "background"], {{ stdio: "ignore", windowsHide: true }}).unref();
    await waitFor(backgroundReady);
  }}
  await waitFor({release});
}}
if (project === "second" && phase === "check" && process.platform === "win32") {{
  // The previous command has exited. Its worker must be gone before this holder can use the slot.
  const pid = Number(fs.readFileSync(backgroundReady, "utf8"));
  if (!Number.isInteger(pid) || pid <= 0) throw new Error("The background worker did not record its PID");
  try {{
    process.kill(pid, 0);
    throw new Error("The previous check's background process is still alive");
  }} catch (error) {{
    if (error.code !== "ESRCH") throw error;
  }}
  const descendants = fs.readFileSync(backgroundReady + ".descendants", "utf8").trim().split("\n");
  if (descendants.length === 0) throw new Error("No descendant was recorded");
  for (const value of descendants) {{
    const descendant = Number(value);
    if (!Number.isInteger(descendant) || descendant <= 0) throw new Error("Invalid descendant PID");
    try {{
      process.kill(descendant, 0);
      throw new Error("A previous check descendant is still alive");
    }} catch (error) {{
      if (error.code !== "ESRCH") throw error;
    }}
  }}
  fs.writeFileSync(backgroundRelease, "");
}}
record("end");
"#
        ),
    )
}

pub(super) fn write_slot_order(
    repo: &Path,
    name: &str,
    trace: &Path,
    release: &Path,
) -> io::Result<()> {
    let trace = serde_json::to_string(trace)?;
    let release = serde_json::to_string(release)?;
    let first = name == "first" || name == "younger" || name == "older";
    fs::write(
        repo.join("slot-order.mjs"),
        format!(
            r#"
import fs from "node:fs";
const trace = {trace};
fs.appendFileSync(trace, "{name} start\n");
if ({first}) {{
  const deadline = Date.now() + 45000;
  while (!fs.existsSync({release})) {{
    if (Date.now() >= deadline) throw new Error("Timed out waiting for the check release");
    await new Promise(resolve => setTimeout(resolve, 25));
  }}
}}
fs.appendFileSync(trace, "{name} end\n");
"#
        ),
    )
}

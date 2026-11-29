use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const MATH: &str = "src/math.mjs";
const OTHER_PATH: &str = "src/other.mjs";
const OTHER: &str = "export const other = 1;\n";
const CHANGED_OTHER: &str = "export const other = 2;\n";
const CHECK: &str = "test/math.test.mjs";

pub fn flow_edits_approve(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-edits-approve";
    with_trace(bin, out, scratch, id, id, |w, exe| {
        let f = FlowWorld::create(w)?;
        let file = f.repo.join(MATH);
        let original = STUB.replace('\n', "\r\n");
        git(&f.repo, &["config", "core.autocrlf", "false"])?;
        fs::write(&file, &original)?;
        git(&f.repo, &["add", "--", MATH])?;
        fixture_commit(&f.repo, &["-qm", "CRLF fixture"])?;
        let base = git(&f.repo, &["rev-parse", "HEAD"])?;
        answer_patch(
            &f,
            vec![edits(
                &f,
                MATH,
                &original,
                &[
                    ("=> x;\n", "=> Math.min(hi, Math.max(lo, x));\n"),
                    (
                        "export const clamp",
                        "// Keep x inside the range.\nexport const clamp",
                    ),
                ],
            )?],
        )?;
        approve_review(&f)?;
        let args = args_file(w, &f, &json!({}))?;
        let (code, _) = f.run(w, exe, &args, &[("ZODCHI_FLOW_CUT", "apply write")])?;
        check(w, "cut after applying both edits", code == 75)?;
        let expected = format!("// Keep x inside the range.\n{FIXED}").replace('\n', "\r\n");
        check(
            w,
            "only the addressed ranges change and new lines use CRLF",
            fs::read(&file)? == expected.as_bytes(),
        )?;
        let id = first_entry(&w.zhome.join("flows"))?;
        let (code, result) = resume(w, &f, exe, &id, &[])?;
        let count = git(&f.repo, &["rev-list", "--count", &format!("{base}..HEAD")])?;
        equal(
            w,
            "the recorded plan is reconciled, checked and committed once",
            json!([code, result["verdict"], count, f.steps()?]),
            json!([0, "approved", "1", ["write", "review 1"]]),
        )
    })
}

pub fn flow_edits_refused(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    with_trace(
        bin,
        out,
        scratch,
        "flow-edits-refused",
        "flow-edits-absent",
        |w, exe| {
            let cases: [(&str, &[(&str, &str)], &str); 4] = [
                (
                    "absent",
                    &[("not in the file", "changed")],
                    "no exact match",
                ),
                ("ambiguous", &[("x", "value")], "matches more than once"),
                (
                    "overlap",
                    &[("export const", "const"), ("const clamp", "const value")],
                    "edits overlap",
                ),
                ("stale", &[("=> x;", "=> lo;")], "stale patch"),
            ];
            for (index, (name, replacements, reason)) in cases.into_iter().enumerate() {
                if index != 0 {
                    *w = w.next_fixture(&format!("flow-edits-{name}"))?;
                }
                let f = FlowWorld::create(w)?;
                let original = if name == "stale" { FIXED } else { STUB };
                let edit = edits(&f, MATH, original, replacements)?;
                answer_patch(
                    &f,
                    vec![f.modify_from(OTHER_PATH, OTHER, CHANGED_OTHER)?, edit],
                )?;
                let (code, result) = start(w, &f, exe, &json!({"files": [MATH, OTHER_PATH]}))?;
                equal(
                    w,
                    &format!("{name}: refused before checks or review"),
                    json!([code, f.commits()?.len(), f.steps()?]),
                    json!([2, 0, ["write"]]),
                )?;
                equal(
                    w,
                    &format!("{name}: the run retains the patch"),
                    json!([
                        result["status"],
                        f.claim()?.unwrap_or(Value::Null)["status"]
                    ]),
                    json!(["waiting", "open"]),
                )?;
                check(
                    w,
                    &format!("{name}: the result names the conflict"),
                    result["stoppedAt"]
                        .as_str()
                        .is_some_and(|text| text.contains(reason)),
                )?;
                let (_, resumed) = resume(w, &f, exe, run_id(&result)?, &[])?;
                equal(
                    w,
                    &format!("{name}: replay does not call the writer again"),
                    json!([resumed["status"], f.steps()?]),
                    json!(["waiting", ["write"]]),
                )?;
                check(
                    w,
                    "the conflicting file is untouched",
                    fs::read(f.repo.join(MATH))? == STUB.as_bytes(),
                )?;
                check(
                    w,
                    "the earlier valid change was not applied",
                    fs::read(f.repo.join(OTHER_PATH))? == OTHER.as_bytes(),
                )?;
            }

            *w = w.next_fixture("flow-edits-folder")?;
            let folder = FlowWorld::create(w)?;
            answer_patch(
                &folder,
                vec![
                    folder.modify_from(MATH, STUB, FIXED)?,
                    folder.modify_from("src", STUB, FIXED)?,
                ],
            )?;
            let (code, waiting) = start(w, &folder, exe, &json!({"extendClaim": true}))?;
            equal(
                w,
                "a folder path retains the whole patch",
                json!([
                    code,
                    waiting["status"],
                    folder.claim()?.unwrap_or(Value::Null)["status"]
                ]),
                json!([2, "waiting", "open"]),
            )?;
            check(
                w,
                "the folder refusal is explained",
                contains(&waiting["question"], "folder"),
            )?;
            check(
                w,
                "the valid change is not applied early",
                fs::read(folder.repo.join(MATH))? == STUB.as_bytes(),
            )?;

            *w = w.next_fixture("flow-edits-protected")?;
            let f = FlowWorld::create(w)?;
            let original = fs::read_to_string(f.repo.join(CHECK))?;
            let replacements = [("clamp ok", "verified clamp")];
            answer_patch(&f, vec![edits(&f, CHECK, &original, &replacements)?])?;
            let (code, result) = start(w, &f, exe, &json!({"files": [CHECK]}))?;
            equal(
                w,
                "a protected edit waits for the owner's decision",
                json!([code, result["status"], result["protectedChanged"]]),
                json!([2, "waiting", [CHECK]]),
            )?;
            check(
                w,
                "the check is untouched",
                fs::read(f.repo.join(CHECK))? == original.as_bytes(),
            )?;

            for decision in ["allow", "drop"] {
                *w = w.next_fixture(&format!("flow-edits-protected-{decision}"))?;
                let f = FlowWorld::create(w)?;
                let before = fs::read_to_string(f.repo.join(CHECK))?;
                answer_patch(
                    &f,
                    vec![
                        f.modify_from(MATH, STUB, FIXED)?,
                        edits(&f, CHECK, &before, &replacements)?,
                    ],
                )?;
                approve_review(&f)?;
                let (code, waiting) = start(w, &f, exe, &json!({"files": [MATH, CHECK]}))?;
                equal(
                    w,
                    "the expert patch awaits a decision",
                    json!([code, waiting["status"]]),
                    json!([2, "waiting"]),
                )?;
                let allow = decision == "allow";
                let answer = w.dir.join("protected-decision.txt");
                fs::write(
                    &answer,
                    if allow {
                        serde_json::to_string(&[CHECK])?
                    } else {
                        "drop".into()
                    },
                )?;
                let id = run_id(&waiting)?;
                let (code, _) = f.command(
                    w,
                    exe,
                    &[
                        "reply".into(),
                        id.into(),
                        if allow { "--allow-files" } else { "--file" }.into(),
                        answer.to_string_lossy().into_owned(),
                    ],
                    &[],
                )?;
                check(w, "the owner decision is recorded", code == 0)?;
                let (code, resumed) = resume(w, &f, exe, id, &[])?;
                equal(
                    w,
                    "the saved expert patch is replayed",
                    json!([code, resumed["approved"], f.steps()?]),
                    json!([0, true, ["write", "review 1"]]),
                )?;
                let expected = if allow {
                    before.replacen("clamp ok", "verified clamp", 1)
                } else {
                    before
                };
                check(
                    w,
                    "the decision controls the check edit",
                    fs::read(f.repo.join(CHECK))? == expected.as_bytes(),
                )?;
            }
            Ok(())
        },
    )
}

pub fn flow_apply_claim_retry(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-apply-claim-retry";
    with_trace(bin, out, scratch, id, id, |w, exe| {
        let f = FlowWorld::create(w)?;
        let normalized = f.repo.to_string_lossy().replace('\\', "/");
        let folded = if cfg!(windows) {
            normalized.to_lowercase()
        } else {
            normalized
        };
        // The JS replacement works on UTF-16 code units.
        let slug: String = folded
            .encode_utf16()
            .map(|unit| match unit {
                48..=57 | 65..=90 | 97..=122 => char::from(unit as u8),
                _ => '-',
            })
            .collect();
        let dir = f.home.join(".zodchi/packages").join(slug);
        fs::create_dir_all(&dir)?;
        let other_claim = dir.join("other.json");
        let claim = |status| json!({"label": "other", "status": status, "files": [OTHER_PATH]});
        fs::write(&other_claim, serde_json::to_vec(&claim("open"))?)?;
        answer_patch(
            &f,
            vec![
                f.modify_from(MATH, STUB, FIXED)?,
                f.modify_from(OTHER_PATH, OTHER, CHANGED_OTHER)?,
            ],
        )?;
        approve_review(&f)?;
        let (code, waiting) = start(w, &f, exe, &json!({"extendClaim": true}))?;
        equal(
            w,
            "the conflict parks the run",
            json!([
                code,
                waiting["status"],
                f.claim()?.unwrap_or(Value::Null)["status"]
            ]),
            json!([2, "waiting", "open"]),
        )?;
        check(
            w,
            "the conflicting package is named",
            contains(&waiting["question"], "other"),
        )?;
        check(
            w,
            "nothing was applied",
            fs::read(f.repo.join(MATH))? == STUB.as_bytes(),
        )?;
        fs::write(other_claim, serde_json::to_vec(&claim("closed"))?)?;
        let (code, resumed) = resume(w, &f, exe, run_id(&waiting)?, &[])?;
        equal(
            w,
            "the saved patch applies without another writer call",
            json!([code, resumed["approved"], f.steps()?]),
            json!([0, true, ["write", "review 1"]]),
        )?;
        check(
            w,
            "the newly available path is applied",
            fs::read(f.repo.join(OTHER_PATH))? == CHANGED_OTHER.as_bytes(),
        )
    })
}

pub fn flow_index_reconcile_worktree(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-index-reconcile-worktree";
    with_trace(bin, out, scratch, id, id, |w, exe| {
        let f = FlowWorld::create(w)?;
        answer_patch(&f, vec![f.modify_from(MATH, STUB, FIXED)?])?;
        let args = args_file(w, &f, &json!({}))?;
        let (code, _) = f.run(w, exe, &args, &[("ZODCHI_FLOW_CUT", "index 1")])?;
        check(w, "cut after preparing the index", code == 75)?;
        let file = f.repo.join(MATH);
        let user_text = format!("{FIXED}// Updated while the run was stopped.\n");
        fs::write(&file, &user_text)?;
        let id = first_entry(&w.zhome.join("flows"))?;
        let (code, result) = resume(w, &f, exe, &id, &[])?;
        equal(
            w,
            "the checked tree is stale",
            json!([code, result["stoppedAt"]]),
            json!([2, "commit (the work tree changed after the checks)"]),
        )?;
        check(
            w,
            "the unpublished entry is no longer staged",
            git(&f.repo, &["diff", "--cached", "--name-only"])?.is_empty(),
        )?;
        equal(
            w,
            "the user's edit stays in the work tree",
            json!([fs::read_to_string(file)?, f.commits()?.len(), f.steps()?]),
            json!([user_text, 0, ["write"]]),
        )
    })
}

pub fn flow_index_rollback(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-index-rollback";
    with_trace(bin, out, scratch, id, id, |w, exe| {
        let f = FlowWorld::create(w)?;
        answer_patch(
            &f,
            vec![
                f.modify_from(MATH, STUB, FIXED)?,
                f.modify_from(OTHER_PATH, OTHER, CHANGED_OTHER)?,
            ],
        )?;
        approve_review(&f)?;
        let args = args_file(w, &f, &json!({"files": [MATH, OTHER_PATH]}))?;
        let (code, _) = f.run(w, exe, &args, &[("ZODCHI_FLOW_CUT", "apply write")])?;
        check(w, "cut before starting the checks", code == 75)?;
        fs::write(
            f.repo.join("unrelated.mjs"),
            "export const unrelated = true;\n",
        )?;
        git(&f.repo, &["add", "--", MATH, "unrelated.mjs"])?;
        let id = first_entry(&w.zhome.join("flows"))?;
        let (code, _) = resume(w, &f, exe, &id, &[("ZODCHI_FLOW_CUT", "index 1")])?;
        check(
            w,
            "cut after adjusting the index and before moving the branch",
            code == 75,
        )?;
        let hooks = f.repo.join(".git/hooks");
        fs::create_dir_all(&hooks)?;
        let hook = hooks.join("reference-transaction");
        write_rollback_hook(&hook)?;
        let (code, failed) = resume(w, &f, exe, &id, &[])?;
        equal(
            w,
            "the reference transaction did not publish a commit",
            json!([
                code,
                failed["stoppedAt"],
                git(&f.repo, &["rev-parse", "HEAD"])?
            ]),
            json!([2, "infrastructure at commit 1", f.base]),
        )?;
        let staged = git(&f.repo, &["diff", "--cached", "--name-only"])?;
        let mut paths: Vec<_> = staged.split('\n').collect();
        paths.sort_unstable();
        check(
            w,
            "the candidate version already staged by the user and the unrelated staging survive",
            paths == [MATH, "unrelated.mjs"],
        )?;
        check(
            w,
            "the index entry changed by the engine returned to its original blob",
            git(&f.repo, &["show", ":src/other.mjs"])? + "\n" == OTHER,
        )?;
        fs::remove_file(hook)?;
        let (code, resumed) = resume(w, &f, exe, &id, &[])?;
        equal(
            w,
            "after the error is cleared, the saved run finishes without a second writer turn",
            json!([code, resumed["verdict"], f.commits()?.len(), f.steps()?]),
            json!([0, "approved", 1, ["write", "review 1"]]),
        )
    })
}

pub fn flow_claim_close_error(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-claim-close-error";
    with_trace(bin, out, scratch, id, id, |w, exe| {
        let f = FlowWorld::create(w)?;
        answer_patch(&f, vec![f.modify_from(MATH, STUB, FIXED)?])?;
        approve_review(&f)?;
        let args = args_file(w, &f, &json!({}))?;
        let (code, _) = f.run(w, exe, &args, &[("ZODCHI_FLOW_CUT", "result")])?;
        check(w, "cut after saving the result", code == 75)?;
        let claims = f.home.join(".zodchi/packages");
        let claim = claims.join(first_entry(&claims)?).join("clamp.json");
        let saved = fs::read(&claim)?;
        fs::write(&claim, "{")?;
        let id = first_entry(&w.zhome.join("flows"))?;
        let (code, blocked) = resume(w, &f, exe, &id, &[])?;
        equal(
            w,
            "an unreadable claim prevents approval",
            json!([code, blocked["approved"], blocked["stoppedAt"]]),
            json!([2, false, "infrastructure at close claim"]),
        )?;
        check(
            w,
            "the error includes the actual closure failure",
            contains(&blocked["infra"], "cannot parse claim"),
        )?;
        fs::write(&claim, saved)?;
        let (code, result) = resume(w, &f, exe, &id, &[])?;
        equal(
            w,
            "the retry closes the claim and returns the saved verdict",
            json!([
                code,
                result["verdict"],
                f.claim()?.unwrap_or(Value::Null)["status"],
                f.commits()?.len(),
                f.steps()?
            ]),
            json!([0, "approved", "done", 1, ["write", "review 1"]]),
        )
    })
}

fn with_trace(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    fixture: &str,
    run: impl FnOnce(&mut World, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let (result, root, commands, assertions) = match World::for_scenario(out, scratch, fixture) {
        Ok(mut w) => {
            let result = run(&mut w, &exe);
            (result, json!(w.root), w.commands, w.assertions)
        }
        Err(error) => {
            fs::create_dir_all(out)?;
            (Err(error), json!(scratch), vec![], vec![])
        }
    };
    let verdict = if result.is_ok() { "pass" } else { "fail" };
    let receipt = json!({
        "scenario": id, "root": root, "commands": commands, "assertions": assertions, "verdict": verdict,
    });
    fs::write(
        out.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&receipt)?,
    )?;
    result
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    // Trace.ok records the portion before a colon followed by a space.
    let recorded = name.split_once(": ").map_or(name, |(prefix, _)| prefix);
    w.assertion(recorded.into(), passed)
        .map_err(|_| io::Error::other(format!("assertion failed: {name}")))
}

fn equal(w: &mut World, name: &str, actual: Value, expected: Value) -> io::Result<()> {
    check(w, name, actual == expected)
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|value| value.contains(text))
}

fn edits(
    f: &FlowWorld,
    path: &str,
    original: &str,
    replacements: &[(&str, &str)],
) -> io::Result<Value> {
    let mut change = f.modify_from(path, original, "")?;
    change["content"] = Value::Null;
    change["edits"] = Value::Array(
        replacements
            .iter()
            .map(|(old, new)| json!({"old": old, "new": new}))
            .collect(),
    );
    Ok(change)
}

fn answer_patch(f: &FlowWorld, changes: Vec<Value>) -> io::Result<()> {
    f.answer(
        "write",
        &FlowWorld::patch(changes, "clamp keeps x in range"),
    )
}

fn approve_review(f: &FlowWorld) -> io::Result<()> {
    f.answer("review 1", &FlowWorld::review("approved", vec![]))
}

fn args_file(w: &World, f: &FlowWorld, extra: &Value) -> io::Result<PathBuf> {
    let file = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
    f.args(&file, extra)?;
    Ok(file)
}

fn start(w: &mut World, f: &FlowWorld, exe: &Path, extra: &Value) -> io::Result<(i32, Value)> {
    let args = args_file(w, f, extra)?;
    let (code, result) = f.run(w, exe, &args, &[])?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn resume(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    id: &str,
    env: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    let (code, result) = f.resume(w, exe, id, env)?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn run_id(result: &Value) -> io::Result<&str> {
    result["runId"]
        .as_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Flow runId"))
}

fn first_entry(dir: &Path) -> io::Result<String> {
    let entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    let entry = entries
        .into_iter()
        .map(|entry| entry.file_name())
        .min()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("empty directory {}", dir.display()),
            )
        })?;
    entry
        .into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 fixture entry"))
}

fn write_rollback_hook(path: &Path) -> io::Result<()> {
    let script = b"#!/bin/sh\nif [ \"$1\" = prepared ]; then exit 1; fi\n";
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o755);
    }
    io::Write::write_all(&mut options.open(path)?, script)
}

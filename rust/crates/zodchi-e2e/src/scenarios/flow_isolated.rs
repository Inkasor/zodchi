use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

pub fn apply(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let mut w = World::for_scenario(out, scratch, "flow-isolated-apply")?;
    let result = (|| -> io::Result<()> {
        let f = FlowWorld::create(&mut w)?;
        let exe = bin.join(if cfg!(windows) {
            "zodchi.exe"
        } else {
            "zodchi"
        });
        let math = "src/math.mjs";
        let other = "src/other.mjs";
        let closed = format!("// final round\n{FIXED}");
        fs::write(f.repo.join(other), "// staged user work\n")?;
        git(&f.repo, &["add", "--", other])?;
        fs::write(f.repo.join(other), "// unstaged user work\n")?;
        f.answer(
            "write",
            &FlowWorld::patch(
                vec![f.modify_from(math, STUB, FIXED)?],
                "clamp keeps x in range",
            ),
        )?;
        f.answer(
            "review 1",
            &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
        )?;
        f.answer(
            "close 1",
            &FlowWorld::patch(
                vec![f.modify_from(math, FIXED, &closed)?],
                "clamp keeps x in range",
            ),
        )?;
        f.answer("review 2", &FlowWorld::review("approved", vec![]))?;
        let args = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
        f.args(&args, &json!({"isolated":true}))?;
        let (code, approved) = f.run(&mut w, &exe, &args, &[])?;
        let approved = approved.unwrap_or(Value::Null);
        w.assertion(
            "review and application are separate".into(),
            code == 0 && approved["application"]["status"] == "pending",
        )?;
        let run = approved["runId"].as_str().unwrap_or("").to_owned();
        let candidate = approved["candidate"]["commit"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let (code, handoff) = f.status(&mut w, &exe, &run, &["--handoff".into()])?;
        let handoff = handoff.unwrap_or(Value::Null);
        w.assertion(
            "another chat can read exact application receipts".into(),
            code == 0
                && handoff["candidate"]["commit"] == candidate
                && handoff["review"]["verdict"] == "approved"
                && handoff["application"]["status"] == "pending",
        )?;
        w.assertion(
            "the handoff excludes historical conversation and review prose".into(),
            !handoff.to_string().contains("rounds"),
        )?;
        w.assertion(
            "approval does not advance the branch or modify project files/index".into(),
            git(&f.repo, &["rev-parse", "HEAD"])? == f.base
                && fs::read_to_string(f.repo.join(math))? == STUB
                && git(&f.repo, &["show", ":src/math.mjs"])? == STUB.trim(),
        )?;
        w.assertion(
            "the cumulative candidate is a single commit on the target base".into(),
            git(&f.repo, &["rev-parse", &format!("{candidate}^")])? == f.base,
        )?;
        let steps = f.steps()?;
        fs::write(f.repo.join(math), "// user's overlapping edit\n")?;
        let (code, _) = f.command(&mut w, &exe, &["apply".into(), run.clone()], &[])?;
        w.assertion(
            "application preserves a user's edit in a claimed file".into(),
            code == 2 && fs::read_to_string(f.repo.join(math))? == "// user's overlapping edit\n",
        )?;
        fs::write(f.repo.join(math), STUB)?;
        for cut in ["candidate files", "candidate index", "candidate branch"] {
            let (code, _) = f.command(
                &mut w,
                &exe,
                &["apply".into(), run.clone()],
                &[("ZODCHI_FLOW_CUT", cut)],
            )?;
            w.assertion(format!("application interrupted at {cut}"), code == 75)?;
        }
        let (code, applied) = f.command(&mut w, &exe, &["apply".into(), run.clone()], &[])?;
        w.assertion(
            "the exact approved SHA is the only commit to reach the branch".into(),
            code == 0
                && applied.unwrap_or(Value::Null)["status"] == "applied"
                && git(&f.repo, &["rev-parse", "HEAD"])? == candidate
                && fs::read_to_string(f.repo.join(math))? == closed,
        )?;
        w.assertion(
            "application recovery preserves other staging, files and model receipts".into(),
            git(&f.repo, &["show", ":src/other.mjs"])? == "// staged user work"
                && fs::read_to_string(f.repo.join(other))? == "// unstaged user work\n"
                && f.steps()? == steps,
        )?;
        let (_, status) = f.status(&mut w, &exe, &run, &[])?;
        w.assertion(
            "status records completion of application".into(),
            status.unwrap_or(Value::Null)["result"]["application"]["status"] == "applied",
        )?;
        w = w.next_fixture("flow-isolated-apply-moved")?;
        let moved = FlowWorld::create(&mut w)?;
        moved.answer(
            "write",
            &FlowWorld::patch(
                vec![moved.modify_from(math, STUB, FIXED)?],
                "clamp keeps x in range",
            ),
        )?;
        moved.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let args = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
        moved.args(&args, &json!({"isolated":true}))?;
        let (code, ready) = moved.run(&mut w, &exe, &args, &[])?;
        w.assertion(
            "a candidate is approved before the target moves".into(),
            code == 0,
        )?;
        let ready = ready.unwrap_or(Value::Null);
        let old = ready["candidate"]["commit"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let run = ready["runId"].as_str().unwrap_or("").to_owned();
        fixture_commit(
            &moved.repo,
            &["-qm", "empty target commit", "--allow-empty"],
        )?;
        fs::write(
            moved.repo.join("new-on-target.txt"),
            "Commit on the target.\n",
        )?;
        git(&moved.repo, &["add", "--", "new-on-target.txt"])?;
        fixture_commit(&moved.repo, &["-qm", "unrelated target change"])?;
        let tip = git(&moved.repo, &["rev-parse", "HEAD"])?;
        fs::write(moved.repo.join(other), "Staged work.\n")?;
        git(&moved.repo, &["add", "--", other])?;
        fs::write(moved.repo.join(other), "Unstaged work.\n")?;
        let (code, _) = moved.command(
            &mut w,
            &exe,
            &["apply".into(), run.clone()],
            &[("ZODCHI_FLOW_CUT", "candidate branch")],
        )?;
        w.assertion(
            "the moved application can be interrupted after advancing the branch".into(),
            code == 75,
        )?;
        let (code, landed) = moved.command(&mut w, &exe, &["apply".into(), run], &[])?;
        let landed = landed.unwrap_or(Value::Null);
        let head = git(&moved.repo, &["rev-parse", "HEAD"])?;
        let parent = git(&moved.repo, &["rev-parse", "HEAD^"])?;
        let tree = git(&moved.repo, &["rev-parse", "HEAD^{tree}"])?;
        w.assertion(
            "the candidate is a new commit on the moved target".into(),
            head != old,
        )?;
        w.assertion(
            "the result records both commits and the recovered tree".into(),
            code == 0
                && landed["commit"] == head
                && landed["candidateCommit"] == old
                && landed["tree"] == tree
                && parent == tip,
        )?;
        w.assertion(
            "the applied tree changes only the candidate path relative to the new parent".into(),
            git(
                &moved.repo,
                &[
                    "diff-tree",
                    "--no-commit-id",
                    "--name-only",
                    "-r",
                    &tip,
                    &head,
                ],
            )? == math,
        )?;
        w.assertion(
            "the path uses the exact reviewed blob".into(),
            git(&moved.repo, &["rev-parse", "HEAD:src/math.mjs"])?
                == git(&moved.repo, &["rev-parse", &format!("{old}:src/math.mjs")])?,
        )?;
        w.assertion(
            "the new commit preserves the author and message".into(),
            git(
                &moved.repo,
                &["show", "-s", "--format=%an%n%ae%n%aI%n%B", &head],
            )? == git(
                &moved.repo,
                &["show", "-s", "--format=%an%n%ae%n%aI%n%B", &old],
            )?,
        )?;
        w.assertion(
            "recovery preserves the target's files and local staging without a new review".into(),
            fs::read_to_string(moved.repo.join(math))? == FIXED
                && fs::read_to_string(moved.repo.join("new-on-target.txt"))?
                    == "Commit on the target.\n"
                && git(&moved.repo, &["show", ":src/other.mjs"])? == "Staged work."
                && fs::read_to_string(moved.repo.join(other))? == "Unstaged work.\n"
                && moved.steps()? == ["write", "review 1"],
        )?;
        Ok(())
    })();
    let verdict = if result.is_ok() { "pass" } else { "fail" };
    fs::write(
        out.join("flow-isolated-apply.json"),
        serde_json::to_vec_pretty(
            &json!({"scenario":"flow-isolated-apply","root":w.root,"commands":w.commands,"assertions":w.assertions,"verdict":verdict}),
        )?,
    )?;
    result
}

use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{copy_flow_files, FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{env, fs, io, path::Path};

#[cfg(unix)]
use std::os::unix::fs::symlink as symlink_file;
#[cfg(windows)]
use std::os::windows::fs::symlink_file;

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const ORIGINAL_OTHER: &str = "export const other = 1;\n";
const CLOSED: &str = concat!(
    "// clamp keeps x between lo and hi.\n",
    "export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n",
);
const PATCH_SUMMARY: &str = "clamp keeps x in range";

pub fn flow_seed_independence(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-seed-independence",
        "flow-copy-link-fixture",
        |w, _, observations| {
            check_copy_links(w, observations)?;

            *w = w.next_fixture("flow-seed-independence-a")?;
            let first = FlowWorld::create(w)?;
            *w = w.next_fixture("flow-seed-independence-b")?;
            let second = FlowWorld::create(w)?;

            fs::write(first.repo.join(MATH), "first\n")?;
            fs::write(second.repo.join(MATH), "second\n")?;
            git_probe(w, &first, &["add", MATH])?;
            git_probe(w, &second, &["add", MATH])?;

            let first_index = git_probe(w, &first, &["show", ":src/math.mjs"])?;
            w.assertion(
                "first index retains its own content".into(),
                first_index == "first",
            )?;
            let second_index = git_probe(w, &second, &["show", ":src/math.mjs"])?;
            w.assertion(
                "second index retains its own content".into(),
                second_index == "second",
            )?;
            let first_tree = git_probe(w, &first, &["write-tree"])?;
            let second_tree = git_probe(w, &second, &["write-tree"])?;
            w.assertion("staged trees differ".into(), first_tree != second_tree)?;

            git_probe(w, &first, &["commit", "-q", "-m", "first"])?;
            let second_head = git_probe(w, &second, &["rev-parse", "HEAD"])?;
            w.assertion(
                "committing first leaves second HEAD unchanged".into(),
                second_head == second.base,
            )?;
            let second_math = fs::read(second.repo.join(MATH))?;
            observe(w, observations, "secondWorktreeMath", json!(second_math));
            w.assertion(
                "second worktree stays independent".into(),
                second_math.as_slice() == b"second\n",
            )
        },
    )
}

pub fn flow_round_exhaustion(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-round-exhaustion";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        f.answer(
            "write",
            &FlowWorld::patch(vec![f.modify_from(MATH, STUB, FIXED)?], PATCH_SUMMARY),
        )?;
        let review = FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]);
        f.answer("review 1", &review)?;
        f.answer(
            "close 1",
            &FlowWorld::patch(vec![f.modify_from(MATH, FIXED, CLOSED)?], "comment added"),
        )?;
        f.answer("review 2", &review)?;

        let (code, result) = start(w, &f, exe, 1, &json!({"rounds": 2}))?;
        w.assertion(
            "not approved, exit 2".into(),
            code == 2
                && result["verdict"] == "changes_requested"
                && result.get("approved").is_none(),
        )?;
        w.assertion(
            "stopped by the rounds rule".into(),
            result["status"] == "waiting" && result["stoppedAt"] == "review round limit",
        )?;
        let open = result["openFindings"].as_array();
        w.assertion(
            "the finding stays open".into(),
            open.is_some_and(|entries| {
                entries.len() == 1
                    && entries[0]
                        .as_str()
                        .is_some_and(|finding| finding.starts_with("F1 important"))
            }),
        )?;
        w.assertion(
            "the question goes back to a human".into(),
            contains(&result["question"], "After 2 review rounds")
                && contains(&result["question"], "expert")
                && contains(&result["question"], "close command"),
        )?;

        let count = f.commits()?.len();
        observe(w, observations, "commitCountAtStop", json!(count));
        w.assertion("both rounds were committed".into(), count == 2)?;

        let claim = f.claim()?.unwrap_or(Value::Null);
        observe(w, observations, "claimAtStop", claim["status"].clone());
        w.assertion(
            "the claim stays open while the owner decides".into(),
            claim["status"] == "open",
        )?;

        let steps = f.steps()?;
        observe(w, observations, "stepsAtStop", json!(steps));
        w.assertion(
            "no close after the last round".into(),
            steps
                .iter()
                .map(String::as_str)
                .filter(|step| step.starts_with("close"))
                .eq(["close 1"]),
        )
    })
}

pub fn flow_outside_claim(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-outside-claim";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let (code, branch) = start(w, &f, exe, 1, &json!({"branch": "elsewhere"}))?;
        w.assertion(
            "an unsupported option is refused".into(),
            code == 2 && contains(&branch["refused"], "args.branch is not supported"),
        )?;
        let (code, pass) = start(
            w,
            &f,
            exe,
            2,
            &json!({"checks": [{"cmd": "node test/math.test.mjs", "pass": "prints ok"}]}),
        )?;
        w.assertion(
            "a pass rule in words is refused".into(),
            code == 2 && contains(&pass["refused"], "exit code only"),
        )?;
        let claim = f.claim()?.unwrap_or(Value::Null);
        observe(w, observations, "claimAfterRefusals", claim.clone());
        let no_turns = if claim.is_null() {
            let steps = f.steps()?;
            observe(w, observations, "stepsAfterRefusals", json!(steps));
            steps.is_empty()
        } else {
            false
        };
        w.assertion(
            "neither claimed anything nor called a model".into(),
            no_turns,
        )?;

        f.answer(
            "write",
            &FlowWorld::patch(
                vec![
                    f.modify_from(MATH, STUB, FIXED)?,
                    f.modify_from(OTHER, ORIGINAL_OTHER, "export const other = 2;\n")?,
                ],
                PATCH_SUMMARY,
            ),
        )?;
        let (code, waiting) = start(w, &f, exe, 3, &json!({}))?;
        w.assertion(
            "the patch waits for a scope decision".into(),
            code == 2
                && waiting["stoppedAt"] == "patch outside the claim at apply write"
                && waiting["status"] == "waiting",
        )?;
        w.assertion(
            "the result names the file outside the claim".into(),
            waiting["outsideClaim"] == json!([OTHER]),
        )?;

        let math = fs::read(f.repo.join(MATH))?;
        observe(w, observations, "mathWhileWaiting", json!(math));
        let other = fs::read(f.repo.join(OTHER))?;
        observe(w, observations, "otherWhileWaiting", json!(other));
        w.assertion(
            "nothing of it was applied".into(),
            math == STUB.as_bytes() && other == ORIGINAL_OTHER.as_bytes(),
        )?;

        let count = f.commits()?.len();
        observe(w, observations, "commitCountWhileWaiting", json!(count));
        let steps = f.steps()?;
        observe(w, observations, "stepsWhileWaiting", json!(steps));
        w.assertion(
            "no commit, no review".into(),
            count == 0 && steps == ["write"],
        )?;

        let claim = f.claim()?.unwrap_or(Value::Null);
        observe(
            w,
            observations,
            "claimWhileWaiting",
            claim["status"].clone(),
        );
        w.assertion(
            "the same run retains its initial claim".into(),
            claim["status"] == "open",
        )?;

        let run_id = waiting["runId"]
            .as_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Flow runId"))?;
        let approved = w.dir.join("approve.json");
        let reply = [
            "flow".into(),
            "reply".into(),
            run_id.into(),
            "--allow-files".into(),
            approved.to_string_lossy().into_owned(),
        ];
        let cwd = w.dir.clone();
        fs::write(&approved, serde_json::to_vec(&[OTHER, "wrong.mjs"])?)?;
        observe(
            w,
            observations,
            "overbroadApprovalInput",
            json!(fs::read(&approved)?),
        );
        let (code, _, _) = w.command(exe, &reply, &cwd)?;
        w.assertion(
            "a scope decision cannot add arbitrary files".into(),
            code == 1,
        )?;

        fs::write(&approved, serde_json::to_vec(&[OTHER])?)?;
        observe(
            w,
            observations,
            "exactApprovalInput",
            json!(fs::read(&approved)?),
        );
        let (code, _, _) = w.command(exe, &reply, &cwd)?;
        w.assertion("the exact scope expansion is recorded".into(), code == 0)?;

        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let (code, finished) = f.resume(w, exe, run_id, &[])?;
        let finished = finished.unwrap_or(Value::Null);
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterResume", json!(steps));
        w.assertion(
            "the engine publishes the expanded patch without sending the write request again"
                .into(),
            code == 0
                && finished["runId"] == run_id
                && finished["claimAdded"] == json!([OTHER])
                && steps == ["write", "review 1"],
        )
    })
}

fn check_copy_links(w: &mut World, observations: &mut Observations) -> io::Result<()> {
    let source = w.dir.join("source");
    let hooks = source.join(".git/hooks");
    fs::create_dir_all(&source)?;
    fs::write(source.join("target"), "original\n")?;
    fs::create_dir_all(&hooks)?;
    let links = symlink_file("target", source.join("link"))
        .and_then(|()| symlink_file("missing-optional-hook", hooks.join("pre-commit")));
    if let Err(error) = links {
        // Windows can deny symlink creation even in an otherwise writable fixture.
        let unavailable = matches!(
            error.kind(),
            io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
        ) || (cfg!(windows) && error.raw_os_error() == Some(1314));
        if unavailable {
            observe(w, observations, "relativeSymlinksSupported", json!(false));
            eprintln!("relative symlink check unavailable: {error}");
            return Ok(());
        }
        return Err(error);
    }
    observe(w, observations, "relativeSymlinksSupported", json!(true));

    let first = w.dir.join("first");
    let second = w.dir.join("second");
    copy_flow_files(&source, &first)?;
    copy_flow_files(&source, &second)?;
    let optional_hook_exists = first.join(".git/hooks/pre-commit").try_exists()?;
    observe(
        w,
        observations,
        "optionalHookExists",
        json!(optional_hook_exists),
    );
    w.assertion(
        "dangling optional hook is omitted".into(),
        !optional_hook_exists,
    )?;

    let first_link = first.join("link");
    let copied_is_link = fs::symlink_metadata(&first_link)?.file_type().is_symlink();
    observe(
        w,
        observations,
        "copiedTemplateIsSymlink",
        json!(copied_is_link),
    );
    w.assertion(
        "copied template link is dereferenced".into(),
        !copied_is_link,
    )?;
    fs::write(first_link, "changed\n")?;

    let second_link = fs::read(second.join("link"))?;
    observe(w, observations, "secondLinkContents", json!(second_link));
    w.assertion(
        "another copy does not share the link target".into(),
        second_link.as_slice() == b"original\n",
    )?;
    let target = fs::read(source.join("target"))?;
    observe(w, observations, "sourceTargetContents", json!(target));
    w.assertion(
        "the seed link target remains unchanged".into(),
        target.as_slice() == b"original\n",
    )?;

    symlink_file("missing", source.join("broken"))?;
    let result = copy_flow_files(&source, &w.dir.join("broken-copy"));
    let error = result.as_ref().err().map(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            "ENOENT".into()
        } else {
            error.to_string()
        }
    });
    observe(w, observations, "brokenCopyError", json!(error));
    w.assertion(
        "a dangling link outside hooks still fails the copy".into(),
        error.as_deref() == Some("ENOENT"),
    )
}

fn git_probe(w: &mut World, f: &FlowWorld, args: &[&str]) -> io::Result<String> {
    let mut argv = vec!["-C".into(), f.repo.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    let dates: &[(&str, &str)] = if args.first() == Some(&"commit") {
        &[
            ("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z"),
            ("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z"),
        ]
    } else {
        &[]
    };
    let (code, stdout, stderr) =
        w.command_with_env(Path::new("git"), &argv, &env::current_dir()?, dates)?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "git {} failed ({code}): {}",
            args.join(" "),
            stderr.trim(),
        )));
    }
    Ok(stdout.trim().to_owned())
}

fn start(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    ordinal: u8,
    extra: &Value,
) -> io::Result<(i32, Value)> {
    let args = w
        .dir
        .join(format!("args-00000000-0000-4000-8000-{ordinal:012}.json"));
    f.args(&args, extra)?;
    let (code, result) = f.run(w, exe, &args, &[])?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|value| value.contains(text))
}

use crate::lab::*;
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

fn staged(l: &Lab, vars: &[(&str, &str)], flags: &[&str]) -> Out {
    let goal = l.dir.join("goal.txt");
    let mut args = vec!["staged", PROFILE, goal.to_str().unwrap()];
    args.extend_from_slice(flags);
    let mut command = l.project_cmd(&args);
    for (name, value) in vars {
        command.env(name, value);
    }
    l.launch(&mut command, &[])
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn is_receipt(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
}

fn ok_key(l: &Lab, flags: &[&str]) -> String {
    let out = staged(l, &[], flags);
    out.ok();
    let first = out.text().lines().next().expect("summary line");
    let summary: Value = serde_json::from_str(first).expect("summary must be JSON");
    let key = summary["key"].as_str().expect("summary key");
    assert!(is_uuid(key), "bad key {key}");
    key.to_owned()
}

fn snapshot(l: &Lab) -> (String, String, String) {
    (
        l.head(),
        l.git(&["status", "--porcelain", "--untracked-files=all"]),
        l.read("app/greet.js"),
    )
}

fn refused(l: &Lab, vars: &[(&str, &str)], flags: &[&str]) -> String {
    let before = snapshot(l);
    let out = staged(l, vars, flags);
    out.fail();
    assert_eq!(snapshot(l), before);
    format!("{}{}", out.stderr, out.stdout)
}

fn failure_line<'a>(output: &'a str, phase: &str) -> &'a str {
    let prefix = format!("staged {phase} phase failed: ");
    output
        .lines()
        .find(|text| text.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no {phase} failure line: {output}"))
}

fn state_dir(l: &Lab, key: &str) -> PathBuf {
    let mut roots = fs::read_dir(l.store.join("project-staged")).unwrap();
    let root = roots.next().expect("state root").unwrap().path();
    assert!(roots.next().is_none(), "one state root expected");
    root.join(format!("state-{key}"))
}

fn plan_failure(l: &Lab, out: &str, err: &str, expected: &str, resume: &[&str]) -> String {
    l.replies("plan", &[json!({"exit":2,"out":out,"err":err})]);
    let output = refused(l, &[], &[resume, &["--stop-after", "plan"][..]].concat());
    let key = output
        .lines()
        .find_map(|text| text.strip_prefix("staged key "))
        .unwrap_or_default();
    let line = failure_line(&output, "plan");
    let job = line
        .split_once("; gateway key ")
        .and_then(|(_, tail)| tail.split_once(';'))
        .map(|(id, _)| id)
        .unwrap_or_default();
    assert!(is_uuid(key) && is_uuid(job), "{output}");
    let reason = if expected.is_empty() {
        String::new()
    } else {
        format!(": {expected}")
    };
    assert_eq!(
        line,
        format!("staged plan phase failed: gateway failed (2){reason}, monitor key {job}; gateway key {job}; resume key {key}")
    );
    key.to_owned()
}

fn failed(error: &str) -> String {
    json!({"status":"failed","error":error}).to_string()
}

pub fn run() {
    scenario(
        "staged stops, resumes and commits without repeated calls",
        &[334],
        || {
            let l = Lab::greeting("valid");
            let before = snapshot(&l);
            let mut key = ok_key(&l, &["--stop-after", "plan"]);
            assert_eq!(l.calls().len(), 1);
            assert_eq!(snapshot(&l), before);
            for (stage, count) in [("write", 2), ("review", 3)] {
                key = ok_key(&l, &["--resume", &key, "--stop-after", stage]);
                assert_eq!(l.calls().len(), count);
                assert_eq!(snapshot(&l), before);
            }
            ok_key(&l, &["--resume", &key, "--commit"]);
            assert_eq!(l.calls(), ["plan", "author", "review"]);
            assert_eq!(l.git(&["rev-parse", "HEAD^"]), before.0);
            assert_eq!(
                l.git(&["diff", "--name-only", "HEAD^", "HEAD"]),
                "app/greet.js"
            );
            assert_eq!(
                l.git(&["status", "--porcelain", "--untracked-files=all"]),
                ""
            );
            assert_eq!(l.read("app/greet.js").replace("\r\n", "\n"), PATCHED);
        },
    );

    scenario(
        "staged requests open with purpose or role line",
        &[335],
        || {
            for purpose in [Some("Fixture product: greets people."), None] {
                let l = Lab::greeting("valid");
                if let Some(text) = purpose {
                    let mut profile = json_file(l.path(PROFILE));
                    profile["purpose"] = json!(text);
                    l.write(PROFILE, profile.to_string());
                    l.commit();
                }
                ok_key(&l, &["--stop-after", "review"]);
                assert_eq!(l.calls().len(), 3);
                for (role, opening) in [
                ("plan", "Plan how to achieve the goal within the allowed scope. Do not write a patch."),
                ("author", "Propose a source patch that achieves the goal."),
                ("review", "You are an independent reviewer. Do not trust the plan, the patch or any claim made about them."),
            ] {
                let expected: Vec<String> = purpose
                    .map(|text| format!("Purpose of the product: {text}"))
                    .into_iter()
                    .chain([opening.to_owned()])
                    .collect();
                let prompt = l.prompt(role, 0);
                let actual: Vec<&str> = prompt.split('\n').take(expected.len()).collect();
                assert_eq!(actual, expected);
            }
            }
        },
    );

    scenario("staged rejected review stays rejected", &[336], || {
        let l = Lab::greeting("valid");
        l.replies(
            "review",
            &[json!({"approved":false,"findings":["wrong greeting"]})],
        );
        let key = ok_key(&l, &["--stop-after", "write"]);
        assert_eq!(l.calls().len(), 2);
        refused(&l, &[], &["--resume", &key, "--commit"]);
        assert_eq!(l.calls().len(), 3);
        l.replies("review", &[json!({"approved":true,"findings":[]})]);
        let output = refused(&l, &[], &["--resume", &key, "--commit"]);
        assert!(output.contains("review rejected"), "{output}");
        assert_eq!(l.calls().len(), 3);
    });

    scenario(
        "staged changed goal is refused before model calls",
        &[337],
        || {
            let l = Lab::greeting("valid");
            let key = ok_key(&l, &["--stop-after", "plan"]);
            put(l.dir.join("goal.txt"), "change something else\n");
            refused(&l, &[], &["--resume", &key, "--commit"]);
            assert_eq!(l.calls().len(), 1);
        },
    );

    scenario("staged tampered patch is refused", &[338], || {
        let l = Lab::greeting("valid");
        let key = ok_key(&l, &["--stop-after", "write"]);
        let patch = fs::read_dir(state_dir(&l, &key).join("files"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .find(|entry| entry.file_name().to_string_lossy().starts_with("patch-"))
            .expect("saved patch")
            .path();
        let mut data = fs::read(&patch).unwrap();
        data.push(b' ');
        put(&patch, data);
        let output = refused(&l, &[], &["--resume", &key, "--commit"]);
        assert!(output.contains("saved patch changed"), "{output}");
        assert_eq!(l.calls().len(), 2);
    });

    scenario("staged moved HEAD is refused", &[339], || {
        let l = Lab::greeting("valid");
        let key = ok_key(&l, &["--stop-after", "review"]);
        l.git(&["commit", "--allow-empty", "-qm", "moved"]);
        let output = refused(&l, &[], &["--resume", &key, "--commit"]);
        assert!(output.contains("identity changed"), "{output}");
        assert_eq!(l.calls().len(), 3);
    });

    scenario("staged corrupt state is refused", &[340], || {
        let l = Lab::greeting("valid");
        let key = ok_key(&l, &["--stop-after", "plan"]);
        let file = state_dir(&l, &key).join("state.json");
        // Edit the text in place so that the saved key order is preserved.
        let text = read(&file);
        let review = r#""review":{"approved":true,"findings":[]}"#;
        let empty = r#""review":null"#;
        let tampered = if text.contains(empty) {
            text.replacen(empty, review, 1)
        } else {
            let data = text.find(r#""data""#).expect("saved data");
            let at = data + text[data..].find('{').expect("data object") + 1;
            format!("{}{review},{}", &text[..at], &text[at..])
        };
        put(&file, tampered);
        assert_eq!(
            json_file(&file)["data"]["review"],
            json!({"approved":true,"findings":[]})
        );
        let output = refused(&l, &[], &["--resume", &key, "--commit"]);
        assert!(output.contains("corrupt state"), "{output}");
        put(&file, "not json");
        let output = refused(&l, &[], &["--resume", &key, "--commit"]);
        assert!(output.contains("corrupt file"), "{output}");
        assert_eq!(l.calls().len(), 1);
    });

    scenario(
        "staged write dependency failure is explained",
        &[341],
        || {
            let l = Lab::greeting("valid");
            let key = ok_key(&l, &["--stop-after", "plan"]);
            let output = refused(
                &l,
                &[("Z3_PROJECT_DEPS", "npm")],
                &["--resume", &key, "--stop-after", "write"],
            );
            assert!(
                output.contains(
                    "staged write phase failed: project failed in dependencies phase, receipt key "
                ),
                "{output}"
            );
            assert!(
                output.contains("offline dependency cache (Z3_NPM_CACHE for npm)"),
                "{output}"
            );
            assert!(output.contains(&format!("resume key {key}")), "{output}");
            assert_eq!(l.calls().len(), 1);
        },
    );

    scenario("staged inapplicable edit is explained", &[342], || {
        let l = Lab::greeting("valid");
        let key = ok_key(&l, &["--stop-after", "plan"]);
        l.replies(
            "author",
            &[json!({"edits":[{"file":"app/greet.js","old":"absent text","new":"'hi'"}]})],
        );
        let output = refused(&l, &[], &["--resume", &key, "--stop-after", "write"]);
        let line = failure_line(&output, "write");
        assert!(
            line.starts_with("staged write phase failed: project failed in edit phase: "),
            "{output}"
        );
        let receipt = line
            .split_once("cannot find old text in app/greet.js, receipt key ")
            .and_then(|(_, tail)| tail.split_once("; resume key "))
            .map(|(id, _)| id)
            .unwrap_or_default();
        assert!(is_receipt(receipt), "{output}");
        assert!(line.ends_with(&format!("; resume key {key}")), "{output}");
        assert_eq!(l.calls().len(), 2);
    });

    scenario(
        "staged failed checks are saved then cleared",
        &[343],
        || {
            let l = Lab::greeting("reject");
            let mut profile = json_file(l.path(PROFILE));
            profile["checks"] = json!([l.probe("test", "valid"), l.probe("greeting", "reject")]);
            l.write(PROFILE, profile.to_string());
            l.commit();
            let key = ok_key(&l, &["--stop-after", "plan"]);
            let flags = ["--resume", key.as_str(), "--stop-after", "write"];
            let output = refused(&l, &[], &flags);
            let line = failure_line(&output, "write");
            let receipt = line
                .split_once("receipt key ")
                .and_then(|(_, tail)| tail.split_once(';'))
                .map(|(id, _)| id)
                .unwrap_or_default();
            assert!(is_receipt(receipt), "{output}");
            assert_eq!(
            line,
            format!("staged write phase failed: project failed in checks phase, receipt key {receipt}; failed checks: greeting (3); resume key {key}")
        );
            assert!(!output.contains("hidden-log-text"), "{output}");
            let file = state_dir(&l, &key).join("state.json");
            assert_eq!(
                json_file(&file)["data"]["writeFailure"],
                json!({"checks":[{"name":"greeting","code":3}]})
            );
            assert!(l.checks() >= 2);
            assert_eq!(l.calls().len(), 2);
            let next = refused(&l, &[("Z3_PROJECT_DEPS", "npm")], &flags);
            assert!(
                next.contains(
                    "staged write phase failed: project failed in dependencies phase, receipt key "
                ),
                "{next}"
            );
            assert!(!next.contains("failed checks:"), "{next}");
            assert_eq!(
                json_file(&file)["data"].get("writeFailure"),
                Some(&Value::Null)
            );
            assert_eq!(l.calls().len(), 2);
        },
    );

    scenario("staged plan reports the gateway reason", &[344], || {
        let l = Lab::greeting("valid");
        let reason = "codex: no native client on PATH";
        plan_failure(&l, &failed(reason), "", reason, &[]);
        assert_eq!(l.calls().len(), 1);
    });

    scenario("staged gateway reason is one bounded line", &[345], || {
        let l = Lab::greeting("valid");
        let key = plan_failure(&l, "not json", "first\rlast reason\r\r", "last reason", &[]);
        let next = |out: &str, err: &str, expected: &str| {
            plan_failure(&l, out, err, expected, &["--resume", &key]);
        };
        next(&failed("from stdout"), "from stderr", "from stdout");
        next(&failed("  "), "first\nfallback\n\n", "fallback");
        next(&failed("one\ntwo\u{7}three"), "", "one two three");
        let bounded = format!("{}\u{1F600}", "a".repeat(299));
        next(&failed(&format!("{bounded}tail")), "", &bounded);
        next(
            &json!({"status":"failed","error":7,"answer":"private"}).to_string(),
            "",
            "",
        );
    });
}

use crate::lab::*;
use serde_json::{json, Value};
use std::path::Path;

const PLANNED: [&str; 2] = ["scope", "author"];
const REVIEWED: [&str; 3] = ["scope", "author", "review"];

// Файл вне списка профиля: его содержимое не должно попасть к модели.
fn fixture() -> Lab {
    let lab = Lab::greeting("greeting");
    lab.write("tools/check.mjs", "// TRUSTED_CHECK_MARKER\n");
    lab.commit();
    lab
}

fn snap(lab: &Lab) -> (String, String, String) {
    (
        lab.head(),
        lab.git(&["status", "--porcelain", "--untracked-files=all"]),
        lab.read("app/greet.js"),
    )
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn hex36(text: &str) -> bool {
    text.len() == 36
        && text
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

fn find_uuid(text: &str) -> Option<&str> {
    (0..text.len().saturating_sub(35)).find_map(|i| text.get(i..i + 36).filter(|s| is_uuid(s)))
}

fn mask(text: &str) -> String {
    let mut text = text.to_owned();
    while let Some(key) = find_uuid(&text).map(str::to_owned) {
        text = text.replace(&key, "KEY");
    }
    text
}

fn summary(out: &Out) -> Value {
    let line = out.stdout.trim().lines().next().expect("summary line");
    serde_json::from_str(line).expect("summary JSON")
}

fn work(lab: &Lab, flags: &[&str]) -> Out {
    lab.phase("work", flags)
}

fn ok(lab: &Lab, args: &[&str]) -> String {
    let out = work(lab, &[&["--prove", "greeting"][..], args].concat());
    out.ok();
    let key = summary(&out)["key"].as_str().expect("key").to_owned();
    assert!(is_uuid(&key), "bad key {key}");
    key
}

fn fails(lab: &Lab, flags: &[&str]) -> Out {
    let before = snap(lab);
    let out = work(lab, flags);
    out.fail();
    assert_eq!(snap(lab), before);
    out
}

fn no_paths(lab: &Lab, text: &str) {
    let temp = std::env::temp_dir().to_string_lossy().into_owned();
    assert!(
        !text.contains(temp.trim_end_matches(['/', '\\'])),
        "leaked temp path: {text}"
    );
    assert!(
        !text.contains(lab.dir.to_string_lossy().as_ref()),
        "leaked lab path: {text}"
    );
}

fn no_source(text: &str) {
    for raw in [
        "UNUSED_OTHER_MARKER",
        "TRUSTED_CHECK_MARKER",
        "project-probe",
        "hidden-log-text",
    ] {
        assert!(!text.contains(raw), "communicated: {raw}");
    }
}

fn committed(lab: &Lab, head: &str) {
    assert_eq!(lab.git(&["rev-parse", "HEAD^"]), head);
    assert_eq!(
        lab.git(&["diff", "--name-only", "HEAD^", "HEAD"]),
        "app/greet.js"
    );
    assert_eq!(
        lab.git(&["status", "--porcelain", "--untracked-files=all"]),
        ""
    );
    assert_eq!(lab.read("app/greet.js").replace("\r\n", "\n"), PATCHED);
    assert_eq!(lab.read("app/other.js"), OTHER);
}

fn refusals() -> [(Value, &'static str); 2] {
    let quota = json!({"error":"quota exceeded PRIVATE_MARKER"}).to_string();
    [
        (
            json!({"exit":1,"out":quota,"err":""}),
            "limits, provider rate or usage limit reached",
        ),
        (
            json!({"exit":1,"out":"","err":"HTTP 401 Unauthorized PRIVATE_MARKER"}),
            "auth, check the provider login",
        ),
    ]
}

fn refused(lab: &Lab) -> String {
    let out = fails(lab, &["--prove", "greeting"]);
    let text = format!("{}{}", out.stdout, out.stderr);
    for raw in [
        "PRIVATE_MARKER",
        "quota exceeded",
        "Unauthorized",
        "HTTP 401",
        "monitor key",
    ] {
        assert!(!text.contains(raw), "leaked: {raw}");
    }
    no_paths(lab, &text);
    let trace = text
        .lines()
        .skip(1)
        .any(|l| l.starts_with(char::is_whitespace) && l.trim_start().starts_with("at "));
    assert!(!trace, "stack trace: {text}");
    text
}

fn gateway_key(text: &str, prefix: &str) -> String {
    let rest = text
        .split_once(prefix)
        .unwrap_or_else(|| panic!("missing {prefix}: {text}"))
        .1;
    let (gateway, resume) = rest.split_once("; resume key ").expect("resume key");
    assert!(resume.get(..36).is_some_and(hex36), "{text}");
    gateway.to_owned()
}

pub fn run() {
    scenario(
        "work planner refusal names category and keys only",
        &[264],
        || {
            for (reply, reason) in refusals() {
                let lab = fixture();
                lab.replies("scope", &[reply]);
                let text = refused(&lab);
                assert_eq!(lab.calls(), ["scope"]);
                let prefix = format!(
                    "staged plan phase failed: plan request failed: {reason}; gateway key "
                );
                let key = gateway_key(&text, &prefix);
                assert!(hex36(&key), "{text}");
            }
        },
    );

    scenario(
        "work author refusal names category and failed receipt",
        &[265],
        || {
            for (reply, reason) in refusals() {
                let lab = fixture();
                lab.replies("author", &[reply]);
                let text = refused(&lab);
                assert_eq!(lab.calls(), PLANNED);
                let prefix = format!(
                    "staged write phase failed: author request failed: {reason}; gateway key "
                );
                let key = gateway_key(&text, &prefix);
                assert!(
                    !key.is_empty()
                        && key
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                    "{text}"
                );
                assert!(!text.contains("unknown"), "{text}");
                let git_dir = lab.git(&["rev-parse", "--absolute-git-dir"]);
                let receipt = json_file(
                    Path::new(&git_dir)
                        .join("zodchi-project")
                        .join(format!("{key}.json")),
                );
                assert_eq!(receipt["failure"], "propose");
                assert_eq!(receipt["ok"], false);
                no_source(&lab.prompt("author", 0));
            }
        },
    );

    scenario(
        "work keeps the tree then commits on resume without models",
        &[266],
        || {
            let lab = fixture();
            let before = snap(&lab);
            let key = ok(&lab, &[]);
            assert_eq!(lab.calls(), PLANNED);
            assert_eq!(snap(&lab), before);
            let author = lab.prompt("author", 0);
            assert!(author.contains(GREET.trim()));
            no_source(&author);
            let runs = lab.checks();
            assert!(runs >= 1);
            ok(&lab, &["--resume", &key, "--commit"]);
            assert_eq!(lab.calls(), PLANNED);
            assert!(lab.checks() > runs);
            committed(&lab, &before.0);
        },
    );

    scenario(
        "work requested review follows author without commit",
        &[267],
        || {
            let lab = fixture();
            let before = snap(&lab);
            ok(&lab, &["--review"]);
            assert_eq!(lab.calls(), REVIEWED);
            assert_eq!(snap(&lab), before);
            assert!(!lab.prompt("review", 0).contains("TRUSTED_CHECK_MARKER"));
        },
    );

    scenario(
        "work refuses wrong or missing proof before models",
        &[268],
        || {
            let lab = fixture();
            let flag_sets: [&[&str]; 2] = [&["--prove", "absent"], &[]];
            for flags in flag_sets {
                let out = fails(&lab, flags);
                no_paths(&lab, &format!("{}{}", out.stdout, out.stderr));
            }
            assert!(lab.calls().is_empty());
            assert_eq!(lab.checks(), 0);
        },
    );

    scenario(
        "manual work resume after failed check replans pristine files",
        &[269],
        || {
            let lab = fixture();
            lab.replies(
                "author",
                &[
                    json!({"edits":[{"file":"app/greet.js","old":"'hello'","new":"'hey'"}]}),
                    json!({"edits":[{"file":"app/greet.js","old":"'hello'","new":"'hi'"}]}),
                ],
            );
            let before = snap(&lab);
            let failed = fails(&lab, &["--manual", "--prove", "greeting"]);
            let key = find_uuid(&failed.stderr).expect("resume key").to_owned();
            assert_eq!(lab.calls(), PLANNED);
            assert!(lab.checks() >= 1);

            let resumed = ok(&lab, &["--manual", "--resume", &key]);
            let twice = [PLANNED, PLANNED].concat();
            assert_eq!(lab.calls(), twice);
            let first = mask(&lab.prompt("scope", 0));
            let second = mask(&lab.prompt("scope", 1));
            assert_ne!(second, first);
            assert!(second.contains(
                r#""feedback":{"phase":"checks","checks":[{"name":"greeting","code":1}]"#
            ));
            let author = lab.prompt("author", 1);
            assert!(author.contains(GREET.trim()));
            assert!(!author.contains(&GREET.trim().replace("'hello'", "'hey'")));
            assert_eq!(snap(&lab), before);

            ok(&lab, &["--manual", "--resume", &resumed, "--commit"]);
            assert_eq!(lab.calls(), twice);
            committed(&lab, &before.0);
        },
    );

    scenario(
        "work reviewer veto blocks commit and feeds replanning",
        &[270],
        || {
            let lab = fixture();
            lab.replies(
                "review",
                &[
                    json!({"approved":false,"findings":["VETO_FINDING_MARKER"]}),
                    json!({"approved":true,"findings":[]}),
                ],
            );
            let before = snap(&lab);
            let denied = work(&lab, &["--prove", "greeting", "--review"]);
            denied.ok();
            let report = summary(&denied);
            assert_eq!(report["review"]["approved"], false);
            let key = report["key"].as_str().expect("key").to_owned();
            assert!(is_uuid(&key));
            fails(
                &lab,
                &[
                    "--prove", "greeting", "--review", "--resume", &key, "--commit",
                ],
            );
            assert_eq!(snap(&lab), before);
            assert_eq!(lab.calls(), REVIEWED);

            let resumed = ok(&lab, &["--resume", &key, "--review"]);
            let twice = [REVIEWED, REVIEWED].concat();
            assert_eq!(lab.calls(), twice);
            assert!(!lab.prompt("scope", 0).contains("VETO_FINDING_MARKER"));
            assert!(lab.prompt("scope", 1).contains("VETO_FINDING_MARKER"));
            let author = lab.prompt("author", 1);
            assert!(author.contains(GREET.trim()));
            assert!(!author.contains(PATCHED.trim()));
            assert_eq!(snap(&lab), before);

            fails(
                &lab,
                &["--prove", "greeting", "--resume", &resumed, "--commit"],
            );
            ok(&lab, &["--review", "--resume", &resumed, "--commit"]);
            assert_eq!(lab.calls(), twice);
            committed(&lab, &before.0);
        },
    );
}

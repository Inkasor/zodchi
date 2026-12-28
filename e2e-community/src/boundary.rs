//! Exercise the real provider launch paths against copies of this Rust runner only.
use crate::{host::Folder, Case};
use std::io::{self, Write};
use std::process::{Command, ExitCode};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use zodchi_community::model::{self, Choice};
use zodchi_contract::{Failure, FailureKind, Image, Limits, Request, Spent};

pub const CASES: &[Case] = &[
    ("community-boundary-requests", requests),
    ("community-boundary-records", records),
    ("community-boundary-clients", clients),
    ("community-boundary-turns", turns),
];

fn choice(provider: &'static str) -> Choice {
    Choice {
        provider,
        model: "test-model".into(),
        effort: None,
    }
}

fn requests() {
    for provider in ["claude", "codex"] {
        let client = choice(provider);
        for request in [
            model::request(&client, "edit", 4096),
            model::words_request(&client, "choose", &["src/a.rs"], 4096),
            model::search_request(&client, "choose", "a.rs", 4096),
            model::routines_request(&client, "choose", &[], 4096),
        ] {
            let request = request.unwrap();
            let parts = request.parts();
            assert!(!parts.web && parts.images.is_empty() && !request.generates_image());
            assert!(parts.schema.is_some());
        }
    }
}

/// The general request format can represent more than the edit session accepts.
fn outside(client: &Choice) -> Vec<Request> {
    let base = model::request(client, "edit", 4096).unwrap();
    let limits = Limits {
        text: 4096,
        images: 1,
        image_bytes: 8,
        timeout: base.parts().timeout,
    };
    let mut mismatch = base.parts().clone();
    mismatch.provider = if client.provider == "claude" {
        "codex"
    } else {
        "claude"
    }
    .into();
    let mut web = base.parts().clone();
    web.web = true;
    let mut attachment = base.parts().clone();
    attachment
        .images
        .push(Image::new(b"\xff\xd8\xff".as_slice().into(), 8).unwrap());
    let mut requests = vec![
        Request::new(mismatch, limits).unwrap(),
        Request::new(web, limits).unwrap(),
        Request::new(attachment, limits).unwrap(),
    ];
    if client.provider == "codex" {
        let mut output = base.parts().clone();
        output.schema = None;
        requests.push(
            Request::new(output, limits)
                .unwrap()
                .generate_image()
                .unwrap(),
        );
    }
    requests
        .into_iter()
        .map(|request| {
            Request::decode(&request.encode(), request.parts().images.clone(), limits).unwrap()
        })
        .collect()
}

fn refused(error: Failure) {
    assert_eq!(error.kind, FailureKind::Unsupported, "{error:?}");
    assert_eq!(error.spent, Spent::No);
    assert_eq!(error.usage, None);
}

fn records() {
    let folder = Folder::new();
    let root = zodchi_disk::open_fleeting(&folder.path).unwrap();
    let cancel = AtomicBool::new(false);
    for provider in ["claude", "codex"] {
        for first in outside(&choice(provider)) {
            // Even client discovery (which would return Missing) must not happen.
            refused(model::session(provider, &first, &root, &[], &cancel, |_| ()).unwrap_err());
        }
    }
}

fn turns() {
    for claude in [true, false] {
        let requests = crate::command::boundary_turns(claude);
        let [search, edit, repair] = requests.as_slice() else {
            panic!("expected search, edit and repair")
        };
        for part in requests.iter().flatten() {
            for forbidden in [
                PRIVATE,
                "protected_marker",
                "locked.js",
                "BEGIN PRIVATE KEY",
                "A1b2C3d4E5f6",
                "retry the call",
            ] {
                assert!(!part.contains(forbidden), "unexpected data in a Do request");
            }
        }
        assert!(search[2].contains("=== a.js (") && !search[2].contains("retry a"));
        assert!(edit[2].contains("retry a") && edit[2].contains("const kept"));
        assert!(repair[2].contains("It failed at") && !repair[2].contains("=== "));
        assert!(!repair[2].contains("retry a") && !repair[2].contains("const kept"));
    }
}

fn clients() {
    // Do not pass the caller's environment on to any stand-in.
    let folder = Folder::new();
    let result = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .current_dir(&folder.path)
        .env("TMPDIR", &folder.path)
        .env("TEMP", &folder.path)
        .env("TMP", &folder.path)
        .args(["--child", "check-clients"])
        .status()
        .unwrap();
    assert!(result.success());
}

const ALLOWED: &str = "boundary_allowed_731";
const PRIVATE: &str = "boundary_private_928";

pub(crate) fn check_clients() -> io::Result<ExitCode> {
    // Stage only our own executable, in a fresh folder in this single-threaded child.
    let folder = Folder::new();
    let root = zodchi_disk::open_fleeting(&folder.path).unwrap();
    let path = [root.path().to_owned()];
    let program = std::fs::read(std::env::current_exe()?)?;
    let allowed = format!("fn {ALLOWED}() {{}}\n");
    let private = format!("fn {PRIVATE}() {{}}\n");
    let prepared = zodchi_community::ask::prepare(
        "Update the function",
        &["src/a.rs"],
        &[("src/a.rs", &allowed), ("private.rs", &private)],
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    for provider in ["claude", "codex"] {
        let name = format!("{provider}{}", std::env::consts::EXE_SUFFIX);
        let name = std::path::Path::new(&name);
        drop(root.stage(name, &program, 0o755).unwrap());
        let client = choice(provider);
        let mut parts = model::request(&client, "edit", 4096)
            .unwrap()
            .parts()
            .clone();
        parts.timeout = Duration::from_secs(10);
        let limits = Limits {
            text: 4096,
            images: 0,
            image_bytes: 0,
            timeout: Duration::from_secs(10),
        };
        let first = Request::new(parts, limits).unwrap();
        let mut parts = model::request(&client, &prepared.text, 4096)
            .unwrap()
            .parts()
            .clone();
        parts.timeout = limits.timeout;
        let edit = Request::new(parts, limits).unwrap();
        model::session(provider, &first, &root, &path, &cancel, |session| {
            // The caller may submit a different first turn, or change a later one.
            for _ in 0..2 {
                for other in outside(&client) {
                    refused(
                        session
                            .ask(&other, &cancel, &mut |_| panic!("unexpected event"))
                            .unwrap_err(),
                    );
                }
                let answer = session.ask(&first, &cancel, &mut |_| {}).unwrap();
                assert_eq!(answer.text, r#"{"edits":[],"files":[]}"#);
                assert_eq!(answer.artifact, None);
            }
            let answer = session.ask(&edit, &cancel, &mut |_| {}).unwrap();
            assert_eq!(answer.text, r#"{"edits":[],"files":[]}"#);
            assert_eq!(answer.artifact, None);
        })
        .unwrap();
        root.remove(root.pin(name).unwrap()).unwrap();
    }
    Ok(ExitCode::SUCCESS)
}

fn send(line: &str) -> io::Result<()> {
    writeln!(io::stdout(), "{line}")
}

fn receive(expected: &str) -> io::Result<String> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    assert!(line.contains(expected), "{line}");
    Ok(line)
}

fn check_edit(line: &str, prefix: &str) {
    let (_, input) = line.split_once(prefix).unwrap();
    let (text, _) = input.split_once(r#""}]"#).unwrap();
    assert!(text.contains(ALLOWED), "{line}");
    assert!(!line.contains(PRIVATE), "{line}");
}

pub(crate) fn claude(args: &[&str]) -> io::Result<ExitCode> {
    if args == ["auth", "status", "--json"] {
        send(r#"{"loggedIn":true,"authMethod":"claude.ai"}"#)?;
    } else {
        let tools: Vec<_> = args
            .windows(2)
            .filter(|p| p[0] == "--tools")
            .map(|p| p[1])
            .collect();
        assert_eq!(tools, [""]);
        assert!(args.contains(&"--strict-mcp-config"));
        assert!(!args.contains(&"--allowedTools"));
        let content = r#""content":[{"type":"text","text":""#;
        for turn in 0..3 {
            let message = receive(content)?;
            if turn < 2 {
                assert!(message.trim_end().ends_with(r#"edit"}]}}"#));
            } else {
                check_edit(&message, content);
            }
            send(r#"{"type":"result","structured_output":{"edits":[],"files":[]}}"#)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn codex(args: &[&str]) -> io::Result<ExitCode> {
    for setting in [
        r#"web_search="disabled""#,
        "features.image_generation=false",
        "features.browser_use=false",
    ] {
        let key = setting.split_once('=').unwrap().0;
        let values: Vec<_> = args
            .windows(2)
            .filter(|p| p[0] == "-c" && p[1].split_once('=').is_some_and(|(k, _)| k == key))
            .map(|p| p[1])
            .collect();
        assert_eq!(values, [setting]);
    }
    receive(r#""method":"initialize""#)?;
    send(r#"{"id":1,"result":{}}"#)?;
    receive(r#""method":"initialized""#)?;
    receive(r#""method":"config/read""#)?;
    send(r#"{"id":2,"result":{"config":{}}}"#)?;
    receive(r#""method":"thread/start""#)?;
    send(
        r#"{"id":3,"result":{"thread":{"id":"t"},"model":"test-model","approvalPolicy":"never","sandbox":{"type":"readOnly"}}}"#,
    )?;
    for id in [4, 5, 6] {
        let turn = receive(r#""method":"turn/start""#)?;
        if id == 6 {
            check_edit(&turn, r#""input":[{"type":"text","text":""#);
        } else {
            assert!(turn.contains(r#""input":[{"type":"text","text":"edit"}]"#));
        }
        writeln!(
            io::stdout(),
            r#"{{"id":{id},"result":{{"turn":{{"id":"a"}}}}}}"#
        )?;
        send(
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","text":"{\"edits\":[],\"files\":[]}"}}}"#,
        )?;
        send(r#"{"method":"turn/completed","params":{"turn":{"id":"a","status":"completed"}}}"#)?;
    }
    Ok(ExitCode::SUCCESS)
}

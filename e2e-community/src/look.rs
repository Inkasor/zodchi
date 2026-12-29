use crate::command::Site;
use crate::lint::{Analyzer, EXPECTED};
use crate::Case;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use zodchi_community::ask::Refusal;
use zodchi_community::command::{parse, Command, Mode};
use zodchi_community::edits::Changed;
use zodchi_community::host::{self, Dirs, Isolation};
use zodchi_community::look::TrialWorld;
use zodchi_community::look::{attempt, init, Action, Place, Trial, Wish};
use zodchi_community::run::Outcome;
use zodchi_profile::Profile;

pub const CASES: &[Case] = &[
    ("community-look-reads", reads),
    ("community-look-tries", tries),
    ("community-look-writes", writes),
    ("community-look-refuses", refuses),
    ("community-look-leads", leads),
    ("community-look-shut", shut),
    ("community-look-offers", offers),
    ("community-look-bsl", bsl),
    ("community-look-grammar", grammar),
    ("community-look-drift", drift),
    ("community-look-runner-drift", runner_drift),
    ("community-look-generated-report", generated_report),
    ("community-look-isolation", isolation),
    ("community-look-hook", hook),
    ("community-look-quoted-browser", quoted_browser),
    ("community-look-settings", settings),
    ("community-look-bins", bins),
];

const PROFILE: &str = ".zodchi/profiles/project.json";

/// A project without a profile: a page, a script that opens it and two folders to skip.
fn page() -> (Site, PathBuf) {
    let site = Site::new("eof");
    site.drop("project/.zodchi/profiles/site.json");
    let manifest = r#"{"scripts":{"build":"node build.mjs","test":"node t.mjs"}}"#;
    site.put("project/package.json", manifest);
    site.put("project/build.mjs", "");
    site.put("project/index.html", "");
    site.put("project/see.mjs", "import { chromium } from 'playwright'");
    site.put("project/again.mjs", "import { chromium } from 'playwright'");
    site.put("project/.env.js", "SECRET");
    for folder in ["node_modules", ".git", "web"] {
        site.folder(&format!("project/{folder}"));
    }
    site.put("project/node_modules/x.js", "");
    site.put("project/.git/y.js", "");
    site.put("project/web/Cargo.toml", "[package]\n");
    site.put("project/web/a.rs", "");
    let project = site.task(Mode::Do).project;
    (site, project)
}

#[derive(Clone, Copy, Default)]
struct Steps {
    browser: Option<bool>,
    write: bool,
}

/// Explicitly approve each step, and fail if preview or writing calls a trial.
macro_rules! steps {
    ($project:expr, $steps:expr, $trial:expr, $installed:expr,) => {{
        let browser = $steps.browser;
        let request = |action| Wish { browser, action };
        let quiet = |action| {
            init(
                $project,
                request(action),
                &Isolation::Host,
                &mut |_| panic!("unexpected trial"),
                $installed,
            )
        };
        quiet(Action::Preview).and_then(|preview| {
            if $steps.write
                && (preview["editable_files"] == 0
                    || !preview["profiles"].as_array().unwrap().is_empty())
            {
                return quiet(Action::Write("stale".into()));
            }
            let Some(plan) = preview["plan"].as_str() else {
                return Ok(preview);
            };
            let answer = init(
                $project,
                request(Action::Try(plan.into())),
                &Isolation::Host,
                $trial,
                $installed,
            )?;
            if $steps.write {
                if let Some(id) = answer["receipt"].as_str() {
                    return quiet(Action::Write(id.into()));
                }
                assert!(quiet(Action::Write(plan.into())).is_err());
            }
            Ok(answer)
        })
    }};
}

/// Runs init: the answer as text, the commands that were tried, and how each ended.
fn ran(
    project: &std::path::Path,
    wish: Steps,
    failing: &str,
) -> (Result<String, Refusal>, Vec<String>) {
    let mut asked = Vec::new();
    let answer = steps!(
        project,
        wish,
        &mut |check| {
            let argv: Vec<&str> = check["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            let command = argv.join(" ");
            asked.push(command.clone());
            if !failing.is_empty() && command.contains(failing) {
                return Trial::Failed(format!("{}the end", "x".repeat(2_000)));
            }
            Trial::Passed
        },
        &|name| name == "eslint",
    );
    (answer.map(|answer| answer.to_string()), asked)
}

// Compile a local, argument-free server. Its marker records every process start.
const SERVER: &str = r##"
use std::io::{self, BufRead, Read, Write};
fn receive(input: &mut impl BufRead) -> String {
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let size = line.strip_prefix("Content-Length: ").unwrap().trim().parse().unwrap();
    line.clear();
    input.read_line(&mut line).unwrap();
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}
fn send(id: u8, result: &str) {
    let body = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
    print!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    io::stdout().flush().unwrap();
}
fn main() {
    std::fs::write("started", "yes").unwrap();
    assert_eq!(std::env::args().count(), 1);
    let mut input = io::stdin().lock();
    assert!(receive(&mut input).contains("initialize"));
    if std::path::Path::new("unsupported").exists() { send(1, "{}"); return; }
    send(1, r#"{"capabilities":{"diagnosticProvider":true}}"#);
    receive(&mut input);
    let open = receive(&mut input);
    assert!(open.contains("main.rs") && open.contains("fn main"));
    assert!(receive(&mut input).contains("textDocument/diagnostic"));
    if open.contains("invalid") { send(2, "{}"); return; }
    let items = if open.contains("broken") {
        r#"[{"severity":1,"message":"bad name","range":{"start":{"line":1,"character":0},"end":{"line":1,"character":1}}}]"#
    } else { "[]" };
    send(2, &format!(r#"{{"kind":"full","items":{items}}}"#));
    assert!(receive(&mut input).contains("shutdown"));
    send(3, "null");
    assert!(receive(&mut input).contains("exit"));
}
"##;

fn rust_setup(stage: &str) {
    let site = Site::new("eof");
    site.drop("project/.zodchi/profiles/site.json");
    site.put("project/main.rs", "fn main() {}\n");
    let project = site.task(Mode::Do).project;
    let quiet = |action, isolation: &Isolation, available| {
        init(
            &project,
            Wish {
                browser: None,
                action,
            },
            isolation,
            &mut |_| panic!("unapproved launch"),
            &|name| available && name == "rust-analyzer",
        )
    };
    let host = &Isolation::Host;
    let preview = quiet(Action::Preview, host, true).unwrap();
    let entry = &preview["found"][0];
    let check = &entry["check"];
    assert_eq!(entry["trial"], "not tried");
    assert_eq!(entry["folder"], "");
    assert_eq!(entry["try_argv"], check["argv"]);
    assert_eq!(check["argv"].to_string(), r#"["rust-analyzer"]"#);
    assert_eq!(check.as_object().unwrap().len(), 3);
    assert!(preview.get("receipt").is_none() && preview.get("authorized").is_none());
    assert!(!site.has(PROFILE) && !site.has("started"));
    let plan = preview["plan"].as_str().unwrap();
    let action = Action::Try(plan.into());
    if stage == "reads" {
        assert!(!quiet(Action::Preview, host, false)
            .unwrap()
            .to_string()
            .contains("rust-analyzer"));
        return;
    }
    if stage == "refuses" {
        for bad in [
            Action::Try(String::new()),
            Action::Write(String::new()),
            Action::Write(plan.into()),
        ] {
            assert!(quiet(bad, host, true).is_err());
        }
        site.drop("project/main.rs");
        assert!(quiet(action, host, true).is_err());
        assert!(!site.has(PROFILE) && !site.has("started"));
        return;
    }
    if stage == "isolation" {
        let answer = init(
            &project,
            Wish {
                browser: None,
                action: action.clone(),
            },
            host,
            &mut |_| Trial::Passed,
            &|_| true,
        )
        .unwrap();
        let save = Action::Write(answer["receipt"].as_str().unwrap().into());
        for request in [action, save] {
            assert!(quiet(request.clone(), &Isolation::None, true).is_err());
            assert!(quiet(request, host, false).is_err());
        }
        assert!(!site.has(PROFILE) && !site.has("started"));
        return;
    }
    let tools = Analyzer::new();
    let folders = [tools.folder()];
    let place = Place {
        isolation: host,
        dirs: Dirs {
            locks: tools.locks(),
            programs: &folders,
        },
        witness: (Path::new("unused"), &[]),
        cancel: &AtomicBool::new(false),
    };
    let server = folders[0].join(format!("rust-analyzer{}", std::env::consts::EXE_SUFFIX));
    let source = folders[0].join("server.rs");
    std::fs::write(&source, SERVER).unwrap();
    assert!(std::process::Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(&server)
        .status()
        .unwrap()
        .success());
    std::fs::remove_file(source).unwrap();
    let try_it = || {
        init(
            &project,
            Wish {
                browser: None,
                action: action.clone(),
            },
            host,
            &mut |actual| {
                assert_eq!(actual, check);
                attempt(&project, &place, actual)
            },
            &|_| true,
        )
        .unwrap()
    };
    if stage == "tries" {
        site.put("project/unsupported", "");
        assert!(try_it().get("receipt").is_none());
        assert!(site.has("started"));
        site.drop("project/unsupported");
        site.put("project/main.rs", "fn main() {} // invalid");
        assert!(try_it().get("receipt").is_none());
        site.drop("project/main.rs");
        assert_ne!(attempt(&project, &place, check), Trial::Passed);
        assert!(!site.has(PROFILE));
    } else {
        let tried = try_it();
        assert_eq!(tried["found"][0]["trial"], "passed");
        site.drop("project/started");
        let save = Action::Write(tried["receipt"].as_str().unwrap().into());
        let written = quiet(save, host, true).unwrap();
        assert_eq!(&written["found"][0]["check"], check);
        assert!(!site.has("started"));
        let opened = zodchi_community::project::open(&project).unwrap();
        let (profile, _) = opened.prepare("edit", &["main.rs"]).unwrap();
        let saved = &profile.checks()[0];
        assert_eq!(saved.name, check["name"].as_str().unwrap());
        assert_eq!(saved.command.argv, ["rust-analyzer"]);
        assert_eq!(
            saved.command.timeout_ms,
            check["timeoutMs"].as_u64().unwrap()
        );
        assert!(!saved.compare_defaults);
        let run = |path: &str, text: &str| {
            site.put(&format!("project/{path}"), text);
            let files = [Changed {
                path: path.into(),
                old: String::new(),
                new: text.into(),
                changes: vec![],
            }];
            let mut ran = vec![];
            let edit = host::Edit {
                files: &files,
                world: &mut TrialWorld,
            };
            let outcome = host::edited(
                profile,
                &project,
                host,
                place.dirs,
                place.cancel,
                &mut ran,
                Some(edit),
            );
            (outcome, ran)
        };
        let (outcome, ran) = run("a.txt", "changed");
        assert!(matches!(outcome, Outcome::Passed) && ran.is_empty() && !site.has("started"));
        let (outcome, ran) = run("main.rs", "fn main() { }\n");
        assert!(matches!(outcome, Outcome::Passed));
        assert_eq!(ran, [saved.name.as_str()]);
        let (outcome, _) = run("main.rs", "fn main() {\nbroken\n}");
        assert!(
            matches!(outcome, Outcome::Failed { output, .. } if output.contains("main.rs:2 bad name"))
        );
    }
    std::fs::remove_file(server).unwrap();
}

/// Only visible files count, the browser waits for a consent and nothing is written.
fn reads() {
    rust_setup("reads");
    let (site, project) = page();
    site.folder("project/python app");
    site.put("project/python app/requirements.txt", "pyright\npylint\n");
    site.put("project/python app/main.py", "");
    let (answer, asked) = ran(&project, Steps::default(), "");
    let answer = answer.unwrap();
    let web = "--manifest-path web/Cargo.toml";
    let expected = [
        "npm run build".to_owned(),
        "npm run test".to_owned(),
        "pyright python app".to_owned(),
        "pylint python app".to_owned(),
        format!("cargo build {web}"),
        format!("cargo clippy {web}"),
        format!("cargo fmt --check {web}"),
        format!("cargo test {web}"),
    ];
    assert_eq!(asked, expected);
    assert!(
        answer.contains(r#"{"files":3,"name":"JavaScript"}"#)
            || answer.contains(r#"{"name":"JavaScript","files":3}"#),
        "{answer}"
    );
    let preview = init(
        &project,
        Wish::default(),
        &Isolation::Host,
        &mut |_| panic!("preview"),
        &|_| false,
    )
    .unwrap();
    assert!(preview["next"]
        .as_str()
        .unwrap()
        .contains("Ask whether edits should also be checked in a browser"));
    assert!(preview["found"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["trial"] == "not tried"));
    for tool in ["pyright", "pylint"] {
        let entry = preview["found"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["command"] == format!("{tool} ."))
            .unwrap();
        let argv = &entry["try_argv"];
        assert_eq!(argv.as_array().unwrap().len(), 2);
        assert_eq!(argv[0], tool);
        assert_eq!(argv[1], "python app");
        assert_eq!(argv, &entry["check"]["argv"]);
    }
    assert!(answer.contains(r#""state":"unchanged""#), "{answer}");
    assert!(!answer.contains("SECRET") && !answer.contains(".env"));
    assert!(!site.has(PROFILE));
}

/// One page that opens is enough; a failure is told with the end of its output.
fn tries() {
    rust_setup("tries");
    let (_site, project) = page();
    let yes = Steps {
        browser: Some(true),
        write: false,
    };
    let (_, asked) = ran(&project, yes, "");
    let pages = asked.iter().filter(|command| command.starts_with("node "));
    assert_eq!(pages.collect::<Vec<_>>(), ["node again.mjs"]);
    let (answer, asked) = ran(&project, yes, "again.mjs");
    assert!(asked.contains(&"node see.mjs".to_owned()));
    let answer = answer.unwrap();
    assert!(answer.contains(r#""trial":"failed""#) && answer.contains("the end"));
    assert!(!answer.contains(&"x".repeat(601)), "the output is cut");
}

/// Only what passed is written, with the refusal of a browser kept in words.
fn writes() {
    rust_setup("writes");
    let (site, project) = page();
    let no = Steps {
        browser: Some(false),
        write: true,
    };
    let (answer, _) = ran(&project, no, "clippy");
    assert!(answer.unwrap().contains(r#""state":"written""#));
    let text = site.read(PROFILE);
    // The project is named as a folder, so that no size of it is too large.
    let folders = "\"folders\": [\n    \".\"\n  ]";
    assert!(
        text.contains(folders) && !text.contains("\"files\""),
        "{text}"
    );
    let listed = text.replace(folders, "\"files\": [\"x\"]");
    let profile = Profile::parse(&listed).unwrap();
    assert_eq!(profile.name(), "project");
    assert_eq!(profile.checks().len(), 5);
    let kept = "The user does not want the page to be checked in a browser.";
    assert_eq!(profile.purpose(), Some(kept));
    // Community itself opens it and gives the files of the folders, never the skipped ones.
    let opened = zodchi_community::project::open(&project).unwrap();
    let (_, prepared) = opened.prepare("x", &[]).unwrap();
    let files: Vec<&str> = prepared.files.iter().map(|file| &*file.path).collect();
    assert_eq!(files, ["again.mjs", "index.html", "see.mjs", "web/a.rs"]);
    // build.mjs is the implementation of the saved npm build. It can still
    // supply context but cannot be promoted into the editable set.
    let (_, mixed) = opened.prepare("x", &["build.mjs", "index.html"]).unwrap();
    assert_eq!(mixed.files.len(), 2);
    assert_eq!(mixed.files[0].path, "build.mjs");
    assert!(mixed.files[0].read_only);
    assert_eq!(mixed.files[1].path, "index.html");
    assert!(!mixed.files[1].read_only);
    assert!(opened.editable(&["build.mjs"]).is_err());
    assert!(!text.contains("clippy"));

    // A second init reads the project, but never replaces a profile.
    let (answer, asked) = ran(&project, no, "");
    assert_eq!(
        answer.unwrap_err().reason,
        "the project has a profile already"
    );
    assert!(asked.is_empty());
    assert_eq!(site.read(PROFILE), text);
}

/// `src/bin` of a Cargo package holds sources: init counts them and names the folder in the
/// profile. The same name anywhere else stays skipped.
fn bins() {
    let site = Site::new("eof");
    site.drop("project/.zodchi/profiles/site.json");
    for folder in ["src", "src/bin", "bin", "web", "web/src", "web/src/bin"] {
        site.folder(&format!("project/{folder}"));
    }
    let manifest = "[package]\nname = \"tool\"\nversion = \"1.0.0\"\n";
    site.put("project/Cargo.toml", manifest);
    site.put("project/src/bin/tool.rs", "fn main() {}\n");
    site.put("project/bin/made.rs", "");
    site.put("project/web/src/bin/made.rs", "");
    let project = site.task(Mode::Do).project;
    let steps = Steps {
        browser: None,
        write: true,
    };
    let (answer, _) = ran(&project, steps, "");
    let answer = answer.unwrap();
    assert!(answer.contains(r#""editable_files":1"#), "{answer}");
    assert!(answer.contains(r#""folders":[".","src/bin"]"#), "{answer}");
    let skipped = r#""skipped_folders":["bin","web/src/bin"]"#;
    assert!(answer.contains(skipped), "{answer}");
    let opened = zodchi_community::project::open(&project).unwrap();
    assert!(opened.editable(&["src/bin/tool.rs"]).is_ok());
    assert!(opened.editable(&["bin/made.rs"]).is_err());
    assert!(opened.editable(&["web/src/bin/made.rs"]).is_err());
    for file in [
        PROFILE,
        "src/bin/tool.rs",
        "bin/made.rs",
        "web/src/bin/made.rs",
    ] {
        site.drop(&format!("project/{file}"));
    }
}

/// A linter is offered in simple words only where nothing finds slips, and never installed.
fn offers() {
    let (site, project) = page();
    let (answer, _) = ran(&project, Steps::default(), "");
    let answer = answer.unwrap();
    assert!(answer.contains(r#""tool":"eslint""#) && !answer.contains(r#""tool":"ruff""#));
    assert!(answer.contains(r#""on_this_computer":true"#), "{answer}");
    let preview = init(
        &project,
        Wish::default(),
        &Isolation::Host,
        &mut |_| panic!("preview"),
        &|_| false,
    )
    .unwrap();
    assert!(preview["next"]
        .as_str()
        .unwrap()
        .contains("First offer each tool of offer apart"));
    site.put("project/b.py", "");
    let (answer, _) = ran(&project, Steps::default(), "");
    let answer = answer.unwrap();
    assert!(answer.contains(r#""tool":"ruff""#) && answer.contains(r#""on_this_computer":false"#));

    // Once a linter is set up, it is a check and no longer an offer.
    site.put("project/pyproject.toml", "[tool.ruff]\n");
    let manifest = r#"{"devDependencies":{"eslint":"9"}}"#;
    site.put("project/package.json", manifest);
    site.put("project/eslint.config.js", "");
    let (answer, asked) = ran(&project, Steps::default(), "");
    let answer = answer.unwrap();
    assert!(
        answer.contains(r#""offer":[]"#) && !answer.contains("First offer"),
        "{answer}"
    );
    assert!(
        asked.contains(&"npx --no-install eslint .".to_owned()),
        "{asked:?}"
    );
}

/// A page that nothing opens: the question first, and the way to a check only after a yes.
fn shut() {
    let (site, project) = page();
    let wish = |browser, write| Steps { browser, write };
    let yes = wish(Some(true), false);
    let failed = |answer: &str| {
        assert!(answer.contains("Nothing opens the page yet"), "{answer}");
        assert!(answer.contains(r#""page":"Chrome and Edge"#), "{answer}");
        assert!(answer.contains("--single-process"), "{answer}");
    };
    let plain = |answer: &str| {
        assert!(!answer.contains("Nothing opens the page yet"), "{answer}");
        assert!(!answer.contains(r#""page":"#), "{answer}");
    };
    failed(&ran(&project, yes, ".mjs").0.unwrap());
    plain(&ran(&project, yes, "again.mjs").0.unwrap());
    site.drop("project/see.mjs");
    site.drop("project/again.mjs");
    let answer = init(
        &project,
        Wish::default(),
        &Isolation::Host,
        &mut |_| panic!("preview"),
        &|_| false,
    )
    .unwrap()
    .to_string();
    assert!(answer.contains("Ask whether edits should also be checked in a browser"));
    plain(&answer);
    failed(&ran(&project, yes, "").0.unwrap());
    plain(&ran(&project, wish(Some(false), false), "").0.unwrap());
    plain(&ran(&project, wish(Some(true), true), "").0.unwrap());
    site.drop("project/.zodchi/profiles/project.json");
    site.drop("project/index.html");
    let answer = ran(&project, Steps::default(), "").0.unwrap();
    assert!(!answer.contains("in a browser. On yes"), "{answer}");
    plain(&ran(&project, yes, "").0.unwrap());
}

/// The saved profile comes with the line for the instructions that do not have it yet.
fn leads() {
    let no = Steps {
        browser: Some(false),
        write: true,
    };
    let own = "use the skill `zodchi-community`\n";
    for (agents, claude, files) in [
        (None, None, r#"["AGENTS.md","CLAUDE.md"]"#),
        (Some("rules\n"), Some("@AGENTS.md\n"), r#"["AGENTS.md"]"#),
        (Some(own), None, r#"["CLAUDE.md"]"#),
        (Some(own), Some("@AGENTS.md\n"), ""),
        (Some(own), Some(own), ""),
    ] {
        let (site, project) = page();
        for (name, text) in [("AGENTS.md", agents), ("CLAUDE.md", claude)] {
            if let Some(text) = text {
                site.put(&format!("project/{name}"), text);
            }
        }
        let look = Steps { write: false, ..no };
        let answer = ran(&project, look, "").0.unwrap();
        assert!(!answer.contains("instruction"), "{answer}");
        let answer = ran(&project, no, "").0.unwrap();
        let told = format!(r#""instruction":{{"files":{files},"text":"For every change"#);
        let missing = !files.is_empty();
        assert_eq!(answer.contains(&told), missing, "{answer}");
        assert_eq!(answer.contains("Add it only on a yes."), missing);
        for (name, text) in [("AGENTS.md", agents), ("CLAUDE.md", claude)] {
            assert_eq!(site.has(name).then(|| site.read(name)).as_deref(), text);
        }
    }
}

fn refuses() {
    rust_setup("refuses");
    let write = Steps {
        browser: None,
        write: true,
    };
    let (site, project) = page();
    let (answer, _) = ran(&project, write, " ");
    let failed = answer.unwrap();
    assert!(
        failed.contains(r#""trial":"failed""#) && !failed.contains("receipt"),
        "{failed}"
    );
    assert!(!site.has(PROFILE));
    let site = Site::new("eof");
    site.drop("project/.zodchi/profiles/site.json");
    let (answer, asked) = ran(&site.task(Mode::Do).project, write, "");
    assert_eq!(answer.unwrap_err().reason, "no file could be edited");
    assert!(asked.is_empty());
}

/// 1C modules are tried by bsl-analyzer on the smallest of them where it is found, and it is
/// offered where it is not.
fn bsl() {
    let site = Site::new("eof");
    site.drop("project/.zodchi/profiles/site.json");
    let clean = "A = 1;\n";
    site.put("project/big.bsl", &"B = 2;\n".repeat(50));
    site.put("project/small.os", clean);
    site.put("project/a,b.bsl", "");
    let project = site.task(Mode::Do).project;
    let analyzer = Analyzer::new();
    let folders = [analyzer.folder()];
    let (cancel, isolation) = (AtomicBool::new(false), Isolation::Host);
    let none: [String; 0] = [];
    let place = Place {
        isolation: &isolation,
        dirs: Dirs {
            locks: analyzer.locks(),
            programs: &folders,
        },
        witness: (Path::new("unused"), &none),
        cancel: &cancel,
    };
    let looked = |wish: Steps, found: bool| {
        let mut tried = Vec::new();
        let answer = steps!(
            &project,
            wish,
            &mut |check| {
                tried.push(check["argv"].to_string());
                attempt(&project, &place, check)
            },
            &|name| found && name == "bsl-analyzer",
        );
        (answer.map(|answer| answer.to_string()), tried)
    };

    let (answer, tried) = looked(Steps::default(), false);
    let answer = answer.unwrap();
    assert!(tried.is_empty(), "{tried:?}");
    assert!(answer.contains(r#""tool":"bsl-analyzer""#), "{answer}");
    assert!(answer.contains(r#""on_this_computer":false"#), "{answer}");
    assert!(answer.contains("https://github.com/itrous/bsl-analyzer"));
    assert!(answer.contains("Windows, Mac and Linux"));
    assert!(answer.contains(r#""found":[]"#), "{answer}");

    // The fake refuses any other arguments, so a pass proves the module of the trial.
    let expected = "--incremental\n--changed-files\nsmall.os";
    site.put(&format!("project/{EXPECTED}"), expected);
    let (answer, tried) = looked(Steps::default(), true);
    let answer = answer.unwrap();
    assert_eq!(tried.len(), 1, "{tried:?}");
    assert!(
        tried[0].contains(r#""--changed-files","small.os""#),
        "{tried:?}"
    );
    assert!(answer.contains(r#""trial":"passed""#), "{answer}");
    assert!(answer.contains("The code has no obvious faults"));
    assert!(answer.contains(r#""offer":[]"#), "{answer}");
    // The configuration that the trial got is neither shown nor saved.
    let hidden = analyzer.folder();
    let hidden = hidden.file_name().unwrap().to_str().unwrap();
    assert!(
        !answer.contains(hidden) && !answer.contains(" -c "),
        "{answer}"
    );
    assert!(!site.has(PROFILE));

    let write = Steps {
        browser: None,
        write: true,
    };
    site.put("project/small.os", "!parse\n");
    let (answer, _) = looked(write, true);
    let failed = answer.unwrap();
    assert!(
        failed.contains(r#""trial":"failed""#) && !failed.contains("receipt"),
        "{failed}"
    );
    assert!(!site.has(PROFILE));

    site.put("project/small.os", clean);
    let (answer, _) = looked(write, true);
    assert!(answer.unwrap().contains(r#""state":"written""#));
    let text = site.read(PROFILE);
    assert!(
        text.contains("\"bsl-analyzer\"") && text.contains("\"jsonl\""),
        "{text}"
    );
    assert!(
        !text.contains("--incremental") && !text.contains("--changed-files"),
        "{text}"
    );
    assert!(
        !text.contains(hidden) && !text.contains(r#""-c""#),
        "{text}"
    );
}

fn grammar() {
    let parsed = |words: &[&str]| parse(&words.iter().map(Into::into).collect::<Vec<_>>());
    let words = [
        "init",
        "--no-browser",
        "--write",
        "receipt",
        "--project",
        "a b",
    ];
    let Ok(Command::Init(wish, project)) = parsed(&words) else {
        panic!("init is a command");
    };
    assert_eq!(
        (wish.browser, wish.action),
        (Some(false), Action::Write("receipt".into()))
    );
    assert_eq!(project, PathBuf::from("a b"));
    assert!(matches!(parsed(&["init"]), Ok(Command::Init(_, _))));
    for words in [
        &["init", "--browser", "--no-browser"][..],
        &["init", "--write"],
        &["init", "--try"],
        &["init", "--trust", "id", "--browser"],
        &["init", "--try", "id", "--write", "id"],
        &["init", "--try", "id", "--try", "id"],
        &["init", "--trust", "id", "--write", "id"],
        &["init", "--project", "first", "--project", "second"],
        &["init", "x"],
        &["init", "--files", "a"],
        &["init", "--project"],
    ] {
        assert!(parsed(words).is_err(), "{words:?}");
    }
}

/// The first approved trial changes the definition of the second one.
fn drift() {
    let (site, project) = page();
    let host = Isolation::Host;
    let preview = init(
        &project,
        Wish::default(),
        &host,
        &mut |_| panic!("preview"),
        &|_| false,
    )
    .unwrap();
    let action = Action::Try(preview["plan"].as_str().unwrap().into());
    let mut count = 0;
    let result = init(
        &project,
        Wish {
            browser: None,
            action,
        },
        &host,
        &mut |_| {
            count += 1;
            site.put(
                "project/package.json",
                r#"{"scripts":{"build":"node build.mjs","test":"node changed.mjs"}}"#,
            );
            Trial::Passed
        },
        &|_| false,
    );
    assert_eq!(count, 1);
    assert_eq!(result.unwrap_err().place, "consent");
    assert!(!site.has(PROFILE));
}

/// A plan cannot migrate between identical projects or lose its sandbox.
fn isolation() {
    rust_setup("isolation");
    let (site, project) = page();
    let (_other, elsewhere) = page();
    let host = Isolation::Host;
    let quiet = |path: &Path, isolation: &Isolation, action| {
        init(
            path,
            Wish {
                browser: Some(false),
                action,
            },
            isolation,
            &mut |_| panic!("unexpected trial"),
            &|_| false,
        )
    };
    let preview = quiet(&project, &host, Action::Preview).unwrap();
    let action = Action::Try(preview["plan"].as_str().unwrap().into());
    for (path, mode) in [(&project, &Isolation::None), (&elsewhere, &host)] {
        assert_eq!(
            quiet(path, mode, action.clone()).unwrap_err().place,
            "consent"
        );
    }
    let answer = init(
        &project,
        Wish {
            browser: Some(false),
            action,
        },
        &host,
        &mut |_| Trial::Passed,
        &|_| false,
    )
    .unwrap();
    let save = Action::Write(answer["receipt"].as_str().unwrap().into());
    assert_eq!(
        quiet(&project, &Isolation::None, save.clone())
            .unwrap_err()
            .place,
        "consent"
    );
    assert_eq!(quiet(&elsewhere, &host, save).unwrap_err().place, "consent");
    assert!(!site.has(PROFILE));
}

fn hook() {
    let (site, project) = page();
    for scripts in [
        r#""pretest":"node see.mjs","test":"node run.js""#,
        r#""test":"npm run unit","unit":"node run.js","postunit":"node see.mjs""#,
    ] {
        site.put(
            "project/package.json",
            &format!(r#"{{"scripts":{{{scripts}}}}}"#),
        );
        let denied = Steps {
            browser: Some(false),
            write: false,
        };
        let (answer, commands) = ran(&project, denied, "");
        assert!(answer.is_ok());
        assert!(
            !commands.iter().any(|cmd| cmd.starts_with("npm ")),
            "{commands:?}"
        );
        assert!(!commands.iter().any(|cmd| cmd.starts_with("node ")));
    }
}

fn settings() {
    let (site, project) = page();
    let quiet = |action| {
        init(
            &project,
            Wish {
                browser: None,
                action,
            },
            &Isolation::Host,
            &mut |_| panic!("unexpected trial"),
            &|_| false,
        )
    };
    let preview = quiet(Action::Preview).unwrap();
    let attempt = Action::Try(preview["plan"].as_str().unwrap().into());
    let tried = init(
        &project,
        Wish {
            browser: None,
            action: attempt,
        },
        &Isolation::Host,
        &mut |_| Trial::Passed,
        &|_| false,
    )
    .unwrap();
    let save = Action::Write(tried["receipt"].as_str().unwrap().into());
    site.put("project/.zodchi/profiles/project.json", "user settings\r\n");
    assert!(quiet(save).is_err());
    assert_eq!(site.read(PROFILE), "user settings\r\n");
    // An unreadable folder must not look like an empty list of profiles.
    let folder = project.join(".zodchi/profiles");
    std::fs::rename(&folder, project.join("profiles-aside")).unwrap();
    std::fs::write(&folder, "not a directory").unwrap();
    assert!(quiet(Action::Preview).is_err());
    assert_eq!(std::fs::read(&folder).unwrap(), b"not a directory");
    std::fs::remove_file(&folder).unwrap();
    std::fs::rename(project.join("profiles-aside"), folder).unwrap();
}

/// The manifest stays identical, but the first trial replaces a helper of
/// the second command. That command must not run under the old consent.
fn runner_drift() {
    let (site, project) = page();
    site.put(
        "project/package.json",
        r#"{"scripts":{"build":"node build.mjs","test":"sh verify.sh"}}"#,
    );
    site.put("project/verify.sh", "original\n");
    let host = Isolation::Host;
    let preview = init(
        &project,
        Wish::default(),
        &host,
        &mut |_| panic!("preview"),
        &|_| false,
    )
    .unwrap();
    let plan = preview["plan"].as_str().unwrap();
    let request = || Wish {
        browser: None,
        action: Action::Try(plan.into()),
    };
    site.put("project/verify.sh", "changed before trial\n");
    let refused = init(
        &project,
        request(),
        &host,
        &mut |_| panic!("stale"),
        &|_| false,
    );
    assert_eq!(refused.unwrap_err().place, "consent");
    site.put("project/verify.sh", "original\n");
    let mut count = 0;
    let result = init(
        &project,
        request(),
        &host,
        &mut |_| {
            count += 1;
            site.put("project/verify.sh", "changed during trial\n");
            Trial::Passed
        },
        &|_| false,
    );
    assert_eq!(count, 1);
    assert_eq!(result.unwrap_err().place, "consent");
    assert!(!site.has(PROFILE));
}

/// A quoted path in a lifecycle hook must not turn a browser trial into
/// an ordinary test. Other package commands should still run.
fn quoted_browser() {
    let (site, project) = page();
    site.put("project/page probe.mjs", "import p from 'playwright';");
    site.put(
        "project/package.json",
        r#"{"scripts":{"build":"node build.mjs","test":"node t.mjs","posttest":"node \"./page probe.mjs\""}}"#,
    );
    let (answer, commands) = ran(
        &project,
        Steps {
            browser: Some(false),
            write: true,
        },
        "",
    );
    assert!(answer.is_ok(), "{answer:?}");
    assert!(commands.iter().any(|cmd| cmd == "npm run build"));
    assert!(
        !commands
            .iter()
            .any(|cmd| cmd == "npm run test" || cmd.starts_with("node ")),
        "{commands:?}"
    );
    let opened = zodchi_community::project::open(&project).unwrap();
    let (profile, _) = opened.prepare("edit", &["web/a.rs"]).unwrap();
    assert!(profile
        .checks()
        .iter()
        .any(|check| check.command.argv == ["npm", "run", "build"]));
    assert!(!profile
        .checks()
        .iter()
        .any(|check| check.command.argv == ["npm", "run", "test"]));
}

/// A test report in a build folder is output only for known tool syntax.
/// Keep the receipt bound to possible helpers in ambiguous commands.
fn generated_report() {
    for (command, accepted) in [
        ("vitest run --outputFile=./coverage/report.json", true),
        ("node tool.js --outputFile=coverage/report.json", false),
        (
            "vitest run --outputFile=coverage/report.json && node tool.js",
            false,
        ),
        ("vitest run -- --outputFile=coverage/report.json", false),
    ] {
        let site = Site::new("eof");
        site.drop("project/.zodchi/profiles/site.json");
        site.put("project/app.js", "// app\n");
        let project = site.task(Mode::Do).project;
        site.folder("project/coverage");
        site.put(
            "project/package.json",
            &format!(r#"{{"scripts":{{"test":"{command}"}}}}"#),
        );
        let mut wrote = false;
        let result = steps!(
            &project,
            Steps {
                browser: Some(false),
                write: true
            },
            &mut |check| {
                if check["argv"][0] == "npm" {
                    site.put("project/coverage/report.json", "{}\n");
                    wrote = true;
                }
                Trial::Passed
            },
            &|_| false,
        );
        assert!(wrote, "{command}");
        assert_eq!(result.is_ok(), accepted, "{command}: {result:?}");
        assert_eq!(site.has(PROFILE), accepted);
        if !accepted {
            assert_eq!(result.unwrap_err().place, "consent");
        }
        site.drop("project/coverage/report.json");
        std::fs::remove_dir(project.join("coverage")).unwrap();
    }
}

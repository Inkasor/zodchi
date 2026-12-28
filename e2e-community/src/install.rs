use crate::command::Site;
use crate::Case;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use zodchi_community::command::{start, Mode, Process};
use zodchi_community::install::{install, install_with, skill, Client, Places};
use zodchi_disk::Sort;

pub const CASES: &[Case] = &[
    ("community-install-plan", plan),
    ("community-install-default", default_rules),
    ("community-install-preserve", preserve),
    ("community-install-spare", spare),
    ("community-install-write", write),
    ("community-install-refuse", refuse),
    ("community-install-skill", template),
    ("community-install-command", command),
    ("community-install-rules", rules),
];

const CLIENTS: [(Client, &str, &str); 3] = [
    (Client::Codex, "codex", "Codex"),
    (Client::ClaudeCode, "claude", "Claude Code"),
    (Client::FreeHand, "free", "FreeHand"),
];

const EXAMPLE: &str = "      FIRST\n\
\x20     *** Begin Patch\n\
\x20     *** Update File: src/a.js\n\
\x20     @@\n\
\x20      unchanged line\n\
\x20     -old line\n\
\x20     +new line\n\
\x20     *** End Patch\n\
\x20     LAST";

const TEXT: &str = r#"---
name: zodchi-community
description: Use for every change of code that the user asks for, before you search or read files of the project. One command finds the files, lets the configured model make the change, runs the checks of the project and puts the files back when they fail. Not for questions or advice. When it is unclear what to change, ask the user first. Use it also when the user asks to set up Zodchi Community in a project.
---
When AGENTS.md or CLAUDE.md of the project names another way to change code, follow that and stop here. Otherwise choose by what you already know:

- You have already read the code to change in this conversation: write the edit yourself and send all of it at once.

PATCH

- You would first have to look for the code: do not look for it. Give the request to the configured model, which gets the files. Prefer direct argv: pass `do` and the complete, unmodified request as two separate arguments to the installed executable, without shell quoting in argv. Never interpolate, evaluate or split the request. Preserve double quotes, dollar expressions, backticks, literal newlines and all spaces.

  For a shell tool, run one command alone, with the request as one single-quoted argument. If the shell's native argument handling cannot preserve the exact text, use direct argv instead.

REQUEST_EXAMPLES

- The user asks to set up the project, or an answer names init: PROGRAM init
  Present the detected clients, effective routes, alternatives and checks before asking for consent. A client path is not proof of login or price. Only change a user-wide role with explicit permission via `models --set ROLE PROVIDER:MODEL[:EFFORT]`. Verify with `models`. Never install tools, approve checks or transmit project data without permission.
- For feedback, check `gh --version` if available, prepare a minimal example with invented data, and open https://github.com/Inkasor/zodchi/issues/new/choose in the browser on request. Let the user submit. Never publish private paths, code, credentials or security reports.

The answer starts with `next`: do exactly that. A command named there without a program belongs to PROGRAM. do usually takes a minute: give it the longest timeout that your tool allows, and never start it twice for one request.
"#;

fn setup(present: &[&str]) -> (Site, PathBuf, Places) {
    let site = Site::new("eof");
    let base = site.task(Mode::Do).project;
    site.folder("project/download");
    site.put("project/download/zodchi-community", "program one");
    for name in present {
        site.folder(&format!("project/{name}"));
    }
    let clients = CLIENTS.iter();
    let places = Places {
        program: base.join("download").join("zodchi-community"),
        folder: base.join("bin"),
        clients: clients
            .map(|(client, folder, _)| (*client, base.join(folder)))
            .collect(),
        windows: false,
    };
    (site, base, places)
}

fn file(base: &Path, client: &str) -> PathBuf {
    let skills = base.join(client).join("skills");
    skills.join("zodchi-community").join("SKILL.md")
}

fn text(path: &Path) -> String {
    let root = zodchi_disk::open(path.parent().unwrap()).unwrap();
    let mut bytes = Vec::new();
    let name = Path::new(path.file_name().unwrap());
    root.read(name, 1 << 20, &mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}

/// Every folder and file under the base, with the bytes of the files.
fn tree(base: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let root = zodchi_disk::open(base).unwrap();
    let (mut found, mut folders) = (Vec::new(), vec![PathBuf::new()]);
    while let Some(folder) = folders.pop() {
        for entry in root.list(&folder, 100).unwrap() {
            let path = folder.join(&entry.name);
            let mut bytes = Vec::new();
            if entry.sort == Sort::Folder {
                folders.push(path.clone());
            } else {
                root.read(&path, 1 << 20, &mut bytes).unwrap();
            }
            found.push((path, bytes));
        }
    }
    found.sort();
    found
}

/// The actions for the skills and the next step.
fn run(places: &Places) -> (Vec<String>, String) {
    let answer = install(places, true).unwrap();
    let skills = answer["skills"].as_array().unwrap().iter();
    let actions = skills.map(|entry| entry["action"].as_str().unwrap().to_owned());
    (
        actions.collect(),
        answer["next"].as_str().unwrap().to_owned(),
    )
}

fn plan() {
    let (_site, base, places) = setup(&["codex", "claude"]);
    let before = tree(&base);
    let answer = install(&places, false).unwrap();
    assert_eq!(tree(&base), before);
    let target = base.join("bin").join("zodchi-community");
    let target = target.display().to_string();
    assert_eq!(answer["program"], target.as_str());
    assert_eq!(answer["absent"].to_string(), r#"["FreeHand"]"#);
    assert_eq!(answer["skills"].as_array().unwrap().len(), 2);
    for (index, (_, folder, title)) in CLIENTS.iter().take(2).enumerate() {
        let entry = &answer["skills"][index];
        assert_eq!(entry["client"], *title);
        let path = file(&base, folder).display().to_string();
        assert_eq!(entry["path"], path.as_str());
        assert_eq!(entry["action"], "create");
    }
    let next = answer["next"].as_str().unwrap();
    let parts = [
        "simple words",
        "Codex, Claude Code",
        "consent",
        "install --yes",
    ];
    for part in parts.into_iter().chain([target.as_str()]) {
        assert!(next.contains(part), "{next}");
    }
}

fn write() {
    let (site, base, places) = setup(&["codex", "claude", "free"]);
    let target = base.join("bin").join("zodchi-community");
    let (actions, next) = run(&places);
    assert_eq!(actions, ["create", "create", "create"]);
    for part in ["ready", "anew", "init"] {
        assert!(next.contains(part), "{next}");
    }
    assert_eq!(text(&target), "program one");
    for (client, folder, _) in CLIENTS {
        assert_eq!(text(&file(&base, folder)), skill(client, &target, false));
    }
    let before = tree(&base);
    assert_eq!(run(&places).0, ["same", "same", "same"]);
    assert_eq!(tree(&base), before);
    let older = "---\nname: zodchi-community\n---\nolder\n";
    site.put("project/codex/skills/zodchi-community/SKILL.md", older);
    site.put("project/download/zodchi-community", "program two");
    let before = tree(&base);
    assert!(install(&places, true).is_err());
    assert_eq!(tree(&base), before);
    assert_eq!(text(&file(&base, "codex")), older);
    site.drop("project/codex/skills/zodchi-community/SKILL.md");
    assert_eq!(run(&places).0, ["create", "same", "same"]);
    assert_eq!(text(&target), "program two");
    let expected = skill(Client::Codex, &target, false);
    assert_eq!(text(&file(&base, "codex")), expected);
}

fn refuse() {
    let (_site, base, places) = setup(&[]);
    let before = tree(&base);
    assert!(install(&places, true).is_err());
    assert_eq!(tree(&base), before);
    let foreign = [
        "---\nname: other\n---\n",
        "---\nname: other\n---\nname: zodchi-community\n",
        "name: zodchi-community\n",
    ];
    for other in foreign {
        let (site, base, places) = setup(&["codex", "claude"]);
        site.folder("project/claude/skills");
        site.folder("project/claude/skills/zodchi-community");
        site.put("project/claude/skills/zodchi-community/SKILL.md", other);
        let before = tree(&base);
        let path = file(&base, "claude").display().to_string();
        for yes in [false, true] {
            assert_eq!(install(&places, yes).unwrap_err().place, path);
        }
        assert_eq!(tree(&base), before);
    }
}

/// Accept exactly one literal argument, with no shell syntax after its closing quote.
fn literal(argument: &str, powershell: bool) -> Option<String> {
    let mut rest = argument.strip_prefix('\'')?;
    let mut value = String::new();
    loop {
        let (part, tail) = rest.split_once('\'')?;
        value.push_str(part);
        if tail.is_empty() {
            return Some(value);
        }
        rest = if powershell {
            tail.strip_prefix('\'')?
        } else {
            tail.strip_prefix(r"\''")?
        };
        value.push('\'');
    }
}

fn check_request(built: &str, program: &str, powershell: bool) {
    let shell = if powershell { "PowerShell" } else { "Bash" };
    let heading = format!("  In {shell}, replace each embedded apostrophe with `");
    let (_, example) = built.split_once(&heading).unwrap();
    let (substitution, example) = example.split_once("`:\n\n      ").unwrap();
    let command = example.lines().next().unwrap();
    let prefix = format!("{program} do ");
    let argument = command.strip_prefix(&prefix).unwrap();
    for request in [
        "  leading",
        "trailing  ",
        "repeated   spaces",
        "don't",
        "'two''quotes'",
        "say \"hello\"",
        "$variable",
        "$(command)",
        "`command`",
        "first\nsecond\n",
        "  don't   change \"$variable\" $(command) `command`\n  next line  ",
    ] {
        let encoded = request.replace('\'', substitution);
        let filled = argument.replace("THE COMPLETE REQUEST OF THE USER", &encoded);
        let decoded = literal(&filled, powershell).unwrap();
        assert_eq!(decoded.as_bytes(), request.as_bytes());
    }
    for invalid in [
        r#""THE COMPLETE REQUEST OF THE USER""#,
        "unquoted",
        "'one' 'two'",
        "'one'; command",
        "'one'$(command)'two'",
        "'one'`command`'two'",
        "'unterminated",
    ] {
        assert_eq!(literal(invalid, powershell), None, "{invalid}");
    }
}

fn template() {
    let paths = [
        (r"C:\apps\z.exe", "C:/apps/z.exe"),
        (r"C:\My Apps\z.exe", "\"C:/My Apps/z.exe\""),
        ("/opt/z", "/opt/z"),
        ("/opt/my tools/z", "\"/opt/my tools/z\""),
    ];
    for (path, quoted) in paths {
        for (client, _, _) in CLIENTS {
            for windows in [false, true] {
                let powershell = windows && client == Client::Codex;
                let shell = |first, last| EXAMPLE.replace("FIRST", first).replace("LAST", last);
                let here = "$OutputEncoding = [Text.UTF8Encoding]::new($false); @'";
                let here = shell(here, "'@ | PROGRAM patch");
                let bash = shell("PROGRAM patch <<'EOF'", "EOF");
                let patch = if windows && client == Client::ClaudeCode {
                    format!("  In Bash:\n\n{bash}\n\n  In PowerShell:\n\n{here}")
                } else if powershell {
                    here
                } else {
                    bash
                };
                let call = if powershell && path.contains(' ') {
                    format!("& {quoted}")
                } else {
                    quoted.to_owned()
                };
                let bash_do = r"  In Bash, replace each embedded apostrophe with `'\''`:

      PROGRAM do 'THE COMPLETE REQUEST OF THE USER'";
                let ps_call = if path.contains(' ') {
                    format!("& {quoted}")
                } else {
                    quoted.to_owned()
                };
                let here_do = format!(
                    "  In PowerShell, replace each embedded apostrophe with `''`:\n\n      {ps_call} do 'THE COMPLETE REQUEST OF THE USER'"
                );
                let both = windows && client == Client::ClaudeCode;
                let examples = if both {
                    format!("{bash_do}\n\n{here_do}")
                } else if powershell {
                    here_do
                } else {
                    bash_do.to_owned()
                };
                let expected = TEXT
                    .replace("PATCH", &patch)
                    .replace("REQUEST_EXAMPLES", &examples);
                let built = skill(client, Path::new(path), windows);
                assert_eq!(built, expected.replace("PROGRAM", &call));
                if !powershell {
                    check_request(&built, quoted, false);
                }
                if powershell || both {
                    check_request(&built, &ps_call, true);
                }
                let mut lines = built.lines();
                let description = lines.find_map(|line| line.strip_prefix("description: "));
                assert!(description.unwrap().chars().count() <= 1024);
            }
        }
    }
}

/// Only explicit opt-in creates prompt rules, never grants or network exceptions.
fn rules() {
    let (site, base, places) = setup(&["codex", "claude"]);
    let path = base.join("codex/rules/zodchi-community.rules");
    let target = base.join("bin").join("zodchi-community");
    let action = |places: &Places, yes| {
        let answer = install_with(places, yes, true).unwrap();
        assert_eq!(answer["rules"].as_array().unwrap().len(), 1);
        assert_eq!(answer["rules"][0]["client"], "Codex");
        let place = PathBuf::from(answer["rules"][0]["path"].as_str().unwrap());
        assert_eq!(place, path);
        let next = answer["next"].as_str().unwrap();
        assert_eq!(next.contains("install --yes --codex-rules"), !yes, "{next}");
        assert_eq!(next.contains("Ask separately"), !yes, "{next}");
        answer["rules"][0]["action"].as_str().unwrap().to_owned()
    };
    assert_eq!(action(&places, false), "create");
    assert!(!base.join("codex/rules").exists());
    assert_eq!(action(&places, true), "create");
    let program = target.to_str().unwrap();
    let program = if cfg!(windows) {
        program.replace('\\', "/")
    } else {
        program.to_owned()
    };
    let expected = format!(
        "# Written by zodchi-community\nprefix_rule(pattern=[\"{program}\", \"do\"], decision=\"prompt\")\nprefix_rule(pattern=[\"{program}\", \"patch\"], decision=\"prompt\")\n"
    );
    assert_eq!(text(&path), expected);
    assert_eq!(action(&places, true), "same");
    let name = "project/codex/rules/zodchi-community.rules";
    site.put("project/download/zodchi-community", "program two");
    for changed in [
        format!("{expected}# my edit\n"),
        "# Written by zodchi-community\nolder\n".to_owned(),
        "prefix_rule(pattern=[\"git\"], decision=\"allow\")\n".to_owned(),
        format!("# Written by zodchi-community\nprefix_rule(pattern=[\"{program}\"], decision=\"allow\")\n"),
    ] {
        site.put(name, &changed);
        let before = tree(&base);
        for opt_in in [false, true] {
            for yes in [false, true] {
                let place = install_with(&places, yes, opt_in).unwrap_err().place;
                assert_eq!(PathBuf::from(place), path);
                assert_eq!(tree(&base), before);
            }
        }
    }

    // The warning belongs to Windows, to Codex and to a path with a space.
    let (_site, base, mut places) = setup(&["codex"]);
    for (windows, folder) in [(true, "my bin"), (true, "bin"), (false, "my bin")] {
        places.windows = windows;
        places.folder = base.join(folder);
        let answer = install_with(&places, false, true).unwrap();
        let spaced = places.folder.join("zodchi-community");
        let spaced = spaced.to_str().unwrap().contains(' ');
        assert_eq!(answer.get("warning").is_some(), windows && spaced);
    }
    for folder in ["$var", "x;anything", "break\nline"] {
        places.folder = base.join(folder);
        assert!(install_with(&places, true, true).is_err());
    }

    let (_site, base, places) = setup(&["claude"]);
    assert!(install_with(&places, true, true).is_err());
    let answer = install(&places, true).unwrap();
    assert_eq!(answer["rules"].to_string(), "[]");
    assert!(!base.join("codex").exists());
    let next = install(&places, false).unwrap()["next"].to_string();
    assert!(!next.contains("chatgpt.com"), "{next}");
}

/// The command line with the folders of the variables, and the usual one of FreeHand.
fn command() {
    let (site, base, places) = setup(&["codex", ".freehand"]);
    site.folder("project/share");
    let named = |name: &str, folder: &str| (name.into(), base.join(folder).into_os_string());
    let mut process = Process {
        variables: vec![
            named("HOME", ""),
            named("USERPROFILE", ""),
            named("LOCALAPPDATA", "share"),
            named("XDG_DATA_HOME", "share"),
            named("CODEX_HOME", "codex"),
            named("CLAUDE_CONFIG_DIR", "claude"),
        ],
        program: places.program,
        temporary: PathBuf::new(),
    };
    let cancel = AtomicBool::new(false);
    let run = |process: &Process, list: &[&str]| {
        let list: Vec<_> = list.iter().map(Into::into).collect();
        start(&list, process, &mut "".as_bytes(), &cancel)
    };
    let before = tree(&base);
    let (answer, code) = run(&process, &["install"]);
    assert_eq!(code, 0, "{answer}");
    assert!(answer.contains(r#""absent":["Claude Code"]"#), "{answer}");
    for list in [&["install", "--yes", "x"], &["install", "x"][..]] {
        assert_eq!(run(&process, list).1, 2);
    }
    assert_eq!(tree(&base), before);
    let (answer, code) = run(&process, &["install", "--yes"]);
    assert_eq!(code, 0, "{answer}");
    let free = text(&file(&base, ".freehand"));
    let program = "ZodchiCommunity/bin/zodchi-community";
    assert!(free.contains(program), "{free}");
    assert_eq!(answer.matches(r#""action":"create""#).count(), 2);
    let rules = base.join("codex/rules/zodchi-community.rules");
    assert!(!rules.exists());
    assert_eq!(run(&process, &["install", "--codex-rules"]).1, 0);
    assert_eq!(run(&process, &["install", "--yes", "--yes"]).1, 2);
    assert_eq!(
        run(&process, &["install", "--codex-rules", "--codex-rules"]).1,
        2
    );
    assert!(!rules.exists());
    assert_eq!(run(&process, &["install", "--yes", "--codex-rules"]).1, 0);
    assert_eq!(text(&rules).matches("decision=\"prompt\"").count(), 2);
    // FreeHand names its own folder when it is not the usual one.
    site.folder("project/free");
    process.variables.push(named("FREEHAND_HOME", "free"));
    let (answer, _) = run(&process, &["install", "--yes"]);
    assert_eq!(answer.matches(r#""action":"create""#).count(), 1);
    assert_eq!(text(&file(&base, "free")), free);
}

fn default_rules() {
    let (_site, base, places) = setup(&["codex"]);
    for yes in [false, true] {
        let answer = install(&places, yes).unwrap();
        assert_eq!(answer["rules"].to_string(), "[]");
        assert!(!answer.to_string().contains("chatgpt.com"));
        assert!(!base.join("codex/rules").exists());
    }
}

/// A marker is not evidence of an unchanged file. Do not even update the program.
fn preserve() {
    let (site, base, places) = setup(&["codex", "claude", "free"]);
    run(&places);
    site.put("project/download/zodchi-community", "program two");
    for (_, folder, _) in CLIENTS {
        let path = file(&base, folder);
        let name = format!("project/{folder}/skills/zodchi-community/SKILL.md");
        let original = text(&path);
        site.put(&name, &format!("{original}\nKeep these instructions.\n"));
        let before = tree(&base);
        for yes in [false, true] {
            assert_eq!(
                PathBuf::from(install(&places, yes).unwrap_err().place),
                path
            );
            assert_eq!(tree(&base), before);
        }
        site.put(&name, &original);
    }
}

/// A pre-existing staging file left behind by an interrupted installation is not ours.
fn spare() {
    let (site, base, places) = setup(&["claude"]);
    site.folder("project/bin");
    let other = format!("bin/zodchi-community.{}.new", std::process::id());
    site.put(&format!("project/{other}"), "preserved");
    assert_eq!(run(&places).0, ["create"]);
    assert_eq!(text(&base.join(other)), "preserved");
}

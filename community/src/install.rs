//! Places the program and its skill: a plan without consent, whole files with it.

use crate::ask::Refusal;
use crate::world::open_folder;
use serde_json::{json, Value};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use zodchi_disk::{Fault, Kind};

const LIMIT: u64 = 1 << 28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Codex,
    ClaudeCode,
    FreeHand,
}

/// Everything that install knows of the computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    pub program: PathBuf,
    pub folder: PathBuf,
    pub clients: Vec<(Client, PathBuf)>,
    pub windows: bool,
}

/// The bytes and the mode of a file, none when it is missing.
type Seen = Option<(Vec<u8>, u32)>;

/// A text file of one assistant: its skill or the rules of Codex.
struct Placed {
    client: &'static str,
    path: PathBuf,
    text: String,
    action: &'static str,
}

/// The skill of one client, with the installed program as its command.
pub fn skill(client: Client, program: &Path, windows: bool) -> String {
    let powershell = windows && client == Client::Codex;
    let path = program.to_string_lossy().replace('\\', "/");
    let command = match (path.contains(' '), powershell) {
        (false, _) => path,
        (true, false) => format!("\"{path}\""),
        (true, true) => format!("& \"{path}\""),
    };
    let here = r"$OutputEncoding = [Text.UTF8Encoding]::new($false); @'";
    let shells = [
        (here.to_owned(), format!("'@ | {command} patch")),
        (format!("{command} patch <<'EOF'"), "EOF".to_owned()),
    ];
    let example = |(first, last): &(String, String)| {
        format!(
            r"      {first}
      *** Begin Patch
      *** Update File: src/a.js
      @@
       unchanged line
      -old line
      +new line
      *** End Patch
      {last}"
        )
    };
    let [here, bash] = shells.each_ref().map(example);
    // Claude Code on Windows has the one shell or the other.
    let patch = match client {
        Client::ClaudeCode if windows => {
            format!("  In Bash:\n\n{bash}\n\n  In PowerShell:\n\n{here}")
        }
        _ if powershell => here,
        _ => bash,
    };
    let bash_do = format!(
        r"  In Bash, replace each embedded apostrophe with `'\''`:

      {command} do 'THE COMPLETE REQUEST OF THE USER'"
    );
    let operator = if !powershell && command.starts_with('"') {
        "& "
    } else {
        ""
    };
    let here_do = format!(
        r"  In PowerShell, replace each embedded apostrophe with `''`:

      {operator}{command} do 'THE COMPLETE REQUEST OF THE USER'"
    );
    let request = match client {
        Client::ClaudeCode if windows => format!("{bash_do}\n\n{here_do}"),
        _ if powershell => here_do,
        _ => bash_do,
    };
    format!(
        r#"---
name: zodchi-community
description: Use for every change of code that the user asks for, before you search or read files of the project. One command finds the files, lets the configured model make the change, runs the checks of the project and puts the files back when they fail. Not for questions or advice. When it is unclear what to change, ask the user first. Use it also when the user asks to set up Zodchi Community in a project.
---
When AGENTS.md or CLAUDE.md of the project names another way to change code, follow that and stop here. Otherwise choose by what you already know:

- You have already read the code to change in this conversation: write the edit yourself and send all of it at once.

{patch}

- You would first have to look for the code: do not look for it. Give the request to the configured model, which gets the files. Prefer direct argv: pass `do` and the complete, unmodified request as two separate arguments to the installed executable, without shell quoting in argv. Never interpolate, evaluate or split the request. Preserve double quotes, dollar expressions, backticks, literal newlines and all spaces.

  For a shell tool, run one command alone, with the request as one single-quoted argument. If the shell's native argument handling cannot preserve the exact text, use direct argv instead.

{request}

- The user asks to set up the project, or an answer names init: {command} init
  Present the detected clients, effective routes, alternatives and checks before asking for consent. A client path is not proof of login or price. Only change a user-wide role with explicit permission via `models --set ROLE PROVIDER:MODEL[:EFFORT]`. Verify with `models`. Never install tools, approve checks or transmit project data without permission.
- For feedback, check `gh --version` if available, prepare a minimal example with invented data, and open https://github.com/Inkasor/zodchi/issues/new/choose in the browser on request. Let the user submit. Never publish private paths, code, credentials or security reports.

The answer starts with `next`: do exactly that. A command named there without a program belongs to {command}. do usually takes a minute: give it the longest timeout that your tool allows, and never start it twice for one request.
"#
    )
}

const SPACED: &str = "The path of the program has a space, for which Codex does not apply its rule on Windows: it will ask before each start.";

/// No automatic escalation or network exception. Even the optional rules
/// only prompt for the two editing verbs of this particular executable.
fn rules(program: &Path) -> String {
    let path = program.to_string_lossy();
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.into_owned()
    };
    let path = Value::String(path);
    format!(
        r#"# Written by zodchi-community
prefix_rule(pattern=[{path}, "do"], decision="prompt")
prefix_rule(pattern=[{path}, "patch"], decision="prompt")
"#
    )
}

/// A name or comment survives user edits. Only byte-identical settings are
/// recognized; neither old versions nor local edits are replaced.
fn placed(client: &'static str, path: PathBuf, text: String) -> Result<Placed, Refusal> {
    let action = match read(&path)? {
        None => "create",
        Some((bytes, _)) if bytes == text.as_bytes() => "same",
        Some(_) => return Err(Refusal::new(
            &shown(&path),
            "existing settings differ and will not be replaced",
            "ask the user to review and back up this file; do not move or edit it automatically",
        )),
    };
    Ok(Placed {
        client,
        path,
        text,
        action,
    })
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn refused(path: &Path, fault: &Fault) -> Refusal {
    Refusal::new(&shown(path), &fault.reason, &fault.next)
}

fn parts(path: &Path) -> (&Path, &Path) {
    let name = path.file_name().map_or(path, Path::new);
    (path.parent().unwrap_or(path), name)
}

fn read(path: &Path) -> Result<Seen, Refusal> {
    let (folder, name) = parts(path);
    let mut bytes = Vec::new();
    match zodchi_disk::open(folder).and_then(|root| root.read(name, LIMIT, &mut bytes)) {
        Ok(stamp) => Ok(Some((bytes, stamp.mode))),
        Err(fault) if fault.kind == Kind::Missing => Ok(None),
        Err(fault) => Err(refused(path, &fault)),
    }
}

/// Writes the whole file beside the target and only then gives it the name.
fn put(path: &Path, bytes: &[u8], mode: u32, old: &Seen) -> Result<(), Fault> {
    let (folder, name) = parts(path);
    let root = open_folder(folder)?;
    let mut spare = name.as_os_str().to_owned();
    spare.push(format!(".{:016x}.new", RandomState::new().hash_one(path)));
    let spare = Path::new(&spare);
    let Some((old, _)) = old else {
        root.temporary(spare, bytes, mode)?.move_new(name)?;
        return Ok(());
    };
    let mut pin = root.pin(name)?;
    let mut now = Vec::new();
    pin.read(LIMIT, &mut now)?;
    if now != *old {
        return Err(Fault {
            kind: Kind::Changed,
            place: shown(path),
            reason: "the file changed after it was inspected".to_owned(),
            next: "repeat install".to_owned(),
        });
    }
    root.temporary(spare, bytes, mode)?.replace(pin)?;
    Ok(())
}

/// Tells what would be placed and, with consent, places it; every refusal of a check comes first.
pub fn install(place: &Places, yes: bool) -> Result<Value, Refusal> {
    install_with(place, yes, false)
}

/// Codex rules require a separate choice, never implied by `--yes`.
pub fn install_with(place: &Places, yes: bool, codex_rules: bool) -> Result<Value, Refusal> {
    let source = &place.program;
    let fail = |path: &Path, why: &str, next: &str| Refusal::new(&shown(path), why, next);
    let target = place.folder.join(parts(source).1);
    // This name becomes part of shell examples in a skill. Refuse names that
    // could expand or split into other commands, even inside double quotes.
    let safe = |c: char| c.is_alphanumeric() || " /:._-".contains(c) || cfg!(windows) && c == '\\';
    if !target.to_str().is_some_and(|path| path.chars().all(safe)) {
        return Err(fail(
            &target,
            "unsafe program path for a shell instruction",
            "use a plain program and folder name",
        ));
    }
    let (mut skills, mut rules) = (Vec::new(), Vec::new());
    let (mut names, mut absent) = (Vec::new(), Vec::new());
    for (client, settings) in &place.clients {
        let title = match client {
            Client::Codex => "Codex",
            Client::ClaudeCode => "Claude Code",
            Client::FreeHand => "FreeHand",
        };
        match zodchi_disk::open(settings) {
            Ok(_) => names.push(title),
            Err(fault) if fault.kind == Kind::Missing => {
                absent.push(title);
                continue;
            }
            Err(fault) => return Err(refused(settings, &fault)),
        }
        let path = settings
            .join("skills")
            .join("zodchi-community")
            .join("SKILL.md");
        let text = self::skill(*client, &target, place.windows);
        skills.push(placed(title, path, text)?);
        if *client == Client::Codex {
            let path = settings.join("rules").join("zodchi-community.rules");
            // Also catch a legacy blanket permission before replacing the binary.
            let file = placed(title, path, self::rules(&target))?;
            if codex_rules {
                rules.push(file);
            }
        }
    }
    if codex_rules && rules.is_empty() {
        return Err(fail(
            &target,
            "no Codex settings folder here",
            "omit --codex-rules",
        ));
    }
    if skills.is_empty() {
        let next = "install Codex, Claude Code or FreeHand, start it once and repeat install";
        return Err(fail(
            &target,
            "no assistant has a settings folder here",
            next,
        ));
    }
    let Some((program, mode)) = read(source)? else {
        return Err(fail(
            source,
            "the program file is missing",
            "run install again",
        ));
    };
    let old = read(&target)?;
    if yes {
        if old.as_ref().map(|(bytes, _)| bytes) != Some(&program) {
            put(&target, &program, mode, &old).map_err(|fault| match fault.kind {
                Kind::Busy | Kind::Denied => {
                    let next = "close the running program and repeat install --yes";
                    fail(&target, &fault.reason, next)
                }
                _ => refused(&target, &fault),
            })?;
        }
        for file in skills
            .iter()
            .chain(&rules)
            .filter(|file| file.action != "same")
        {
            put(&file.path, file.text.as_bytes(), 0o644, &None)
                .map_err(|fault| refused(&file.path, &fault))?;
        }
    }
    let next = if yes {
        "It is ready. Start the assistant anew; a project begins with init.".to_owned()
    } else {
        let (permit, flags) = if codex_rules {
            (" Ask separately about Codex prompt rules for do and patch only. They grant no sandbox or network bypass. If declined, omit --codex-rules.", " --codex-rules")
        } else {
            (" No permissions will be granted.", "")
        };
        format!(
            "Tell the user in simple words that the program is copied to {} and the instruction is added for these assistants: {}.{permit} Ask for consent and only then run install --yes{flags}.",
            shown(&target),
            names.join(", ")
        )
    };
    let entry = |file: &Placed| json!({"client": file.client, "path": shown(&file.path), "action": file.action});
    let list = |files: &[Placed]| files.iter().map(entry).collect::<Vec<Value>>();
    let mut answer = json!({"ok": true, "program": shown(&target), "absent": absent, "skills": list(&skills), "rules": list(&rules), "next": next});
    let spaced = place.windows && shown(&target).contains(' ');
    if let (true, false, Some(answer)) = (spaced, rules.is_empty(), answer.as_object_mut()) {
        answer.insert("warning".to_owned(), SPACED.into());
    }
    Ok(answer)
}

//! Entry point of the `z3-cases` binary. Runs the `.case` files from `<cases-dir>/base`
//! against the `z3` library using fixture-driven fakes, then starts the built product
//! for `--help` and for the cases marked `@real`. With `--process`, also run
//! each ordinary file scenario in its own project through the executable.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::process::{Command, ExitCode};
use std::time::Instant;

mod process {
    include!("../src/process.rs");
    include!("legacy.rs");
}

use process::RealProcess;

const START_ARGS: [&str; 3] = ["run", "--prompt", "home space/prompt"];
const REAL_ARGS: [&str; 5] = ["research", "project", "person", "working", "q"];
const EXPECTED_ROLE: &str =
    r#"{"kind":"text","mode":"expert","sandbox":"read-only","webSearch":true}"#;
const EXPECTED_PLAN_ROLE: &str = r#"{"kind":"text","mode":"expert","fast":false}"#;
const EXPECTED_WRITER_ROLE: &str = r#"{"kind":"text","mode":"expert"}"#;

struct Case {
    id: String,
    args: Vec<String>,
    files: Vec<(String, String)>,
    code: u8,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    micros: u128,
    difference: Option<String>,
    data: RefCell<Vec<u8>>,
    ops: RefCell<String>,
    following_up: bool,
    trial_run: Cell<u64>,
    scratch: RefCell<Option<BTreeMap<String, Vec<u8>>>>,
    live: RefCell<BTreeMap<String, Vec<u8>>>,
}

impl z3::Files for Case {
    fn clean_revision(&self) -> Result<String, String> {
        let revision = if self.ops.borrow().contains('M') {
            self.fixture("@later").or_else(|| self.fixture("@revision"))
        } else {
            self.fixture("@revision")
        };
        match revision {
            None => Err("start: cannot verify Git workspace".to_owned()),
            Some("dirty") => Err("start: uncommitted changes".to_owned()),
            Some(revision) => Ok(revision.to_owned()),
        }
    }

    fn read(&self, path: &str) -> Result<String, String> {
        self.ops.borrow_mut().push('R');
        if self.following_up && self.args.get(4).map(String::as_str) == Some(path) {
            if let Some(changed) = self.fixture("@then-question") {
                return Ok(changed.to_owned());
            }
        }
        self.fixture(path)
            .map(str::to_owned)
            .ok_or_else(|| format!("{path}: not found"))
    }

    fn project_key(&self) -> &str {
        self.fixture("@project").unwrap_or("local")
    }

    fn legacy_proof(&self) -> bool {
        true
    }

    fn proof_tree(&self, run: u64) -> Option<&dyn z3::GateTree> {
        (self.fixture("@proof").is_some()
            && run == 1
            && !(self.following_up && self.fixture("@proof-off").is_some()))
        .then_some(self)
    }

    fn check_proof(
        &self,
        run: u64,
        input: &z3::TrialInput<'_>,
    ) -> Result<(Vec<String>, io::Result<z3::ProcessOutput>), String> {
        self.stage(
            'T',
            run == 1 && *self.live.borrow() == self.disk_overlay("@staged/"),
        )
        .map_err(|_| "disk unavailable".to_owned())?;
        let prefix = format!("{}/base/", input.root);
        let stems = self
            .live
            .borrow()
            .keys()
            .filter_map(|path| {
                let name = path.strip_prefix(&prefix)?;
                if name.contains('/') {
                    return None;
                }
                name.strip_suffix(".case").map(str::to_owned)
            })
            .collect();
        let argv = input.argv(OsStr::new(&input.root));
        let result = z3::Process::start(self, OsStr::new(&input.program), &argv);
        Ok((stems, result))
    }

    fn model(&self, key: &str, request: &str) -> Result<String, String> {
        if self.fixture("@snapshot").is_some() || self.fixture("@proof").is_some() {
            self.ops.borrow_mut().push('M');
            let answer = match key {
                "z3:local:1:plan" => self.fixture("@snapshot-plan"),
                "z3:local:1:retry1:write" | "z3:local:1:retry2:write"
                    if request.contains("Failure reason: invalid answer format")
                        && request.contains("Rewrite from zero.")
                        && !request.contains("bad-answer") =>
                {
                    self.fixture("@retry")
                }
                "z3:local:1:write" => self
                    .fixture("@model")
                    .and_then(|text| text.strip_prefix('+')),
                _ => None,
            };
            return answer.map(str::to_owned).ok_or_else(|| {
                self.ops.borrow_mut().push('!');
                "model: invalid script".to_owned()
            });
        }
        let expected = self.fixture("@request").and_then(|s| s.split_once('\n'));
        if expected != Some((key, request)) {
            self.ops.borrow_mut().push('!');
            return Err("model: unexpected request".to_owned());
        }
        self.ops.borrow_mut().push('M');
        if let Some(program) = self.fixture("@start") {
            return self.start_refusal(program);
        }
        if let Some(expected_key) = self.fixture("@inputs") {
            if let Some(answer) = self.check_inputs(expected_key, key, request)? {
                return Ok(answer);
            }
        }
        match self
            .fixture("@model")
            .unwrap_or("-model: not connected")
            .split_at_checked(1)
        {
            Some(("+", text)) => Ok(text.to_owned()),
            Some(("-", text)) => Err(text.to_owned()),
            _ => {
                self.ops.borrow_mut().push('!');
                Err("model: invalid script".to_owned())
            }
        }
    }

    fn journal(&self) -> io::Result<z3::Opened<'_>> {
        self.ops.borrow_mut().push('O');
        match self.fixture("@fault") {
            Some("busy") => return Err(io::ErrorKind::WouldBlock.into()),
            Some("open") => return Err(io::ErrorKind::BrokenPipe.into()),
            _ => {}
        }
        let data = self.data.borrow().clone();
        let commit: z3::Commit<'_> = Box::new(move |at: usize, bytes: &[u8]| -> io::Result<()> {
            self.ops.borrow_mut().push('W');
            if self.fixture("@cut") == Some(self.ops.borrow().as_str()) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            {
                let mut stored = self.data.borrow_mut();
                if at > stored.len() {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                stored.truncate(at);
                stored.extend_from_slice(bytes);
            }
            if self.fixture("@fault") == Some(self.ops.borrow().as_str()) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Ok(())
        });
        Ok((data, commit))
    }

    fn trial(&self, run: u64, answer: &str) -> io::Result<Result<(), String>> {
        if self.fixture("@snapshot").is_some() {
            self.stage(
                'T',
                run == 1 && self.fixture("@snapshot-plan") == Some(answer),
            )?;
            return Ok(Ok(()));
        }
        if self.fixture("@stage").is_some() {
            self.trial_run.set(run);
            let (project, scratch) = self.synthetic();
            return process::try_cases(self, self, self, &project, &scratch, answer);
        }
        if let Some(declared) = self.fixture("@trial-declared") {
            return self.declared_trial(declared, answer);
        }
        let Some(script) = self.fixture("@trial") else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let expected = format!("{run}\n{answer}");
        if self.fixture("@trial-input") != Some(expected.as_str()) {
            self.ops.borrow_mut().push('!');
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.ops.borrow_mut().push('T');
        match script.split_at_checked(1) {
            Some(("+", "")) => Ok(Ok(())),
            Some(("-", reason)) if !reason.is_empty() => Ok(Err(reason.to_owned())),
            _ => {
                self.ops.borrow_mut().push('!');
                Err(io::ErrorKind::InvalidData.into())
            }
        }
    }

    fn land(&self, _: u64, _: &str, receipt: &str) -> Result<Option<String>, String> {
        if !receipt.starts_with("+\n") {
            return Err("land: missing green receipt".into());
        }
        match self.fixture("@land") {
            Some("blocked") => Err("land: workspace changed".into()),
            other => Ok(other.map(str::to_owned)),
        }
    }

    fn gate(
        &self,
        run: u64,
        phase: &str,
        prepared: &str,
        changes: &[(&str, &str, &str)],
        cases: &z3::ProposedCases<'_>,
    ) -> Result<String, String> {
        if self.fixture("@snapshot").is_some() && self.fixture("@in-place").is_some() {
            let mark = match phase {
                "prepare" => 'p',
                "check" => 't',
                "restore" => 'u',
                _ => {
                    self.ops.borrow_mut().push('!');
                    return Err("unexpected gate phase".to_owned());
                }
            };
            self.stage(
                mark,
                run == 1 && (phase != "prepare" || prepared.is_empty()),
            )
            .map_err(|_| "disk unavailable".to_owned())?;
            return match phase {
                "prepare" => {
                    if self.fixture("@format-stdin").is_some() {
                        z3::prepare_formatted_gate_stage(self, self, changes, cases)
                    } else {
                        z3::prepare_gate_stage(self, changes, cases)
                    }
                }
                "restore" => {
                    z3::apply_gate_stage(self, prepared, changes, cases, true)?;
                    Ok(String::new())
                }
                _ => {
                    z3::apply_gate_stage(self, prepared, changes, cases, false)?;
                    if *self.live.borrow() != self.disk_overlay("@staged/") {
                        self.ops.borrow_mut().push('!');
                        return Err("staged disk mismatch".to_owned());
                    }
                    self.fixture("@gate-result")
                        .map(str::to_owned)
                        .ok_or_else(|| "check unavailable".to_owned())
                }
            };
        }
        if let Some(expected) = self.fixture("@snapshot") {
            return match phase {
                "prepare" => {
                    self.stage('p', run == 1 && prepared.is_empty())
                        .map_err(|_| "disk unavailable".to_owned())?;
                    z3::prepare_gate_snapshot(changes, cases, |path| {
                        self.ops.borrow_mut().push('r');
                        if self
                            .fixture("@unsafe")
                            .is_some_and(|text| text.split('\n').any(|line| line == path))
                        {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        let name = format!("@disk/{path}");
                        Ok(self.fixture(&name).map(|_| self.stream(&name)))
                    })
                }
                "restore" => {
                    self.stage('u', run == 1)
                        .map_err(|_| "disk unavailable".to_owned())?;
                    let valid = prepared == expected
                        && z3::decode_gate_snapshot(prepared).is_some_and(|snapshot| {
                            snapshot.files.iter().all(|(path, value)| {
                                let name = format!("@disk/{path}");
                                *value == self.fixture(&name).map(|_| self.stream(&name))
                            })
                        });
                    if !valid {
                        self.ops.borrow_mut().push('!');
                        Err("invalid snapshot".to_owned())
                    } else {
                        Err("snapshot only".to_owned())
                    }
                }
                _ => {
                    self.ops.borrow_mut().push('!');
                    Err("unexpected gate phase".to_owned())
                }
            };
        }
        let expected = self.fixture("@gate-input").ok_or("not configured")?;
        let mut input = format!("{run}\n");
        for &(path, old, new) in changes {
            input.push_str(&format!(
                "%%file {path} {} {}\n{old}\n{new}\n",
                old.len(),
                new.len()
            ));
        }
        for (path, body) in cases {
            input.push_str(&format!("%%case {path} {}\n{body}\n", body.len()));
        }
        let commands = self.fixture("@gate-commands").is_some();
        let known = if commands {
            self.fixture("z3-gate.txt")
        } else {
            self.fixture("@gate-prepared")
        };
        let (mark, valid) = match phase {
            "prepare" => ('p', prepared.is_empty()),
            "check" => ('t', known == Some(prepared)),
            "restore" => ('u', known == Some(prepared)),
            _ => {
                self.ops.borrow_mut().push('!');
                return Err("unexpected gate phase".to_owned());
            }
        };
        self.stage(mark, valid && input == expected)
            .map_err(|_| "disk unavailable".to_owned())?;
        if commands {
            return self.gate_commands(phase, prepared, changes);
        }
        match phase {
            "prepare" => self
                .fixture("@gate-prepared")
                .map(str::to_owned)
                .ok_or_else(|| "missing preparation fixture".to_owned()),
            "check" => self
                .fixture("@gate-result")
                .map(str::to_owned)
                .ok_or_else(|| "check unavailable".to_owned()),
            _ => Ok(String::new()),
        }
    }

    fn clear_trial(&self, run: u64) -> io::Result<()> {
        if self.fixture("@snapshot").is_some() {
            return self.stage('C', run == 1);
        }
        let script = self.fixture("@trial-clear").unwrap_or_default();
        let (retry, value) = match script.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, script),
        };
        if value != run.to_string() {
            self.ops.borrow_mut().push('!');
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.ops.borrow_mut().push('C');
        if retry && !self.following_up {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        *self.scratch.borrow_mut() = None;
        Ok(())
    }
}

impl z3::GateTree for Case {
    fn quiet(&self) -> bool {
        self.fixture("@no-quiet") != Some(self.ops.borrow().as_str())
    }

    fn inspect(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        let unsafe_path = |fixture| {
            self.fixture(fixture)
                .is_some_and(|text| text.split('\n').any(|line| line == path))
        };
        if unsafe_path("@unsafe") || (self.following_up && unsafe_path("@unsafe-follow")) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(self.live.borrow().get(path).cloned())
    }

    fn outside(&self, targets: &[&str]) -> io::Result<String> {
        if self.fixture("@no-witness") == Some(self.ops.borrow().as_str()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let live = self.live.borrow();
        let entries: Vec<_> = live
            .iter()
            .filter(|(path, _)| !targets.contains(&path.as_str()))
            .collect();
        Ok(format!("{entries:?}"))
    }

    fn replace(&self, path: &str, before: Option<&[u8]>, after: Option<&[u8]>) -> io::Result<()> {
        let matches_before = self.live.borrow().get(path).map(Vec::as_slice) == before;
        self.stage('w', matches_before)?;
        let mut live = self.live.borrow_mut();
        if let Some(bytes) = after {
            live.insert(path.to_owned(), bytes.to_vec());
        } else {
            live.remove(path);
        }
        Ok(())
    }
}

impl z3::Process for Case {
    fn start_input(
        &self,
        program: &OsStr,
        args: &[&OsStr],
        input: &[u8],
    ) -> io::Result<z3::ProcessOutput> {
        let n = self
            .ops
            .borrow()
            .rsplit('p')
            .next()
            .unwrap_or_default()
            .matches('F')
            .count()
            + 1;
        let name = format!("@stdin-in-{n}");
        let valid = self.fixture("@format-stdin").is_some()
            && program == OsStr::new("rustfmt")
            && args == ["--emit", "stdout", "--edition", "2021"].map(OsStr::new)
            && self.fixture(&name).is_some()
            && self.stream(&name) == input;
        self.stage('F', valid)?;
        Ok(z3::ProcessOutput {
            code: self
                .fixture(&format!("@stdin-code-{n}"))
                .and_then(|s| s.parse().ok()),
            stdout: self.stream(&format!("@stdin-out-{n}")),
            stderr: self.stream(&format!("@stdin-err-{n}")),
        })
    }

    fn start(&self, program: &OsStr, args: &[&OsStr]) -> io::Result<z3::ProcessOutput> {
        if self.fixture("@gate-commands").is_some() {
            return self.gate_command_start(program, args);
        }
        if let Some(wire) = self.fixture("@wire") {
            let expected = wire.replace("home space/", &format!("home space{MAIN_SEPARATOR}"));
            let staged = self.fixture("@stage").is_some();
            let same = if staged {
                let scratch = self.synthetic().1;
                let actual: Vec<String> = std::iter::once(program)
                    .chain(args.iter().copied())
                    .enumerate()
                    .map(|(index, arg)| {
                        if index == 0 || arg == scratch.as_os_str() {
                            fake(&arg.to_string_lossy())
                        } else {
                            arg.to_string_lossy().into_owned()
                        }
                    })
                    .collect();
                expected.split('\n').eq(actual.iter().map(String::as_str))
            } else {
                let actual = std::iter::once(program).chain(args.iter().copied());
                expected.split('\n').map(OsStr::new).eq(actual)
            };
            self.ops.borrow_mut().push(if same { 'S' } else { '!' });
            if staged {
                return self.staged();
            }
            if self.fixture("@real") == Some("reply") {
                return self.port(args);
            }
            let follow = self.following_up && self.fixture("@then-process").is_some();
            let (code_name, out_name, err_name) = if follow {
                ("@then-process", "@then-out", "@then-err")
            } else {
                ("@process", "@out", "@err")
            };
            if self.fixture(code_name) == Some("start-error") {
                return Err(io::ErrorKind::NotFound.into());
            }
            return Ok(z3::ProcessOutput {
                code: self.fixture(code_name).and_then(|s| s.parse().ok()),
                stdout: self.stream(out_name),
                stderr: self.stream(err_name),
            });
        }
        let same = self.fixture("@start").map(OsStr::new) == Some(program)
            && args == START_ARGS.map(OsStr::new);
        self.ops.borrow_mut().push(if same { 'S' } else { '!' });
        Err(io::ErrorKind::NotFound.into())
    }

    fn gateway(&self) -> Option<OsString> {
        self.fixture("@program").map(OsString::from)
    }
}

impl process::TrialDisk for Case {
    fn reset(&self, scratch: &Path) -> io::Result<()> {
        let valid = scratch == self.synthetic().1.as_path();
        self.stage('X', valid)?;
        *self.scratch.borrow_mut() = None;
        Ok(())
    }

    fn list(&self, base: &Path) -> io::Result<Vec<(String, bool)>> {
        self.stage('L', base == self.base_dir().as_path())?;
        let text = self.fixture("@stage").unwrap_or_default();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        Ok(text
            .split('\n')
            .map(|entry| match entry.strip_prefix('!') {
                Some(name) => (name.to_owned(), false),
                None => (entry.to_owned(), true),
            })
            .collect())
    }

    fn make_base(&self, scratch: &Path) -> io::Result<()> {
        let valid = scratch == self.synthetic().1.as_path() && self.scratch.borrow().is_none();
        self.stage('K', valid)?;
        *self.scratch.borrow_mut() = Some(BTreeMap::new());
        Ok(())
    }

    fn read_case(&self, path: &Path) -> io::Result<Vec<u8>> {
        let done = self
            .ops
            .borrow()
            .rsplit('X')
            .next()
            .unwrap_or_default()
            .matches('r')
            .count();
        let expected = self
            .fixture("@stage-reads")
            .unwrap_or_default()
            .split('\n')
            .nth(done);
        let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
        let valid = path.parent() == Some(self.base_dir().as_path()) && expected == Some(name);
        self.stage('r', valid)?;
        match self.fixture(&format!("@source/{name}")) {
            Some(text) => Ok(text.as_bytes().to_vec()),
            None => Err(io::ErrorKind::NotFound.into()),
        }
    }

    fn write_case(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let dir = self.synthetic().1.join("base");
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_owned();
        let valid = path.parent() == Some(dir.as_path())
            && self.scratch.borrow().as_ref().is_some_and(|map| {
                map.contains_key(&name)
                    || self
                        .fixture(&format!("@source/{name}"))
                        .is_none_or(|text| text.as_bytes() == bytes)
            });
        self.stage('w', valid)?;
        if let Some(map) = self.scratch.borrow_mut().as_mut() {
            map.insert(name, bytes.to_vec());
        }
        Ok(())
    }

    fn program(&self, path: &Path) -> io::Result<PathBuf> {
        let valid = path.starts_with(self.synthetic().0);
        self.stage('P', valid)?;
        Ok(path.to_path_buf())
    }
}

fn fake(text: &str) -> String {
    if cfg!(windows) {
        text.strip_prefix("C:").unwrap_or(text).replace('\\', "/")
    } else {
        text.to_owned()
    }
}

fn root() -> PathBuf {
    PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" })
}

fn decode(value: &str) -> Result<Vec<u8>, &'static str> {
    let mut bytes = value.bytes();
    let mut result = Vec::new();
    while let Some(byte) = bytes.next() {
        result.push(if byte == b'\\' {
            match bytes.next() {
                Some(b'n') => b'\n',
                Some(b'r') => b'\r',
                Some(b'\\') => b'\\',
                _ => return Err("invalid escape"),
            }
        } else {
            byte
        });
    }
    Ok(result)
}

fn take_record<'a>(bytes: &mut &'a [u8]) -> &'a [u8] {
    let whole = *bytes;
    let end = whole
        .iter()
        .position(|b| *b == b':')
        .and_then(|first| {
            let second = first + 1 + whole[first + 1..].iter().position(|b| *b == b':')?;
            let length = whole[..first].rsplit(|b| *b == b' ').next()?;
            let length: usize = std::str::from_utf8(length).ok()?.parse().ok()?;
            let start = (second + 1).checked_add(length)?;
            let lf = whole.get(start..)?.iter().position(|b| *b == b'\n')?;
            Some(start + lf + 1)
        })
        .unwrap_or(whole.len());
    let (record, rest) = whole.split_at(end);
    *bytes = rest;
    record
}

fn record_diff(mut want: &[u8], mut got: &[u8]) -> String {
    loop {
        let (a, b) = (take_record(&mut want), take_record(&mut got));
        if a != b || a.is_empty() {
            return format!(
                "journal record expected \"{}\" actual \"{}\"",
                a.escape_ascii(),
                b.escape_ascii()
            );
        }
    }
}

fn field<'a>(line: Option<&'a str>, key: &'static str) -> Result<&'a str, &'static str> {
    let rest = line.and_then(|line| line.strip_prefix(key)).ok_or(key)?;
    if rest.is_empty() {
        Ok("")
    } else {
        rest.strip_prefix(' ').ok_or("missing space after colon")
    }
}

fn parse(id: String, text: &str) -> Result<Case, &'static str> {
    let mut lines = text.lines().peekable();
    let raw = field(lines.next(), "args:")?;
    let mut args = Vec::new();
    if !raw.is_empty() {
        for arg in raw.split(' ') {
            if arg.is_empty() {
                return Err("empty argument");
            }
            args.push(arg.to_owned());
        }
    }
    let mut files = Vec::new();
    while lines.peek().is_some_and(|line| line.starts_with("file:")) {
        let raw = field(lines.next(), "file:")?;
        let (name, content) = raw.split_once('=').ok_or("invalid file")?;
        if name.is_empty() || name.contains(' ') || files.iter().any(|(old, _)| old == name) {
            return Err("invalid file name");
        }
        let content = String::from_utf8(decode(content)?).map_err(|_| "invalid file text")?;
        files.push((name.to_owned(), content));
    }
    let exit = field(lines.next(), "exit:")?;
    if !exit.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid exit code");
    }
    let code = exit.parse().map_err(|_| "invalid exit code")?;
    let stdout = decode(field(lines.next(), "stdout:")?)?;
    let stderr = decode(field(lines.next(), "stderr:")?)?;
    if lines.next().is_some() {
        return Err("extra line");
    }
    if let Some((_, mode)) = files.iter().find(|(name, _)| name == "@real") {
        let known = matches!(
            (id.as_str(), mode.as_str()),
            ("real-port-missing", "missing") | ("real-port-reply", "reply")
        );
        if !known || !args.iter().map(String::as_str).eq(REAL_ARGS) {
            return Err("invalid real port case");
        }
    }
    Ok(Case {
        id,
        args,
        files,
        code,
        stdout,
        stderr,
        micros: 0,
        difference: None,
        data: RefCell::default(),
        ops: RefCell::default(),
        following_up: false,
        trial_run: Cell::new(0),
        scratch: RefCell::default(),
        live: RefCell::default(),
    })
}

fn load(dir: &Path) -> Result<Vec<Case>, String> {
    let error = |e| format!("{}: {e}", dir.display());
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir).map_err(error)? {
        let path = entry.map_err(error)?.path();
        if path.extension().is_some_and(|ext| ext == "case") {
            paths.push(path);
        }
    }
    paths.sort_unstable();
    let mut cases = Vec::new();
    for path in paths {
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("{}: invalid id", path.display()))?;
        let text = fs::read_to_string(&path).map_err(|_| format!("unreadable case {id}"))?;
        cases.push(parse(id.to_owned(), &text).map_err(|_| format!("unreadable case {id}"))?);
    }
    Ok(cases)
}

impl Case {
    fn fixture(&self, path: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, content)| content.as_str())
    }

    fn disk_overlay(&self, overlay: &str) -> BTreeMap<String, Vec<u8>> {
        let mut map = BTreeMap::new();
        for prefix in ["@disk/", overlay] {
            for (name, _) in &self.files {
                if let Some(path) = name.strip_prefix(prefix) {
                    map.insert(path.to_owned(), self.stream(name));
                }
            }
        }
        map
    }

    fn synthetic(&self) -> (PathBuf, PathBuf) {
        let project = root().join("project space");
        let scratch = root().join("journal home").join(format!(
            ".z3-{}-{}.cases",
            z3::Files::project_key(self),
            self.trial_run.get()
        ));
        (project, scratch)
    }

    fn stage_root(&self) -> &str {
        self.fixture("@stage-root").unwrap_or("cases")
    }

    fn base_dir(&self) -> PathBuf {
        self.synthetic().0.join(self.stage_root()).join("base")
    }

    fn stage(&self, mark: char, valid: bool) -> io::Result<()> {
        self.ops.borrow_mut().push(mark);
        if !valid {
            self.ops.borrow_mut().push('!');
            return Err(io::ErrorKind::InvalidData.into());
        }
        let trace = self.ops.borrow().to_string();
        if self.fixture("@stage-fault") == Some(trace.as_str()) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }

    fn gate_commands(
        &self,
        phase: &str,
        prepared: &str,
        changes: &[(&str, &str, &str)],
    ) -> Result<String, String> {
        match phase {
            "prepare" => {
                let text = z3::Files::read_writer(self, "z3-gate.txt")
                    .map_err(|_| "cannot read z3-gate.txt".to_owned())?;
                z3::validate_gate_commands(&text)?;
                Ok(text)
            }
            "check" => z3::run_gate_commands(self, prepared, changes),
            _ => Ok(String::new()),
        }
    }

    fn gate_command_start(
        &self,
        program: &OsStr,
        args: &[&OsStr],
    ) -> io::Result<z3::ProcessOutput> {
        let n = self
            .ops
            .borrow()
            .rsplit('t')
            .next()
            .unwrap_or_default()
            .matches('S')
            .count()
            + 1;
        let actual: Vec<&OsStr> = std::iter::once(program)
            .chain(args.iter().copied())
            .collect();
        let same = self
            .fixture(&format!("@gate-wire-{n}"))
            .is_some_and(|wire| wire.split('\n').map(OsStr::new).eq(actual.iter().copied()));
        if !same {
            self.ops.borrow_mut().push('!');
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.ops.borrow_mut().push('S');
        let code_name = format!("@gate-code-{n}");
        let code = self.fixture(&code_name);
        if code == Some("start-error") {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(z3::ProcessOutput {
            code: code.and_then(|s| s.parse().ok()),
            stdout: self.stream(&format!("@gate-out-{n}")),
            stderr: self.stream(&format!("@gate-err-{n}")),
        })
    }

    fn staged(&self) -> io::Result<z3::ProcessOutput> {
        let count = self
            .files
            .iter()
            .filter(|(name, _)| name.starts_with("@scratch/"))
            .count();
        let exact = self.scratch.borrow().as_ref().is_some_and(|map| {
            count == map.len()
                && map.iter().all(|(name, bytes)| {
                    self.fixture(&format!("@scratch/{name}"))
                        .is_some_and(|text| text.as_bytes() == bytes.as_slice())
                })
        });
        if !exact {
            self.ops.borrow_mut().push('!');
        }
        if let Some(map) = self.scratch.borrow().as_ref() {
            for (name, bytes) in map {
                let id = name
                    .strip_suffix(".case")
                    .unwrap_or(name.as_str())
                    .to_owned();
                let text = String::from_utf8(bytes.clone());
                if !text.is_ok_and(|text| parse(id.clone(), &text).is_ok()) {
                    return Ok(z3::ProcessOutput {
                        code: Some(2),
                        stdout: Vec::new(),
                        stderr: format!("unreadable case {id}\n").into_bytes(),
                    });
                }
            }
        }
        if self.fixture("@process") == Some("start-error") {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(z3::ProcessOutput {
            code: self.fixture("@process").and_then(|s| s.parse().ok()),
            stdout: self.stream("@out"),
            stderr: self.stream("@err"),
        })
    }

    fn declared_trial(&self, declared: &str, answer: &str) -> io::Result<Result<(), String>> {
        let invalid = || -> io::Result<Result<(), String>> {
            self.ops.borrow_mut().push('!');
            Err(io::ErrorKind::InvalidData.into())
        };
        let input = match z3::read_trial_inputs(self, answer) {
            Ok(input) => input,
            Err(reason) => return Ok(Err(reason)),
        };
        let Some((root, ids)) = declared.split_once('\n') else {
            return invalid();
        };
        let mut want = String::new();
        for (path, body) in &input.cases {
            want.push_str(path);
            want.push('\n');
            want.push_str(body);
        }
        if root != input.root.as_str() || self.fixture("@trial-bodies") != Some(want.as_str()) {
            return invalid();
        }
        self.ops.borrow_mut().push('T');
        let landed: Vec<&str> = ids.split(' ').filter(|id| !id.is_empty()).collect();
        let argv = input.argv(OsStr::new("trial-folder"));
        let started = z3::Process::start(self, OsStr::new(input.program.as_str()), &argv);
        Ok(z3::trial_verdict(&input.cases, &landed, started))
    }

    fn stream(&self, name: &str) -> Vec<u8> {
        match self.fixture(name) {
            None => Vec::new(),
            Some("!utf8") => vec![255],
            Some("!utf8-crlf") => vec![255, 13, 10],
            Some(text) => text.as_bytes().to_vec(),
        }
    }

    fn port(&self, args: &[&OsStr]) -> io::Result<z3::ProcessOutput> {
        let expected = port_args(
            Path::new("project space"),
            Path::new("home space"),
            "local",
            true,
        );
        let first = self.ops.borrow().matches('S').count() == 1;
        if !first
            || !args
                .iter()
                .copied()
                .eq(expected.iter().map(OsString::as_os_str))
        {
            self.ops.borrow_mut().push('!');
            return Err(io::ErrorKind::InvalidData.into());
        }
        let exe = std::env::current_exe()?;
        let mut prefixed = vec![OsStr::new("--z3-port-check")];
        prefixed.extend_from_slice(args);
        let actual = z3::Process::start(
            &RealProcess {
                cwd: None,
                temp: None,
            },
            exe.as_os_str(),
            &prefixed,
        )?;
        let code = self.fixture("@process").and_then(|s| s.parse::<i32>().ok());
        if actual.code != code
            || actual.stdout != self.stream("@out")
            || actual.stderr != self.stream("@port-err")
        {
            self.ops.borrow_mut().push('!');
        }
        Ok(actual)
    }

    fn check_inputs(
        &self,
        expected_key: &str,
        key: &str,
        request: &str,
    ) -> Result<Option<String>, String> {
        let home = (!expected_key.is_empty()).then(|| Path::new("home space"));
        let prompt = home.map(|h| h.join(format!(".{expected_key}.prompt")));
        let role = home.map(|h| h.join(format!("{expected_key}.json")));
        let planner = key.ends_with(":plan");
        let role_text: &str = if key.ends_with(":write") {
            EXPECTED_WRITER_ROLE
        } else if planner {
            EXPECTED_PLAN_ROLE
        } else {
            EXPECTED_ROLE
        };
        let (prompt, role) = (prompt.as_deref(), role.as_deref());
        let wire = self.fixture("@wire").is_some();
        let fault = self.fixture("@input-fault").unwrap_or_default();
        let absent = self.fixture("@absent").unwrap_or_default();
        let effect = |path: &Path, bytes: Option<&[u8]>| -> io::Result<()> {
            let mark = match bytes {
                Some(data) if Some(path) == prompt && data == request.as_bytes() => 'p',
                Some(data) if Some(path) == role && data == role_text.as_bytes() => 'd',
                None if Some(path) == role => 'D',
                None if Some(path) == prompt => 'P',
                _ => '!',
            };
            self.ops.borrow_mut().push(mark);
            if matches!(mark, 'D' | 'P') && absent.contains(mark) {
                return Err(io::ErrorKind::NotFound.into());
            }
            if mark == '!' || fault.contains(mark) || (mark == 'D' && !wire) {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        };
        if !wire {
            z3::gateway_inputs(z3::Files::project_key(self), key, request, home, effect)?;
            return Ok(None);
        }
        let reply = z3::gateway_model(
            self,
            z3::Files::project_key(self),
            key,
            request,
            home,
            Path::new("project space"),
            effect,
        )?;
        Ok(Some(reply))
    }

    fn start_refusal(&self, program: &str) -> Result<String, String> {
        let role = self
            .fixture("@role")
            .map(|_| Path::new("home space/role.json"));
        let deny = self.fixture("@deny-remove").is_some();
        let remove = |path: &Path| -> io::Result<()> {
            let mark = match path.to_str() {
                Some("home space/prompt") => 'P',
                Some("home space/role.json") => 'D',
                _ => '!',
            };
            self.ops.borrow_mut().push(mark);
            if mark == '!' || deny {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        };
        let args = START_ARGS.map(OsStr::new);
        match z3::start_gateway(
            self,
            OsStr::new(program),
            &args,
            Path::new("home space/prompt"),
            role,
            remove,
        ) {
            Ok(_) => {
                self.ops.borrow_mut().push('!');
                Err("model: unexpected start success".to_owned())
            }
            Err(message) => Err(message),
        }
    }

    fn compare(&self, code: Option<i32>, out: &[u8], err: &[u8]) -> Option<String> {
        if code != Some(self.code.into()) {
            let actual = code.map_or_else(|| "none".to_owned(), |n| n.to_string());
            return Some(format!("exit expected {} actual {actual}", self.code));
        }
        for (name, expected, actual) in
            [("stdout", &self.stdout, out), ("stderr", &self.stderr, err)]
        {
            if expected != actual {
                return Some(format!(
                    "{name} expected \"{}\" actual \"{}\"",
                    expected.escape_ascii(),
                    actual.escape_ascii()
                ));
            }
        }
        None
    }

    fn run(&mut self) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        self.following_up = false;
        if (self.fixture("@snapshot").is_some() && self.fixture("@in-place").is_some())
            || self.fixture("@proof").is_some()
        {
            *self.live.borrow_mut() = self.disk_overlay("@disk/");
        }
        *self.data.borrow_mut() = self
            .fixture("@journal")
            .unwrap_or_default()
            .as_bytes()
            .to_vec();
        let stale = self.fixture("@stage").is_some() && self.fixture("@stage-stale").is_some();
        *self.scratch.borrow_mut() =
            stale.then(|| BTreeMap::from([("stale.case".to_owned(), b"stale".to_vec())]));
        let start = Instant::now();
        if self.args.first().map(String::as_str) != Some("start")
            && (self.fixture("@snapshot").is_some() || self.fixture("@proof").is_some())
        {
            let setup = if self.fixture("@proof").is_some() {
                // Fault traces start at the proof, after the initial plan is recorded.
                self.ops.borrow_mut().push('P');
                vec![vec!["plan", "working", "goal"]]
            } else {
                vec![
                    vec!["plan", "working", "goal"],
                    vec!["resume", "last"],
                    vec!["resume", "last"],
                    vec!["resume", "last"],
                ]
            };
            for args in setup {
                let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
                let code = z3::entry(&args, self, &mut Vec::new(), &mut Vec::new());
                if code != 0 || self.ops.borrow().contains('!') {
                    self.micros = start.elapsed().as_micros();
                    self.difference = Some("snapshot setup failed".to_owned());
                    return;
                }
            }
            self.ops.borrow_mut().clear();
        }
        let mut code = z3::entry(&self.args, self, &mut out, &mut err);
        if let Some(then) = self.fixture("@then") {
            if let Some((exit, args)) = then.split_once(':') {
                if exit.parse::<u8>() == Ok(code) {
                    let args: Vec<String> = args.split(' ').map(str::to_owned).collect();
                    self.following_up = true;
                    if (self.fixture("@snapshot").is_some() && self.fixture("@in-place").is_some())
                        || self.fixture("@proof").is_some()
                    {
                        for (name, _) in &self.files {
                            if let Some(path) = name.strip_prefix("@after/") {
                                self.live
                                    .borrow_mut()
                                    .insert(path.to_owned(), self.stream(name));
                            }
                        }
                    }
                    code = z3::entry(&args, self, &mut out, &mut err);
                } else {
                    self.ops.borrow_mut().push('!');
                }
            } else {
                self.ops.borrow_mut().push('!');
            }
        }
        self.micros = start.elapsed().as_micros();
        self.difference = self.compare(Some(code.into()), &out, &err);
        if self.difference.is_none() && self.ops.borrow().contains('!') {
            self.difference = Some("model or follow-up mismatch".to_owned());
        }
        if self.difference.is_none()
            && self.fixture("@stage").is_some()
            && self.scratch.borrow().is_some()
        {
            self.difference = Some("scratch not cleared".to_owned());
        }
        if let Some(want) = self.fixture("@expect") {
            let (ops, bytes) = match want.split_once(':') {
                Some((ops, bytes)) => (ops, bytes.to_owned()),
                None => (
                    want,
                    format!(
                        "{}{}",
                        self.fixture("@journal").unwrap_or_default(),
                        self.fixture("@trial-v").unwrap_or_default()
                    ),
                ),
            };
            let actual_ops = self.ops.borrow().to_string();
            let actual = self.data.borrow().to_vec();
            let mut lines = Vec::new();
            if ops != actual_ops {
                lines.push(format!("trace expected {ops:?} actual {actual_ops:?}"));
            }
            if bytes.as_bytes() != actual.as_slice() {
                if lines.is_empty() {
                    lines.push("journal mismatch".to_owned());
                }
                lines.push(record_diff(bytes.as_bytes(), &actual));
            }
            if !lines.is_empty() {
                self.difference = Some(lines.join("\n"));
            }
        }
        if self.difference.is_none()
            && ((self.fixture("@snapshot").is_some() && self.fixture("@in-place").is_some())
                || self.fixture("@proof").is_some())
            && *self.live.borrow() != self.disk_overlay("@final/")
        {
            self.difference = Some("final disk mismatch".to_owned());
        }
        if self.difference.is_none() {
            if let Some(want) = self.fixture("@snapshot-trace") {
                let got = self.ops.borrow();
                if want != got.as_str() {
                    self.difference =
                        Some(format!("trace expected {want:?} actual {:?}", got.as_str()));
                }
            }
        }
    }
}

fn report(kind: &str, id: &str, micros: u128, difference: &Option<String>) -> usize {
    let status = if difference.is_some() { "failed" } else { "ok" };
    println!("{kind} {id} {status} {micros}");
    if let Some(message) = difference {
        println!("detail {}", message.escape_default());
        return 1;
    }
    0
}

fn missing(case: &Case) -> bool {
    case.fixture("@real") == Some("missing")
}

fn real(
    case: &Case,
    product: &Path,
    root: &Path,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let gateway = match case.fixture("@real") {
        Some("reply") => std::env::current_exe()?,
        Some("missing") => root.join(&case.id).join("missing.exe"),
        _ => return Err("invalid real port case".into()),
    };
    let home = root.join(&case.id);
    let project = home.join("project space");
    fs::create_dir(&home)?;
    fs::create_dir(&project)?;
    fs::write(project.join("q"), case.fixture("q").unwrap_or_default())?;
    let output = Command::new(product)
        .args(REAL_ARGS)
        .current_dir(&project)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("Z3_GATEWAY", &gateway)
        .output()?;
    Ok(case.compare(output.status.code(), &output.stdout, &output.stderr))
}

fn port_args(project: &Path, home: &Path, project_key: &str, shadow: bool) -> Vec<OsString> {
    let [provider, model, effort] = if shadow {
        ["claude", "haiku", "low"]
    } else {
        ["codex", "gpt-6-luna", "high"]
    };
    let internal = format!("z3:{project_key}:1:gather");
    let gateway_key = format!("z3-{project_key}-{}", z3::checksum(internal.as_bytes()));
    let prompt = home.join(format!(".{gateway_key}.prompt"));
    vec![
        "run".into(),
        "--context".into(),
        project.as_os_str().to_owned(),
        "--key".into(),
        gateway_key.into(),
        "--role".into(),
        "text".into(),
        "--provider".into(),
        provider.into(),
        "--model".into(),
        model.into(),
        "--effort".into(),
        effort.into(),
        "--prompt".into(),
        prompt.as_os_str().to_owned(),
        "--answer".into(),
        "--wait-sec".into(),
        "30".into(),
    ]
}

fn port_child(shadow: bool) -> io::Result<u8> {
    let mut args = std::env::args_os().skip(1);
    if shadow {
        let _ = args.next();
    }
    let args: Vec<OsString> = args.collect();
    let (project, home, project_key) = if shadow {
        (
            PathBuf::from("project space"),
            PathBuf::from("home space"),
            "local".to_owned(),
        )
    } else {
        let project = std::env::current_dir()?;
        let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
        let key = z3::checksum(project.as_os_str().as_encoded_bytes()).to_string();
        (project, home, key)
    };
    if args != port_args(&project, &home, &project_key, shadow) {
        return Ok(99);
    }
    io::stdout().write_all(b"z3 port: stdout marker\n")?;
    io::stderr().write_all(b"z3 port: stderr marker\n")?;
    Ok(1)
}

fn process_case(case: &Case, product: &Path, home: &Path) -> io::Result<Option<String>> {
    let project = home.join("project space");
    fs::create_dir(home)?;
    fs::create_dir(&project)?;
    for (name, text) in &case.files {
        if name.is_empty()
            || !Path::new(name)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = match name.as_str() {
            "z3-cases.txt" => "config/cases.txt",
            "z3-write.txt" => "config/write.txt",
            "z3-gate.txt" => "config/gate.txt",
            other => other,
        };
        let target = project.join(path);
        fs::create_dir_all(target.parent().unwrap())?;
        fs::write(target, text)?;
    }
    let mut command = Command::new(product);
    command
        .env_clear()
        .current_dir(&project)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("Z3_GATEWAY", home.join("missing"))
        .env("PATH", "");
    if let Some(system) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system);
    }
    let output = command.args(&case.args).output()?;
    Ok(case.compare(output.status.code(), &output.stdout, &output.stderr))
}

fn run() -> Result<u8, String> {
    let begin = Instant::now();
    let mut args = std::env::args_os().skip(1);
    let usage = "usage: z3-cases <cases-dir> <product-file> [--process]";
    let (Some(dir), Some(product)) = (args.next(), args.next()) else {
        return Err(usage.into());
    };
    let full = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--process" => true,
        _ => return Err(usage.into()),
    };
    let product = std::path::absolute(&product).map_err(|e| e.to_string())?;
    let base = Path::new(&dir).join("base");
    let mut cases = load(&base)?;
    if cases.is_empty() {
        eprintln!("{}: no case files", base.display());
        return Ok(1);
    }
    let root = std::env::temp_dir().join(format!("z3-cases-{}", std::process::id()));
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    if process::overlaps(&root, &cwd) {
        return Err("unsafe smoke directory".to_owned());
    }
    let chunk = cases.len().div_ceil(6);
    std::thread::scope(|scope| {
        for group in cases.chunks_mut(chunk) {
            scope.spawn(move || {
                for case in group {
                    if !missing(case) {
                        case.run();
                    }
                }
            });
        }
    });
    let mut failed = 0;
    for case in cases.iter().filter(|case| !missing(case)) {
        failed += report("case", &case.id, case.micros, &case.difference);
    }
    let Some(help) = cases.iter().find(|case| case.id == "help") else {
        eprintln!("{}: missing help.case", base.display());
        return Ok(1);
    };
    let start = Instant::now();
    let output = Command::new(&product).arg("--help").output();
    let micros = start.elapsed().as_micros();
    let difference = match output {
        Ok(output) => help.compare(output.status.code(), &output.stdout, &output.stderr),
        Err(e) => Some(format!(
            "exit expected {} actual start error: {e}",
            help.code
        )),
    };
    let mut starts = 1;
    failed += report("start", "help", micros, &difference);
    fs::create_dir(&root).map_err(|e| e.to_string())?;
    for case in cases.iter().filter(|case| case.fixture("@real").is_some()) {
        let began = Instant::now();
        starts += 1;
        let difference = real(case, &product, &root).unwrap_or_else(|e| Some(e.to_string()));
        let micros = began.elapsed().as_micros();
        failed += report("start", &case.id, micros, &difference);
    }
    if full {
        for (i, case) in cases
            .iter()
            .enumerate()
            .filter(|(_, c)| c.id != "help" && c.files.iter().all(|(p, _)| !p.starts_with('@')))
        {
            let began = Instant::now();
            let difference = match process_case(case, &product, &root.join(format!("cli-{i}"))) {
                Ok(result) => {
                    starts += 1;
                    result
                }
                Err(e) => Some(e.to_string()),
            };
            failed += report("start", &case.id, began.elapsed().as_micros(), &difference);
        }
    }
    fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
    println!(
        "{{\"cases\":{},\"failed\":{failed},\"starts\":{starts},\"elapsed_us\":{}}}",
        cases.len(),
        begin.elapsed().as_micros()
    );
    Ok(u8::from(failed != 0))
}

fn main() -> ExitCode {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let child = match argv.get(1) {
        Some(arg) if arg == "--z3-port-check" => Some(true),
        Some(arg) if arg == "run" && argv.len() != 3 => Some(false),
        _ => None,
    };
    if let Some(shadow) = child {
        return ExitCode::from(port_child(shadow).unwrap_or(99));
    }
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

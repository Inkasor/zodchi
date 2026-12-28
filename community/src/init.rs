//! What the files of a project prove about the ways to check its edits.
//!
//! Only texts are read. A command is offered when a file proves it, and a doubtful one is left
//! out: a missed check costs less than a command that starts a server or changes files.

use serde_json::{Map, Value};

/// What a command checks; the order is the order of the result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The project builds.
    Build,
    /// The types fit.
    Types,
    /// Obvious faults.
    Lint,
    /// The layout of the code.
    Format,
    /// Tests.
    Test,
    /// The page in a browser.
    Browser,
}

impl Kind {
    /// The short word for the name of a check.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Kind::Build => "build",
            Kind::Types => "types",
            Kind::Lint => "lint",
            Kind::Format => "format",
            Kind::Test => "test",
            Kind::Browser => "browser",
        }
    }

    fn says(self) -> &'static str {
        match self {
            Kind::Build => "The project builds",
            Kind::Types => "The types fit together",
            Kind::Lint => "The code has no obvious faults",
            Kind::Format => "The code is laid out in one style",
            Kind::Test => "The tests pass",
            Kind::Browser => "The page opens in a browser",
        }
    }
}

/// A command that a file of the project proves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// What it checks.
    pub kind: Kind,
    /// The command as a person reads it.
    pub name: String,
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// Where to run it; empty for the top of the project.
    pub folder: String,
    /// The actual file, separate from its human-readable label.
    pub definition: String,
    /// The file and the key that prove it.
    pub source: String,
    /// One plain sentence.
    pub says: &'static str,
}

/// A manifest that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broken {
    /// The path of the manifest.
    pub path: String,
    /// Why it could not be read.
    pub reason: String,
}

/// What the files of a project show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Survey {
    /// Each language with the number of its files.
    pub languages: Vec<(&'static str, usize)>,
    /// The commands, by folder, kind and name.
    pub found: Vec<Check>,
    /// What nothing checks.
    pub missing: Vec<&'static str>,
    /// The manifests that could not be read.
    pub broken: Vec<Broken>,
    /// The linters that would fit the languages for which nothing finds obvious faults.
    pub linters: Vec<&'static Linter>,
}

/// A ready linter that init can recommend and finds again once it is set up.
#[derive(Debug, PartialEq, Eq)]
pub struct Linter {
    family: &'static str,
    /// Its name, which is also that of its program.
    pub name: &'static str,
    /// How to add it to the project, so that init offers it.
    pub install: &'static str,
}

const LINTERS: &[Linter] = &[
    Linter {
        family: "js",
        name: "eslint",
        install: "npm install --save-dev eslint @eslint/js, then an eslint.config.js with the recommended rules and the globals of the project; turn off what the code breaks today, so that only new slips fail",
    },
    Linter {
        family: "python",
        name: "ruff",
        install: "pip install ruff, then in pyproject.toml a section [tool.ruff.lint] with select = [\"E9\", \"F63\", \"F7\", \"F82\"]: only real errors, so that the code passes today",
    },
    Linter {
        family: "1c",
        name: "bsl-analyzer",
        install: "its page https://github.com/itrous/bsl-analyzer has the commands for Windows, Mac and Linux",
    },
];

const TYPED: &[Kind] = &[Kind::Build, Kind::Types, Kind::Lint, Kind::Test];
const PLAIN: &[Kind] = &[Kind::Lint, Kind::Test];

/// Name, extensions, family of tools and the kinds that make sense.
const LANGUAGES: &[(&str, &str, &str, &[Kind])] = &[
    ("JavaScript", "js jsx mjs cjs", "js", PLAIN),
    ("TypeScript", "ts tsx mts cts", "js", TYPED),
    ("Rust", "rs", "rust", TYPED),
    (
        "Python",
        "py",
        "python",
        &[Kind::Types, Kind::Lint, Kind::Test],
    ),
    ("C#", "cs", "dotnet", TYPED),
    ("Java", "java", "java", TYPED),
    ("Kotlin", "kt kts", "java", TYPED),
    ("Go", "go", "go", TYPED),
    ("C and C++", "c h cpp cc cxx hpp hh hxx", "c", TYPED),
    ("PHP", "php", "php", PLAIN),
    ("Ruby", "rb", "ruby", PLAIN),
    ("1C", "bsl os", "1c", PLAIN),
    ("HTML", "html htm", "web", &[Kind::Browser]),
];

/// Folders of other people's code and of build results.
const VENDORED: &str = "node_modules vendor target .venv venv";

const SCRIPTS: &[(&str, Kind)] = &[
    ("build", Kind::Build),
    ("typecheck", Kind::Types),
    ("lint", Kind::Lint),
    ("check", Kind::Lint),
    ("format:check", Kind::Format),
    ("test", Kind::Test),
];

/// Words and parts of words that serve, watch, send out, start or remove something.
const BANNED: &str = "serve server serves start watch watchall deploy publish release dev \
    preview nodemon electron push upload concurrently npm-run-all run-s run-p gh-pages rm git";

/// Beginnings of flags that keep running or change files.
const FLAGS: &[&str] = &[
    "--fix", "--write", "--watch", "--apply", "--update", "--open",
];

/// Programs that are harmless only with one of these words.
const MODES: &[(&str, &str)] = &[
    ("vite", "build"),
    ("vitest", "run --run"),
    ("parcel", "build"),
    ("next", "build lint"),
    ("astro", "build check"),
    ("nuxt", "build typecheck"),
    ("ng", "build lint"),
    ("karma", "--single-run"),
    ("fmt", "--check"),
    ("format", "--check --verify-no-changes"),
    ("black", "--check"),
];

/// A tool of `package.json` that can be run without a script.
struct Tool {
    package: &'static str,
    command: &'static str,
    kind: Kind,
    key: &'static str,
    configs: &'static str,
    /// A configuration with this text makes the command check nothing.
    veto: &'static str,
}

const TOOLS: &[Tool] = &[
    Tool {
        package: "typescript",
        command: "tsc --noEmit",
        kind: Kind::Types,
        key: "",
        configs: "tsconfig.json",
        veto: "\"references\"",
    },
    Tool {
        package: "eslint",
        command: "eslint .",
        kind: Kind::Lint,
        key: "eslintConfig",
        configs: "eslint.config.js eslint.config.mjs eslint.config.cjs eslint.config.ts \
            .eslintrc .eslintrc.js .eslintrc.cjs .eslintrc.json .eslintrc.yml .eslintrc.yaml",
        veto: "",
    },
    Tool {
        package: "prettier",
        command: "prettier --check .",
        kind: Kind::Format,
        key: "prettier",
        configs: ".prettierrc .prettierrc.json .prettierrc.yml .prettierrc.yaml .prettierrc.js \
            .prettierrc.cjs .prettierrc.mjs .prettierrc.toml prettier.config.js \
            prettier.config.cjs prettier.config.mjs",
        veto: "",
    },
    Tool {
        package: "@biomejs/biome",
        command: "biome check",
        kind: Kind::Lint,
        key: "",
        configs: "biome.json biome.jsonc",
        veto: "",
    },
];

const BROWSERS: &[&str] = &["playwright", "playwright-core", "puppeteer"];

const CARGO: &[(Kind, &str)] = &[
    (Kind::Build, "cargo build"),
    (Kind::Lint, "cargo clippy"),
    (Kind::Format, "cargo fmt --check"),
    (Kind::Test, "cargo test"),
];

/// Name, command, kind and the sections that configure it.
const PYTHON: &[(&str, &str, Kind, &str)] = &[
    ("ruff", "ruff check --no-fix", Kind::Lint, "tool.ruff ruff"),
    ("mypy", "mypy .", Kind::Types, "tool.mypy mypy"),
    ("pyright", "pyright .", Kind::Types, "tool.pyright"),
    ("pylint", "pylint .", Kind::Lint, "tool.pylint pylint"),
    ("pytest", "pytest", Kind::Test, "tool.pytest tool:pytest"),
];

#[derive(Default)]
struct Report {
    found: Vec<Check>,
    broken: Vec<Broken>,
    covered: Vec<(&'static str, Kind)>,
}

impl Report {
    fn add(&mut self, family: &'static str, check: Check) {
        self.covered.push((family, check.kind));
        self.found.push(check);
    }

    fn fail(&mut self, path: &str, reason: &str) {
        self.broken.push(Broken {
            path: path.to_owned(),
            reason: reason.to_owned(),
        });
    }

    fn covers(&self, family: &str, kind: Kind) -> bool {
        let compiled = kind == Kind::Types && listed("rust dotnet", family);
        self.covered.iter().any(|&(by, what)| {
            let same = by == family && (what == kind || compiled && what == Kind::Build);
            same || kind == Kind::Browser && what == kind
        })
    }
}

fn check(kind: Kind, argv: &[&str], folder: &str, definition: &str, source: String) -> Check {
    Check {
        kind,
        name: argv.join(" "),
        argv: argv.iter().map(|&word| word.to_owned()).collect(),
        folder: folder.to_owned(),
        definition: definition.to_owned(),
        source,
        says: kind.says(),
    }
}

fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|item| item == word)
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn base(path: &str) -> &str {
    path.rsplit_once(['/', '\\']).map_or(path, |(_, name)| name)
}

fn extension(path: &str) -> String {
    let end = base(path).rsplit_once('.').map_or("", |(_, end)| end);
    end.to_ascii_lowercase()
}

fn under(inner: &str, top: &str) -> bool {
    let rest = inner.strip_prefix(top);
    top.is_empty() || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    let apart = |c: char| c.is_whitespace() || "&|;()<>\"'=".contains(c);
    text.split(apart).filter(|word| !word.is_empty())
}

fn banned(word: &str) -> bool {
    let mut parts = word.split(|c: char| !c.is_ascii_alphanumeric());
    listed(BANNED, word) || parts.any(|part| listed(BANNED, part))
}

fn harmless(command: &str) -> bool {
    let all: Vec<String> = words(command).map(str::to_ascii_lowercase).collect();
    let flag =
        |word: &str| listed("-w -u", word) || FLAGS.iter().any(|start| word.starts_with(start));
    let modeless = MODES.iter().any(|&(program, modes)| {
        all.iter().any(|word| base(word) == program) && !all.iter().any(|w| listed(modes, w))
    });
    !modeless && !all.iter().any(|word| banned(word) || flag(word))
}

/// Filter common unsuitable scripts and hooks. This is not a trust decision.
fn safe(scripts: &Map<String, Value>, name: &str, seen: &mut Vec<String>) -> bool {
    let keys = [format!("pre{name}"), name.to_owned(), format!("post{name}")];
    keys.into_iter().all(|key| {
        let Some(value) = scripts.get(&key) else {
            return true;
        };
        if seen.contains(&key) {
            return true;
        }
        seen.push(key);
        value.as_str().is_some_and(|text| {
            !text.contains("no test specified")
                && text.split(['&', '|', ';', '\n']).all(harmless)
                && words(text).all(|word| !scripts.contains_key(word) || safe(scripts, word, seen))
        })
    })
}

/// Whether the text of a script, or of a script that it calls, starts a browser: by a runner
/// or by a file that imports a library of browsers.
fn opens(files: &[(&str, &str)], here: &str, all: &Map<String, Value>, name: &str) -> bool {
    let mut seen: Vec<&str> = Vec::new();
    let mut pending = vec![name];
    while let Some(script) = pending.pop() {
        if seen.contains(&script) {
            continue;
        }
        seen.push(script);
        // npm runs these hooks even though they are not named in argv.
        let keys = [
            format!("pre{script}"),
            script.to_owned(),
            format!("post{script}"),
        ];
        for text in keys.iter().filter_map(|key| all.get(key)?.as_str()) {
            // Keep individual tokens (including tool names inside commands),
            // but also inspect whole quoted paths and nested script names.
            let quoted = crate::scripts::words(text);
            let joined = quoted
                .iter()
                .map(String::as_str)
                .filter(|word| word.contains(char::is_whitespace));
            for word in words(text).chain(joined) {
                let normalized = word.replace('\\', "/");
                let local = normalized.trim_start_matches("./");
                let file = files.iter().find(|file| {
                    let rest = file.0.strip_prefix(here).unwrap_or(file.0);
                    under(file.0, here) && rest.trim_start_matches('/') == local
                });
                let library = file.is_some_and(|file| {
                    let mut lines = file.1.lines();
                    lines.any(|line| BROWSERS.iter().any(|name| imports(line, name)))
                });
                if library || listed("playwright cypress wdio testcafe puppeteer", base(word)) {
                    return true;
                }
                if let Some((key, _)) = all.get_key_value(word) {
                    pending.push(key.as_str());
                }
            }
        }
    }
    false
}

/// Offers the scripts of one manifest and returns the texts of those offered.
fn scripts<'a>(
    files: &[(&str, &str)],
    (path, manifest): (&str, &'a Map<String, Value>),
    report: &mut Report,
) -> Vec<&'a str> {
    let mut offered = Vec::new();
    let Some(all) = manifest.get("scripts").and_then(Value::as_object) else {
        return offered;
    };
    for &(name, kind) in SCRIPTS {
        let Some(text) = all.get(name).and_then(Value::as_str) else {
            continue;
        };
        if safe(all, name, &mut Vec::new()) {
            // A script that opens a browser is one more check of the page, whatever its name.
            let kind = if opens(files, folder(path), all, name) {
                Kind::Browser
            } else {
                kind
            };
            let source = format!("{path}: scripts.{name}");
            let argv = ["npm", "run", name];
            report.add("js", check(kind, &argv, folder(path), path, source));
            offered.push(text);
        }
    }
    offered
}

fn tools(
    files: &[(&str, &str)],
    (path, manifest): (&str, &Map<String, Value>),
    offered: &[&str],
    report: &mut Report,
) {
    let here = folder(path);
    for tool in TOOLS {
        let program = tool.command.split(' ').next().unwrap_or(tool.command);
        if offered
            .iter()
            .any(|text| words(text).any(|w| base(w) == program))
        {
            report.covered.push(("js", tool.kind));
            continue;
        }
        let section = ["dependencies", "devDependencies"]
            .into_iter()
            .find(|&section| {
                let all = manifest.get(section);
                all.and_then(|all| all.get(tool.package)).is_some()
            });
        let configured = manifest.contains_key(tool.key)
            || files.iter().any(|&(other, text)| {
                let vetoed = !tool.veto.is_empty() && text.contains(tool.veto);
                folder(other) == here && listed(tool.configs, base(other)) && !vetoed
            });
        if let Some(section) = section.filter(|_| configured) {
            let mut argv = vec!["npx", "--no-install"];
            argv.extend(tool.command.split(' '));
            let source = format!("{path}: {section}.{}", tool.package);
            report.add("js", check(tool.kind, &argv, here, path, source));
        }
    }
}

fn node(files: &[(&str, &str)], report: &mut Report) {
    for &(path, text) in files.iter().filter(|file| base(file.0) == "package.json") {
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(manifest)) => {
                let offered = scripts(files, (path, &manifest), report);
                tools(files, (path, &manifest), &offered, report);
            }
            Ok(_) => report.fail(path, "the top value is not an object"),
            Err(error) => report.fail(path, &error.to_string()),
        }
    }
}

fn quoted(line: &str, name: &str) -> bool {
    ['\'', '"']
        .iter()
        .any(|quote| line.contains(&format!("{quote}{name}{quote}")))
}

fn imports(line: &str, name: &str) -> bool {
    let line = line.trim_start();
    let comment = line.starts_with("//") || line.starts_with('*');
    let call = line.starts_with("import ")
        || line.starts_with("} from ")
        || line.contains("require(")
        || line.contains("import(");
    !comment && call && quoted(line, name)
}

/// Whether a script can be run by itself: not a module, not a server, not a risky name.
fn runnable(path: &str, text: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let mut parts = lower.split(|c: char| !c.is_ascii_alphanumeric());
    let risky = parts.any(|part| part == "config" || listed(BANNED, part));
    let module = text
        .lines()
        .any(|line| line.starts_with("export ") || line.contains("module.exports"));
    let framework = ["express", "koa", "fastify"]
        .iter()
        .any(|name| text.lines().any(|line| imports(line, name)));
    let listens = text.contains(".listen(") && !text.contains("server.close(");
    !(risky || module || framework || listens)
}

fn browser(files: &[(&str, &str)], report: &mut Report) {
    for &(path, text) in files {
        let library = BROWSERS
            .iter()
            .find(|name| text.lines().any(|line| imports(line, name)));
        let script = listed("js mjs cjs", &extension(path)) && runnable(path, text);
        let Some(library) = library.filter(|_| script) else {
            continue;
        };
        let home = files
            .iter()
            .filter(|file| base(file.0) == "package.json")
            .map(|file| folder(file.0))
            .filter(|top| under(folder(path), top))
            .max_by_key(|top| top.len())
            .unwrap_or("");
        let rest = path.strip_prefix(home).unwrap_or(path);
        let local = rest.trim_start_matches('/');
        if !local.starts_with('-') {
            let source = format!("{path}: import {library}");
            report.add(
                "js",
                check(Kind::Browser, &["node", local], home, path, source),
            );
        }
    }
}

/// Each line of a TOML or INI text with the name of its section.
fn sections(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut section = "";
    text.lines().filter_map(move |line| {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with(';') {
            return None;
        }
        if let Some((name, after)) = line.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let after = after.trim_start_matches(']').trim();
            if after.is_empty() || after.starts_with('#') {
                section = name.trim_start_matches('[').trim();
            }
        }
        Some((section, line))
    })
}

fn within(section: &str, name: &str) -> bool {
    let rest = section.strip_prefix(name);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '-']))
}

fn cargo(files: &[(&str, &str)], report: &mut Report) {
    let manifests = || files.iter().filter(|file| base(file.0) == "Cargo.toml");
    let has = |text: &str, name: &str| sections(text).any(|(section, _)| within(section, name));
    let workspaces: Vec<&str> = manifests()
        .filter(|file| has(file.1, "workspace"))
        .map(|file| folder(file.0))
        .collect();
    for &(path, text) in manifests() {
        let workspace = has(text, "workspace");
        if !workspace && !has(text, "package") {
            report.fail(path, "there is no [package] or [workspace] section");
            continue;
        }
        let here = folder(path);
        if workspaces
            .iter()
            .any(|&top| top != here && under(here, top))
        {
            continue;
        }
        let section = if workspace { "workspace" } else { "package" };
        for &(kind, command) in CARGO {
            let argv: Vec<&str> = command.split(' ').collect();
            let source = format!("{path}: [{section}]");
            report.add("rust", check(kind, &argv, here, path, source));
        }
    }
}

fn requirement(text: &str) -> &str {
    let end = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    text.trim().split(end).next().unwrap_or("")
}

fn required((section, key): (&str, &str), line: &str, tool: &str) -> bool {
    let options = (section == "options" && matches!(key, "install_requires" | "tests_require"))
        || section == "options.extras_require";
    let list = matches!(
        section,
        "project.optional-dependencies" | "dependency-groups"
    ) || section == "project" && key == "dependencies";
    let mut names = line.split(['"', '\'']).skip(1).step_by(2);
    let named = list && names.any(|name| requirement(name) == tool);
    let poetry = (matches!(
        section,
        "tool.poetry.dependencies" | "tool.poetry.dev-dependencies"
    ) || section.starts_with("tool.poetry.group.")
        && section.ends_with(".dependencies"))
        && key == tool;
    let value = line.split_once('=').map(|(_, value)| requirement(value));
    let bare = options && (requirement(line) == tool || value == Some(tool));
    named || poetry || bare
}

/// The place in a Python manifest that configures or requires the tool.
fn proof(file: &str, text: &str, tool: &str, marks: &str) -> Option<String> {
    if file == "requirements.txt" {
        let found = text.lines().any(|line| requirement(line) == tool);
        return found.then(|| tool.to_owned());
    }
    let mut key = "";
    sections(text).find_map(|(section, line)| {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            key = "";
        } else if !line.starts_with(['"', '\'']) {
            if let Some((name, _)) = line.split_once('=') {
                key = name.trim();
            }
        }
        let configured = marks.split_whitespace().any(|mark| {
            section == mark
                || section.strip_prefix(mark).is_some_and(|rest| {
                    rest.starts_with('.') || mark == "mypy" && rest.starts_with('-')
                })
        });
        let found = configured || required((section, key), line, tool);
        found.then(|| format!("[{section}] {tool}"))
    })
}

fn python(files: &[(&str, &str)], report: &mut Report) {
    for &(path, text) in files {
        let file = base(path);
        if !listed("pyproject.toml requirements.txt setup.cfg", file) {
            continue;
        }
        for &(tool, command, kind, marks) in PYTHON {
            if let Some(place) = proof(file, text, tool, marks) {
                let argv: Vec<&str> = command.split(' ').collect();
                let source = format!("{path}: {place}");
                report.add("python", check(kind, &argv, folder(path), path, source));
            }
        }
    }
}

fn dotnet(files: &[(&str, &str)], report: &mut Report) {
    let mut solutions = Vec::new();
    let mut projects = Vec::new();
    for &(path, text) in files {
        let (all, mark) = match extension(path).as_str() {
            "sln" => (&mut solutions, "Microsoft Visual Studio Solution File"),
            "csproj" => (&mut projects, "<Project"),
            _ => continue,
        };
        if text.contains(mark) {
            all.push((path, text));
        } else {
            report.fail(path, &format!("there is no \"{mark}\" in it"));
        }
    }
    let tested = |text: &str| text.contains("Microsoft.NET.Test.Sdk");
    let alone = projects.iter().filter(|project| {
        let here = folder(project.0);
        !solutions.iter().any(|top| under(here, folder(top.0)))
    });
    for &(path, text) in solutions.iter().chain(alone) {
        let here = folder(path);
        let mut inside = projects.iter().filter(|p| under(folder(p.0), here));
        let tests = if extension(path) == "sln" {
            inside.any(|project| tested(project.1))
        } else {
            tested(text)
        };
        let argv = ["dotnet", "build", base(path)];
        report.add(
            "dotnet",
            check(Kind::Build, &argv, here, path, path.to_owned()),
        );
        if tests {
            let argv = ["dotnet", "test", base(path)];
            let source = format!("{path}: Microsoft.NET.Test.Sdk");
            report.add("dotnet", check(Kind::Test, &argv, here, path, source));
        }
    }
}

/// Offer supported analyzers only for matching sources and installed programs.
fn analyzer(files: &[(&str, &str)], installed: &dyn Fn(&str) -> bool, report: &mut Report) {
    let rust = files.iter().find(|file| extension(file.0) == "rs");
    let program = "rust-analyzer";
    if let Some(&(path, _)) =
        rust.filter(|_| installed(program) && crate::lint::rust_analyzer(program, &[]))
    {
        let source = format!("{path}: {program} on this computer");
        let mut diagnostics = check(Kind::Lint, &[program], "", path, source);
        diagnostics.says = "Rust document diagnostics report no errors";
        report.add("rust", diagnostics);
    }

    let Some(&(path, _)) = files.iter().find(|file| crate::lint::module(file.0)) else {
        return;
    };
    if installed("bsl-analyzer") {
        let argv = ["bsl-analyzer", "analyze", "-s", ".", "--format", "jsonl"];
        let source = format!("{path}: bsl-analyzer on this computer");
        report.add("1c", check(Kind::Lint, &argv, "", path, source));
    }
}

fn missing(report: &Report, languages: &[(&str, usize)]) -> Vec<&'static str> {
    let asked = [
        Kind::Build,
        Kind::Types,
        Kind::Lint,
        Kind::Test,
        Kind::Browser,
    ];
    let unchecked = |kind: &Kind| {
        LANGUAGES.iter().any(|&(name, _, family, kinds)| {
            let present = languages.iter().any(|language| language.0 == name);
            present && kinds.contains(kind) && !report.covers(family, *kind)
        })
    };
    asked
        .into_iter()
        .filter(unchecked)
        .map(Kind::says)
        .collect()
}

/// Looks at the paths (with forward slashes) and texts of a project and says how its edits
/// could be checked. The order of the files does not matter.
#[must_use]
pub fn survey(files: &[(&str, &str)]) -> Survey {
    survey_with(files, &|_| false)
}

/// The same as `survey`, where `installed` tells which programs are on this computer.
#[must_use]
pub fn survey_with(files: &[(&str, &str)], installed: &dyn Fn(&str) -> bool) -> Survey {
    let own = |path: &str| !folder(path).split('/').any(|step| listed(VENDORED, step));
    let mut files: Vec<(&str, &str)> = files
        .iter()
        .filter(|file| own(file.0))
        .map(|&(path, text)| (path, text.trim_start_matches('\u{feff}')))
        .collect();
    files.sort_unstable();
    let languages: Vec<(&'static str, usize)> = LANGUAGES
        .iter()
        .map(|&(name, extensions, ..)| {
            let of = |file: &&(&str, &str)| listed(extensions, &extension(file.0));
            (name, files.iter().filter(of).count())
        })
        .filter(|&(_, count)| count > 0)
        .collect();
    let mut report = Report::default();
    node(&files, &mut report);
    browser(&files, &mut report);
    cargo(&files, &mut report);
    python(&files, &mut report);
    dotnet(&files, &mut report);
    analyzer(&files, installed, &mut report);
    let missing = missing(&report, &languages);
    let present = |family: &str| {
        let mut all = LANGUAGES.iter().filter(|language| language.2 == family);
        all.any(|language| languages.iter().any(|(name, _)| *name == language.0))
    };
    let linters = LINTERS
        .iter()
        .filter(|linter| present(linter.family) && !report.covers(linter.family, Kind::Lint))
        .collect();
    let Report {
        mut found,
        mut broken,
        ..
    } = report;
    found.sort_by(|a, b| {
        let left = (&a.folder, a.kind, &a.name);
        left.cmp(&(&b.folder, b.kind, &b.name))
    });
    found.dedup_by(|a, b| a.folder == b.folder && a.argv == b.argv);
    broken.sort_by(|a, b| a.path.cmp(&b.path));
    Survey {
        languages,
        found,
        missing,
        broken,
        linters,
    }
}

use crate::Case;
use zodchi_community::init::{survey, survey_with, Kind, Survey};

pub const CASES: &[Case] = &[
    ("community-init-game", game),
    ("community-init-typescript", typescript),
    ("community-init-rust", rust),
    ("community-init-python", python),
    ("community-init-dotnet", dotnet),
    ("community-init-mixed", mixed),
    ("community-init-1c", one_c),
    ("community-init-dangerous", dangerous),
    ("community-init-broken", broken),
    ("community-init-hidden-browser", hidden_browser),
];

const BUILDS: &str = "The project builds";
const TYPES: &str = "The types fit together";
const FAULTS: &str = "The code has no obvious faults";
const TESTS: &str = "The tests pass";
const PAGE: &str = "The page opens in a browser";

fn commands(result: &Survey) -> Vec<(&str, &str)> {
    let pair = result.found.iter();
    pair.map(|check| (check.folder.as_str(), check.name.as_str()))
        .collect()
}

fn game() {
    let result = survey(&[
        ("index.html", "<canvas></canvas>"),
        ("js/game.js", "let score = 0;"),
        ("tools/shot.cjs", "const p = require(\"puppeteer\");"),
        ("tests/play.mjs", "import { chromium } from 'playwright';"),
        (
            "lib/draw.js",
            "import p from 'puppeteer';\nexport const a = 1;",
        ),
        (
            "lib/pdf.js",
            "const e = require('express');\nrequire('puppeteer');",
        ),
    ]);
    let expected = [("", "node tests/play.mjs"), ("", "node tools/shot.cjs")];
    assert_eq!(commands(&result), expected);
    assert_eq!(result.found[0].kind, Kind::Browser);
    assert_eq!(result.found[0].says, PAGE);
    assert_eq!(result.found[0].argv, ["node", "tests/play.mjs"]);
    assert_eq!(result.languages, [("JavaScript", 5), ("HTML", 1)]);
    assert_eq!(result.missing, [FAULTS, TESTS]);
}

fn typescript() {
    let manifest = r#"{"scripts":{"build":"vite build","test":"vitest run"},
        "devDependencies":{"typescript":"5","eslint":"9","prettier":"3"}}"#;
    let result = survey(&[
        ("package.json", manifest),
        ("tsconfig.json", "{}"),
        ("eslint.config.js", ""),
        ("src/a.ts", "export const a = 1;"),
    ]);
    let expected = [
        ("", "npm run build"),
        ("", "npx --no-install tsc --noEmit"),
        ("", "npx --no-install eslint ."),
        ("", "npm run test"),
    ];
    assert_eq!(commands(&result), expected);
    assert_eq!(result.found[0].source, "package.json: scripts.build");
    assert!(result.missing.is_empty(), "{result:?}");
}

fn rust() {
    let mut files = [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
        ("a/src/main.rs", ""),
        ("a/src/lib.rs", ""),
        ("target/x/Cargo.toml", "[package]\n"),
    ];
    let result = survey(&files);
    let expected = [
        ("", "cargo build"),
        ("", "cargo clippy"),
        ("", "cargo fmt --check"),
        ("", "cargo test"),
    ];
    assert_eq!(commands(&result), expected);
    assert_eq!(result.languages, [("Rust", 2)]);
    assert!(result.missing.is_empty() && result.broken.is_empty());

    let installed = |name: &str| name == "rust-analyzer";
    let mut available = survey_with(&files, &installed);
    files.reverse();
    assert_eq!(survey_with(&files, &|_| true), available);
    let index = available
        .found
        .iter()
        .position(|check| check.name == "rust-analyzer")
        .expect("installed Rust analyzer");
    let check = available.found.remove(index);
    assert_eq!(available, result);
    assert_eq!(check.kind, Kind::Lint);
    assert!(check.folder.is_empty());
    assert_eq!(check.argv, ["rust-analyzer"]);
    assert_eq!(check.definition, "a/src/lib.rs");
    assert_eq!(check.source, "a/src/lib.rs: rust-analyzer on this computer");
    assert!(check.says.contains("Rust document diagnostics"));

    let manifest = [("Cargo.toml", "[package]\n")];
    assert_eq!(survey_with(&manifest, &|_| true), survey(&manifest));
    let other = [("target/generated.rs", ""), ("app.py", ""), ("app.ts", "")];
    assert_eq!(survey_with(&other, &|_| true), survey(&other));
    let mixed = [("main.rs", ""), ("Module.bsl", "")];
    let both = survey_with(&mixed, &|_| true);
    assert_eq!(both.found.len(), 2);
    assert_eq!(both.found[0].argv[0], "bsl-analyzer");
    assert_eq!(both.found[1].argv, ["rust-analyzer"]);
}

fn python() {
    let project = "[project]\nkeywords = [\"mypy\"]\ndependencies = [\n  \"requests\",\n]\n\
        [project.optional-dependencies]\ntests = [\"pytest>=8\"]\n[tool.ruff]\n";
    let bare = survey(&[("pyproject.toml", project), ("main.py", "")]);
    let expected = [("", "ruff check --no-fix"), ("", "pytest")];
    assert_eq!(commands(&bare), expected);
    assert_eq!(bare.missing, [TYPES]);
    let full = survey(&[
        ("pyproject.toml", project),
        ("requirements.txt", "mypy==1.0\npytest-cov\npytest\n"),
        ("main.py", ""),
    ]);
    let expected = [("", "mypy ."), ("", "ruff check --no-fix"), ("", "pytest")];
    assert_eq!(commands(&full), expected);
    assert!(full.missing.is_empty(), "{full:?}");

    for (path, text, types, lint) in [
        (
            "requirements.txt",
            "pylint>=3\npyright==1.1.400\n",
            "pyright",
            "pylint",
        ),
        (
            "pyproject.toml",
            "[tool.pylint.main]\n[tool.pyright]\n",
            "[tool.pyright] pyright",
            "[tool.pylint.main] pylint",
        ),
    ] {
        let result = survey(&[(path, text), ("main.py", "")]);
        assert_eq!(commands(&result), [("", "pyright ."), ("", "pylint .")]);
        let checks = &result.found;
        assert_eq!(checks[0].kind, Kind::Types);
        assert_eq!(checks[0].argv, ["pyright", "."]);
        assert_eq!(checks[0].source, format!("{path}: {types}"));
        assert_eq!(checks[1].kind, Kind::Lint);
        assert_eq!(checks[1].argv, ["pylint", "."]);
        assert_eq!(checks[1].source, format!("{path}: {lint}"));
        assert_eq!(result.missing, [TESTS]);
    }
    let mentions = "[project]\nkeywords = ['pyright', 'pylint']\n\
        dependencies = ['pyright-extra', 'pylint.plugin'] # 'pyright', 'pylint'\n\
        [tool.other.dependencies]\npyright = 'pylint'\n\
        [tool.pyright-extra]\n[tool.pylint_plugin]\n# [tool.pylint.main]\n";
    let result = survey(&[
        ("pyproject.toml", mentions),
        (
            "requirements.txt",
            "# pyright\npylint-django\npyright.tools\n",
        ),
        ("main.py", ""),
    ]);
    assert!(result.found.is_empty(), "{result:?}");
    assert_eq!(result.missing, [TYPES, FAULTS, TESTS]);
}

fn dotnet() {
    let solution = "Microsoft Visual Studio Solution File, Format Version 12.00\n";
    let project = "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>";
    let tests = "<Project><PackageReference Include=\"Microsoft.NET.Test.Sdk\"/></Project>";
    let result = survey(&[
        ("App.sln", solution),
        ("App/App.csproj", project),
        ("App/Program.cs", ""),
        ("Tests/Tests.csproj", tests),
    ]);
    let expected = [("", "dotnet build App.sln"), ("", "dotnet test App.sln")];
    assert_eq!(commands(&result), expected);
    assert_eq!(result.missing, [FAULTS]);
    let single = survey(&[("x/App.csproj", project)]);
    assert_eq!(commands(&single), [("x", "dotnet build App.csproj")]);
}

fn mixed() {
    let mut files = [
        ("core/Cargo.toml", "[package]\n"),
        ("core/src/main.rs", ""),
        ("svc/requirements.txt", "pytest\n"),
        ("svc/app.py", ""),
        ("web/package.json", r#"{"scripts":{"test":"jest"}}"#),
        ("web/index.html", ""),
        ("web/src/a.js", ""),
    ];
    let result = survey(&files);
    let expected = [
        ("core", "cargo build"),
        ("core", "cargo clippy"),
        ("core", "cargo fmt --check"),
        ("core", "cargo test"),
        ("svc", "pytest"),
        ("web", "npm run test"),
    ];
    assert_eq!(commands(&result), expected);
    assert_eq!(result.missing, [TYPES, FAULTS, PAGE]);
    assert!(!result.missing.contains(&BUILDS));
    files.reverse();
    assert_eq!(survey(&files), result);
}

fn one_c() {
    let result = survey(&[
        ("src/Module.bsl", "Процедура А()\nКонецПроцедуры"),
        ("src/run.os", ""),
    ]);
    assert!(result.found.is_empty() && result.broken.is_empty());
    assert_eq!(result.languages, [("1C", 2)]);
    assert_eq!(result.missing, [FAULTS, TESTS]);
}

fn dangerous() {
    let root = r#"{"scripts":{
        "build":"vite build && npm run ship","ship":"gh-pages -d dist",
        "lint":"eslint --fix .","format:check":"prettier --write .",
        "test":"vitest","typecheck":"tsc --watch","check":"node server.js"}}"#;
    let hooks = r#"{"scripts":{"build":"tsc","postbuild":"npm publish",
        "lint":"cargo fmt","check":"vite",
        "test":"echo \"Error: no test specified\" && exit 1"}}"#;
    let result = survey(&[
        ("package.json", root),
        ("sub/package.json", hooks),
        ("scripts/deploy.js", "require('playwright');"),
        ("app.js", "require('puppeteer');\napp.listen(80);"),
    ]);
    assert!(result.found.is_empty(), "{result:?}");
}

/// A script that opens a browser is a check of the page and waits for the consent.
fn hidden_browser() {
    let manifest =
        r#"{"scripts":{"test":"node build.mjs && npm run look","look":"node ./checks/play.mjs"}}"#;
    let result = survey(&[
        ("web/package.json", manifest),
        ("web/build.mjs", ""),
        (
            "web/checks/play.mjs",
            "import { chromium } from 'playwright-core'",
        ),
    ]);
    let kinds: Vec<Kind> = result.found.iter().map(|check| check.kind).collect();
    assert_eq!(kinds, [Kind::Browser, Kind::Browser]);
    assert_eq!(result.missing, [FAULTS, TESTS]);
}

fn broken() {
    let result = survey(&[
        ("x/package.json", "[]"),
        ("package.json", "{ nope"),
        ("lib/Cargo.toml", "[package]\n"),
    ]);
    let paths: Vec<&str> = result.broken.iter().map(|b| b.path.as_str()).collect();
    assert_eq!(paths, ["package.json", "x/package.json"]);
    assert!(result.broken.iter().all(|b| !b.reason.is_empty()));
    assert_eq!(result.found.len(), 4);
}

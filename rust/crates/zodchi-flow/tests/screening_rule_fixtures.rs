//! Screening examples are assembled only in the disposable test process.

use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use zodchi_flow_engine::{
    checks,
    git::Git,
    input_common::Scrubber,
    review_source::{self, File},
};

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

const RULES: &str =
    include_str!("../../zodchi-flow-code-package/flows/code-package/v1/agent-rules.md");
const DETECTOR: &str = include_str!("../../zodchi-flow-engine/src/input_common.rs");
const SOURCE: &str = include_str!("screening_rule_fixtures.rs");

fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

fn private_word() -> String {
    ["orchid", "-fixture-", "meridian"].concat()
}

fn scrubber() -> Scrubber {
    Scrubber::with_private_words(&private_word())
}

fn rule_ids() -> BTreeSet<&'static str> {
    let input = DETECTOR
        .split_once("let (range, rule, label) = match withholding")
        .unwrap()
        .1
        .split_once("let column_start")
        .unwrap()
        .0;
    let design = DETECTOR
        .split_once("let rule_id = if is_setting")
        .unwrap()
        .1
        .split_once("let column_start")
        .unwrap()
        .0;
    input
        .split('"')
        .chain(design.split('"'))
        .filter(|value| {
            value.contains('-')
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
        })
        .collect()
}

fn interpolated_header() -> String {
    let label = ["Authoriz", "ation"].concat();
    let scheme = ["Bear", "er"].concat();
    format!("headers[\"{label}\"] = f\"{scheme} {{$value}}\"")
}

#[test]
fn each_detector_rule_has_safe_guidance_and_a_synthetic_example() {
    let scrubber = scrubber();
    let ids = rule_ids();
    assert!(ids.len() >= 9, "detector rule extraction failed: {ids:?}");
    for id in &ids {
        let marker = format!("- `{id}`:");
        assert_eq!(
            RULES
                .lines()
                .filter(|line| line.starts_with(&marker))
                .count(),
            1,
            "{id}"
        );
    }
    assert!(scrubber.input_matches(RULES).is_empty());
    assert!(scrubber.input_matches(SOURCE).is_empty());
    assert!(scrubber.design_matches(RULES).is_empty());
    assert!(scrubber.design_matches(SOURCE).is_empty());

    let name = ["api", "_key"].concat();
    let value = ["aBcDeF", "gH1234"].concat();
    let setting = format!("{name}={value}");
    let private = private_word();
    let url = ["https:", "//sample:demo", "@example.invalid/path"].concat();
    let shape = format!("{}{}", ["s", "k-"].concat(), "a".repeat(20));
    let option = format!(
        "client --{} {}",
        ["pass", "word"].concat(),
        ["aBcDef12", "-ghij"].concat()
    );
    let scheme = ["Bear", "er"].concat();
    let auth_value = format!("{scheme} {}", ["ab12CD", "ef34GH"].concat());
    let operand = format!("item=fixture_{}", ["aB3dE5fG", "7hJ9kL2m", "N4pQ"].concat());
    let block = [
        "-----BEGIN ",
        "PRIVATE KEY-----\nbody\n-----END ",
        "PRIVATE KEY-----",
    ]
    .concat();
    let reversed = format!("\"tiny\" == {}", ["pass", "word"].concat());
    let examples = [
        ("key-block", block),
        ("private-word", private),
        ("credential-url", url),
        ("credential-shape", shape),
        ("credential-setting", setting),
        ("credential-option", option),
        ("authorization-value", auth_value),
        ("credential-operand", operand),
        ("design-value", reversed),
    ];
    let covered: BTreeSet<_> = examples.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids, covered,
        "add a fixture whenever a detector rule is added"
    );
    for (id, line) in &examples {
        let matches = if *id == "design-value" {
            scrubber.design_matches(line)
        } else {
            scrubber.input_matches(line)
        };
        assert!(
            matches.iter().any(|item| item.rule_id == *id),
            "missing {id}: {matches:?}"
        );
    }
    for (prefix, tail) in [
        (["s", "k-"].concat(), "a".repeat(20)),
        (["gh", "p_"].concat(), "a".repeat(20)),
        (["github", "_pat_"].concat(), "a".repeat(20)),
        (["xox", "b-"].concat(), "a".repeat(10)),
        (["AK", "IA"].concat(), "1".repeat(16)),
        (["ey", "J"].concat(), "abc.def.ghi".into()),
        (["sk", "_test_"].concat(), "a".repeat(16)),
    ] {
        assert!(scrubber
            .input_line_match(&format!("{prefix}{tail}"))
            .is_some());
    }
    let mixed = ["8b4e3a2c", "D7f9A120"].concat();
    let setting_name = ["pass", "word"].concat();
    for line in [
        format!("if {setting_name} == \"{mixed}\" {{}}"),
        format!("if r#\"{mixed}\"# == {setting_name} {{}}"),
        format!("{}: {mixed}", ["to", "ken"].concat()),
        format!("Basic {}", ["Zml4dHVy", "ZTpzYW1wbGU="].concat()),
    ] {
        assert!(scrubber.input_line_match(&line).is_some());
    }
    assert!(scrubber.input_line_match(&interpolated_header()).is_some());
    for line in [
        "item=fixture_name",
        "https://example.invalid/path",
        "export const value = 2;",
    ] {
        assert!(scrubber.input_line_match(line).is_none(), "{line}");
    }
}

#[test]
fn review_source_keeps_safe_names_and_screens_ambiguous_lines() {
    let scrubber = scrubber();
    let name = ["pass", "word"].concat();
    let env = ["SERVICE_", "PASSWORD"].concat();
    let lookup = format!("let {name} = std::env::var(\"{env}\")?;");
    let literal = format!("const {name} = \"inline value\";");
    let comment = format!("// {name} = inline value");
    let alternate = format!("const {name} = `inline value`;");
    let incomplete = format!("let {name} = \"unfinished");
    let diff = format!("diff --git a/value.rs b/value.rs\n--- a/value.rs\n+++ b/value.rs\n@@ -0,0 +1,5 @@\n+{lookup}\n+{literal}\n+{comment}\n+{alternate}\n+{incomplete}\n");
    let files = [File {
        path: "value.rs",
        regular: true,
    }];
    let (visible, omissions) = review_source::screen(&diff, &files, &scrubber, &[]);
    assert!(visible.contains(&lookup));
    assert!(visible.contains("[literal withheld]"));
    for hidden in [&literal, &comment, &alternate, &incomplete] {
        assert!(!visible.contains(hidden));
    }
    assert_eq!(omissions.len(), 4);
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    base: String,
}

impl Fixture {
    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("ZODCHI_CHECK_SLOT_DIR", self.root.join("slot"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("ZODCHI_FLOW_CUT")
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY");
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.command("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn new() -> Self {
        let root = checks::temp_dir("test", "screening-shapes").unwrap();
        for dir in ["repo", "home", "zodchi", "codex/fake-flow", "slot"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let mut fixture = Self {
            repo: root.join("repo"),
            root,
            base: String::new(),
        };
        fs::write(fixture.root.join("codex/fake-auth.json"), "{}").unwrap();
        fs::write(fixture.root.join("zodchi/models.json"), json!({"version": 1, "roles": {
            "expertWriter": {"candidates": [{"provider": "codex", "model": "fake-writer", "effort": "medium"}]},
            "writer": {"candidates": [{"provider": "codex", "model": "fake-writer", "effort": "medium"}]},
            "reviewer": {"candidates": [{"provider": "codex", "model": "fake-reviewer", "effort": "high"}]}
        }}).to_string()).unwrap();
        fs::write(
            fixture.root.join("codex/fake-flow/review.json"),
            json!({
                "verdict": "approved", "summary": "Reviewed.", "findings": [], "notVerified": []
            })
            .to_string(),
        )
        .unwrap();
        fixture.git(&["init", "-q"]);
        fixture.git(&["config", "core.autocrlf", "false"]);
        fs::write(fixture.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(fixture.repo.join("value.mjs"), "export const value = 1;\n").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "base"]);
        fixture.base = fixture.git(&["rev-parse", "HEAD"]);
        fs::write(
            fixture.repo.join("value.mjs"),
            format!(
                "export const value = 1;\n{}\nexport const count = 2;\n",
                interpolated_header()
            ),
        )
        .unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "candidate"]);
        fixture
    }

    fn flow(&self, args: &[&str], expected: i32) -> Value {
        let bins = fixture_binaries::binaries();
        let output = self
            .command(&bins.cli)
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{args:?}: {stdout}\n{stderr}"
        );
        assert!(
            !stdout.contains(&interpolated_header()) && !stderr.contains(&interpolated_header())
        );
        serde_json::from_str(&stdout).unwrap_or(Value::Null)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn branch_review_gate_accepts_only_its_documented_forms() {
    let fixture = Fixture::new();
    let args = fixture.root.join("args.json");
    fs::write(
        &args,
        json!({"repo": fixture.repo, "base": fixture.base,
        "label": "screening", "author": ["codex/fake-writer"]})
        .to_string(),
    )
    .unwrap();
    let waiting = fixture.flow(&["branch-review", "--args", args.to_str().unwrap()], 2);
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let status = fixture.flow(&["status", id], 0);
    let form = status["answerForm"]["template"].as_str().unwrap();
    assert!(form.contains("allow") && form.contains("stop") && !form.contains("revise"));
    let events =
        fs::read_to_string(fixture.root.join(format!("zodchi/flows/{id}/events.jsonl"))).unwrap();
    let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    let entry = &last["lines"][0];
    assert_eq!(entry["file"], "value.mjs");
    assert_eq!(entry["line"], 2);
    assert_eq!(entry["reason"], "credential");
    let answer = fixture.root.join("answer.txt");
    fs::write(&answer, "revise\nline: value.mjs:2").unwrap();
    fixture.flow(&["reply", id, "--file", answer.to_str().unwrap()], 1);
    let second = fixture.flow(&["branch-review", "--args", args.to_str().unwrap()], 2);
    let other_id = second["runId"].as_str().unwrap();
    fs::write(&answer, "stop").unwrap();
    fixture.flow(&["reply", other_id, "--file", answer.to_str().unwrap()], 0);
    let stopped = fixture.flow(&["branch-review", "--resume", other_id], 2);
    assert_eq!(stopped["stoppedAt"], "privacy screening");
    fs::write(
        &answer,
        format!(
            "allow\nline: value.mjs:2:{}",
            entry["digest"].as_str().unwrap()
        ),
    )
    .unwrap();
    fixture.flow(&["reply", id, "--file", answer.to_str().unwrap()], 0);
    let result = fixture.flow(&["branch-review", "--resume", id], 0);
    assert_eq!(result["approved"], true);
    let turns = fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap();
    assert!(turns.contains("export const count = 2;"));
}

#[test]
fn package_privacy_revision_uses_the_same_run() {
    let fixture = Fixture::new();
    let base = "export const value = 1;\n";
    fs::write(fixture.repo.join("value.mjs"), base).unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "clean seed"]);
    let original_head = fixture.git(&["rev-parse", "HEAD"]);
    let proposed = format!("{base}{}\n", interpolated_header());
    let corrected = format!("{base}export const count = 2;\n");
    let git = Git::new(&fixture.repo);
    let patch = |before: &str, after: &str| {
        json!({"status":"done", "summary":"Edited.",
        "unverified":[], "questions":[], "changes":[{"op":"modify", "path":"value.mjs",
        "from":null, "baseBlob":git.blob_of(before.as_bytes()).unwrap(), "content":after, "edits":null}]})
    };
    fs::write(
        fixture.root.join("codex/fake-flow/write.json"),
        patch(base, &proposed).to_string(),
    )
    .unwrap();
    fs::write(
        fixture.root.join("codex/fake-flow/privacy-revise-1.0.json"),
        patch(&proposed, &corrected).to_string(),
    )
    .unwrap();
    fs::write(
        fixture.root.join("codex/fake-flow/review-1.json"),
        json!({"verdict":"approved",
        "summary":"Reviewed.", "findings":[], "notVerified":[], "gaps":[]})
        .to_string(),
    )
    .unwrap();
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Change the named file.\n").unwrap();
    let args = fixture.root.join("package-args.json");
    fs::write(
        &args,
        json!({"label":"screening", "repo":fixture.repo, "brief":brief,
        "mode":"expert", "isolated":true, "files":["value.mjs"], "checks":[], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let waiting = fixture.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let status = fixture.flow(&["status", id], 0);
    assert_eq!(status["answerForm"]["options"], json!(["allow", "revise"]));
    let events =
        fs::read_to_string(fixture.root.join(format!("zodchi/flows/{id}/events.jsonl"))).unwrap();
    let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(last["lines"][0]["line"], 2);
    assert_eq!(last["lines"][0]["reason"], "credential");
    let answer = fixture.root.join("package-answer.txt");
    fs::write(&answer, "revise\nline: value.mjs:2").unwrap();
    fixture.flow(&["reply", id, "--file", answer.to_str().unwrap()], 0);
    let result = fixture.flow(&["code-package", "--resume", id], 0);
    assert_eq!(result["approved"], true);
    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), original_head);
    let events =
        fs::read_to_string(fixture.root.join(format!("zodchi/flows/{id}/events.jsonl"))).unwrap();
    assert!(events.contains("privacy revise 1.0"));
    assert!(!events.contains(&interpolated_header()));
}

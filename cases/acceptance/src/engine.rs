use crate::lab::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;

struct Cap {
    via: String,
    args: Vec<String>,
    about: String,
}

fn caps_text(lab: &Lab) -> String {
    let out = lab.native(&["capabilities"]);
    out.ok();
    out.stdout
}

fn caps_json(lab: &Lab) -> (String, Value) {
    let out = lab.native(&["capabilities", "json"]);
    let value = out.ok_json();
    (out.stdout, value)
}

fn version() -> String {
    let manifest = json_file(source().join("plugins/zodchi/plugin.json"));
    manifest["version"]
        .as_str()
        .expect("plugin version")
        .to_owned()
}

fn string(value: &Value) -> String {
    value.as_str().expect("string").to_owned()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(string)
        .collect()
}

fn commands(value: &Value) -> Vec<Cap> {
    let list = value["commands"].as_array().expect("commands");
    assert!(!list.is_empty());
    list.iter()
        .map(|cap| Cap {
            via: string(&cap["via"]),
            args: strings(&cap["args"]),
            about: string(&cap["about"]),
        })
        .collect()
}

fn workflow(lab: &Lab, table: &str, preset: &str, role: &str) -> Out {
    lab.write("workflow.txt", table);
    lab.native(&["workflow", "workflow.txt", preset, "build", role])
}

fn resolves(lab: &Lab, table: &str, provider: &str, model: &str, effort: &str) {
    let out = workflow(lab, table, "default", "plan");
    let expected = format!("--provider {provider} --model {model} --effort {effort}");
    assert_eq!(out.ok().text(), expected, "{table}");
}

fn refuses(out: &Out, message: &str) {
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert_eq!(out.stderr, format!("z3: {message}\n"));
    assert_eq!(out.stdout, "");
}

fn row(model: &str, effort: &str) -> String {
    format!("default build plan {model} {effort}\n")
}

pub fn run() {
    scenario(
        "capabilities json keeps old keys beside the registry",
        &[419],
        || {
            let lab = Lab::new();
            let (raw, value) = caps_json(&lab);
            assert!(raw.ends_with('\n'));
            assert_eq!(raw.trim_end().lines().count(), 1);
            let fields = value.as_object().expect("object");
            for key in [
                "version",
                "start",
                "status",
                "resume",
                "requires",
                "localCommit",
                "wrapper",
                "commands",
                "internal",
            ] {
                assert!(fields.contains_key(key), "{key}");
            }
            assert_eq!(value["version"], json!(version()));
            assert_eq!(value["start"], json!(["start", "working", "<goal-file>"]));
            assert_eq!(value["status"], json!(["status"]));
            assert_eq!(value["resume"], json!(["resume", "last"]));
            assert_eq!(
                value["requires"],
                json!(["trusted-root", "clean-git", "gateway"])
            );
            assert_eq!(value["localCommit"], json!(true));
            assert_eq!(
                value["wrapper"],
                json!({"windows": "zodchi.ps1", "unix": "zodchi"})
            );
            commands(&value);
        },
    );

    scenario(
        "capabilities text lists commands and internal tools",
        &[420],
        || {
            let lab = Lab::new();
            let text = caps_text(&lab);
            let (_, value) = caps_json(&lab);
            assert!(text.starts_with(&format!("zodchi {}\n", version())));
            let wrapper = "wrapper: installed zodchi.ps1 (Windows) or zodchi (Unix)";
            let internal = strings(&value["internal"]).join(", ");
            let expected: Vec<String> = commands(&value)
                .iter()
                .map(|cap| format!("{}: {} - {}", cap.via, cap.args.join(" "), cap.about))
                .collect();
            for line in &expected {
                assert!(text.contains(&format!("{line}\n")), "{line}");
            }
            assert!(text.contains(&internal));
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines.len(), expected.len() + 3);
            assert_eq!(lines[1], wrapper);
            let listed: BTreeSet<&str> = lines[2..lines.len() - 1].iter().copied().collect();
            assert_eq!(listed, expected.iter().map(String::as_str).collect());
            let tail = format!("internal (engine/source only, not general project): {internal}");
            assert_eq!(lines.last(), Some(&tail.as_str()));
        },
    );

    scenario(
        "shipped commands stay apart from internal ones",
        &[421],
        || {
            let lab = Lab::new();
            let (_, value) = caps_json(&lab);
            let internal = strings(&value["internal"]);
            assert_eq!(internal, ["start working", "status", "resume last"]);
            let caps = commands(&value);
            for (name, via) in [
                ("project check", "wrapper"),
                ("project apply", "wrapper"),
                ("project run", "wrapper"),
                ("project staged", "wrapper"),
                ("marketing", "wrapper"),
                ("asset-match", "native"),
                ("research", "native"),
            ] {
                let words: Vec<&str> = name.split(' ').collect();
                let shipped = caps.iter().any(|cap| {
                    let args: Vec<&str> = cap.args.iter().map(String::as_str).collect();
                    cap.via == via && args.starts_with(&words)
                });
                assert!(shipped, "{name}");
                assert!(!internal.iter().any(|item| item == name), "{name}");
            }
            assert!(caps
                .iter()
                .any(|cap| cap.args == ["asset-match", "CHOSEN", "AVAILABLE"]));
            let transfer = ["SAME_ARGS", "--resume", "UUID", "--commit"];
            assert!(caps.iter().any(|cap| cap.args == transfer));
            for cap in &caps {
                assert_ne!(cap.about, cap.args.join(" "));
                if cap.args.iter().any(|arg| arg == "--commit") {
                    assert!(cap.args.windows(2).any(|pair| pair == ["--resume", "UUID"]));
                }
            }
        },
    );

    scenario(
        "capabilities json marks legacy keys internal",
        &[422],
        || {
            let lab = Lab::new();
            let (raw, value) = caps_json(&lab);
            assert_eq!(value["internalKeys"], json!(["start", "status", "resume"]));
            assert!(raw.contains(r#""internalKeys":["start","status","resume"]"#));
            for key in ["start", "status", "resume"] {
                assert!(value[key].is_array(), "{key}");
            }
        },
    );

    scenario("capability registry needs no json escaping", &[423], || {
        let lab = Lab::new();
        let (raw, value) = caps_json(&lab);
        let internal = strings(&value["internal"]);
        let caps = commands(&value);
        let words = caps
            .iter()
            .flat_map(|cap| cap.args.iter().chain([&cap.about, &cap.via]));
        for word in words.chain(&internal) {
            assert!(!word.contains(['"', '\\']), "{word}");
        }
        assert!(!raw.contains('\\'));
        assert!(!caps_text(&lab).contains('\\'));
    });

    scenario("workflow resolves full ids and aliases", &[424], || {
        let lab = Lab::new();
        for (model, effort, provider, target) in [
            ("gpt-7.1-codex", "max", "codex", "gpt-7.1-codex"),
            ("gpt-7.1-codex", "none", "codex", "gpt-7.1-codex"),
            ("gpt-7.1-codex", "ultra", "codex", "gpt-7.1-codex"),
            ("claude-opus-5-5", "xhigh", "claude", "claude-opus-5-5"),
            ("claude-sonnet-5-5", "max", "claude", "claude-sonnet-5-5"),
            ("sol", "high", "codex", "gpt-6.2-sol"),
            ("opus", "max", "claude", "opus"),
        ] {
            resolves(&lab, &row(model, effort), provider, target, effort);
        }
        let longest = format!("gpt-{}", "a".repeat(60));
        resolves(&lab, &row(&longest, "low"), "codex", &longest, "low");
    });

    scenario(
        "workflow prefers the process row over shared",
        &[425],
        || {
            let lab = Lab::new();
            let shared = "default shared plan sol low\n";
            resolves(&lab, shared, "codex", "gpt-6.2-sol", "low");
            let both = format!("{shared}{}", row("opus", "high"));
            resolves(&lab, &both, "claude", "opus", "high");
        },
    );

    scenario("workflow refuses a missing preset or role", &[426], || {
        let lab = Lab::new();
        let table = row("sol", "high");
        for (preset, role) in [("other", "plan"), ("default", "write")] {
            refuses(&workflow(&lab, &table, preset, role), "invalid workflow");
        }
    });

    scenario("workflow reports only the invalid row line", &[427], || {
        let lab = Lab::new();
        let check = |table: &str, line: u8| {
            let out = workflow(&lab, table, "default", "plan");
            refuses(&out, &format!("invalid workflow: line {line}"));
        };
        let long = format!("gpt-{}", "a".repeat(61));
        for (model, effort) in [
            ("sol", "persistent"),
            ("claude-opus-5-5", "none"),
            ("claude-opus-5-5", "ultra"),
            (long.as_str(), "low"),
            ("gpt-a/b", "low"),
            ("gpt-é", "low"),
            ("gpt-", "low"),
            ("claude-", "low"),
            ("gemini-x", "low"),
            ("sol extra", "low"),
        ] {
            check(&format!("\n{}", row(model, effort)), 2);
        }
        check("default build web sol low\n", 1);
        check(&row("sol", "high").repeat(2), 2);
    });

    scenario("legacy presets remain frozen", &[428], || {
        let lab = Lab::new();
        let out = lab.native(&["defaults", "working", "plan"]);
        assert_eq!(
            out.ok().text(),
            "--provider codex --model gpt-6.2-sol --effort high"
        );
        for plan in ["sol_max", "gpt-7.1-codex_high"] {
            let level = format!("p1_{plan}_sol_high_sol_high_sol_high");
            let out = lab.native(&["preset", &level, "plan"]);
            out.fail();
            assert!(out.stderr.contains("invalid preset"), "{}", out.stderr);
            assert_eq!(out.stdout, "");
        }
    });
}

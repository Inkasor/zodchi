use crate::lab::gateway_client::*;
use crate::lab::*;
use serde_json::{json, Value};

fn text_role() -> Value {
    json!({"mode":"expert","kind":"text","model":"sonnet"})
}

fn start(l: &Lab, key: &str, role: &Value, provider: &str, model: &str, paid: bool) -> Out {
    l.write("test.json", role.to_string());
    l.write("p.txt", "prompt");
    let role = l.path("test.json");
    let prompt = l.path("p.txt");
    let mut c = l.gw(&[
        "run",
        "--context",
        ".",
        "--key",
        key,
        "--role",
        role.to_str().unwrap(),
        "--prompt",
        prompt.to_str().unwrap(),
        "--provider",
        provider,
        "--model",
        model,
        "--effort",
        "medium",
        "--wait-sec",
        "10",
    ]);
    if paid {
        c.arg("--paid");
    }
    // Настоящий codex никогда не запускается.
    if provider != "claude" {
        c.env("ZODCHI_CODEX_BIN", l.tools.join("absent"));
    }
    l.launch(&mut c, &[])
}

fn created(l: &Lab, key: &str) -> bool {
    l.job(key).join("job.json").exists()
}

fn refused(l: &Lab, key: &str, role: &Value, provider: &str, model: &str, paid: bool) -> String {
    let out = start(l, key, role, provider, model, paid);
    out.fail();
    assert!(!created(l, key), "{key} {provider} {model}: job created");
    out.stderr
}

fn accepted_codex(l: &Lab, key: &str) {
    let out = start(l, key, &text_role(), "codex", "gpt-5", false);
    assert!(created(l, key), "{key}: {}", out.stderr);
    let done = l.job(key).join("final.json");
    assert_eq!(json_file(done)["status"], "failed");
}

fn bad_model(l: &Lab) -> String {
    let error = refused(
        l,
        "reference",
        &text_role(),
        "claude",
        "claude-opus-9-9",
        false,
    );
    assert_eq!(
        error.trim(),
        "zodchi-gateway: invalid provider or missing model"
    );
    error
}

fn paid_text_role() {
    let l = Lab::gateway();
    let error = refused(&l, "paid", &text_role(), "codex", "gpt-5", true);
    assert!(
        error.contains("--paid is only for decisions roles"),
        "{error}"
    );
    accepted_codex(&l, "unpaid");
}

fn ancillary_names() {
    let l = Lab::gateway();
    let schema = json!({"type":"object"}).to_string();
    l.write("frames/nested/a.md", &schema);
    put(l.dir.join("a.md"), &schema);
    let mut role = text_role();
    role["schema"] = json!("frames/nested/a.md");
    let out = start(&l, "nested", &role, "claude", "sonnet", false);
    assert!(created(&l, "nested"), "{}", out.stderr);
    let drive = format!("{}:{}a.md", 'C', '\\');
    let names = ["", ".", "../a.md", "a/../../b", "/a.md", drive.as_str()];
    for (i, name) in names.into_iter().enumerate() {
        role["schema"] = json!(name);
        let key = format!("outside-{i}");
        let error = refused(&l, &key, &role, "claude", "sonnet", false);
        assert!(error.contains("invalid schema"), "{name:?}: {error}");
    }
}

fn claude_aliases() {
    let l = Lab::gateway();
    put(l.dir.join("answer.reply"), success("OK").to_string());
    let bad = bad_model(&l);
    let models = [
        "opus",
        "sonnet",
        "haiku",
        "fable",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-fable-5-2",
        "claude-haiku-5-1",
    ];
    for (i, model) in models.into_iter().enumerate() {
        let key = format!("alias-{i}");
        let out = start(&l, &key, &text_role(), "claude", model, false);
        assert!(created(&l, &key), "{model}: {}", out.stderr);
        assert_ne!(out.stderr, bad, "{model}");
    }
}

fn unrecognised_ids() {
    let l = Lab::gateway();
    let bad = bad_model(&l);
    let role = text_role();
    let models = [
        "claude-opus-9-9",
        "claude-opus",
        "claude-haiku-",
        "claude-haiku-5-",
        "claude-haiku-x-1",
        "claude-haiku-5--1",
        "Claude-opus-5-5",
    ];
    for (i, model) in models.into_iter().enumerate() {
        for provider in ["claude", "codex"] {
            let key = format!("unknown-{i}-{provider}");
            let error = refused(&l, &key, &role, provider, model, false);
            assert_eq!(error, bad, "{model} {provider}");
        }
    }
    let error = refused(&l, "foreign", &role, "claude", "gpt-5", false);
    assert_eq!(error, bad);
    refused(&l, "empty", &role, "claude", "", false);
}

fn provider_separation() {
    let l = Lab::gateway();
    let bad = bad_model(&l);
    let models = [
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-fable-5-2",
        "claude-haiku-5-1",
        "opus",
        "haiku",
    ];
    for (i, model) in models.into_iter().enumerate() {
        let key = format!("separate-{i}");
        let error = refused(&l, &key, &text_role(), "codex", model, false);
        assert_eq!(error, bad, "{model}");
    }
    accepted_codex(&l, "codex-own");
    let mut image = text_role();
    image["kind"] = json!("image");
    let decisions = json!({"mode":"expert","kind":"decisions","model":"sonnet","questions":[{"type":"predicate","name":"a","instructions":"a?"}]});
    for (key, role, paid) in [("image", image, false), ("decisions", decisions, true)] {
        let error = refused(&l, key, &role, "claude", "claude-opus-5-5", paid);
        assert_eq!(error, bad, "{key}");
    }
    refused(&l, "other", &text_role(), "other", "claude-opus-5-5", false);
}

fn wrong_id_on_load() {
    let l = Lab::gateway();
    let role = text_role();
    let codex = refused(&l, "wrong-codex", &role, "codex", "claude-opus-5-5", false);
    let claude = bad_model(&l);
    assert_eq!(codex, claude);
    let out = start(&l, "right", &role, "claude", "claude-opus-5-5", false);
    assert!(created(&l, "right"), "{}", out.stderr);
}

pub fn run() {
    scenario(
        "role: paid flag refused for text role",
        &[475],
        paid_text_role,
    );
    scenario(
        "role: ancillary names stay confined",
        &[476],
        ancillary_names,
    );
    scenario(
        "role: claude aliases and full ids accepted",
        &[477],
        claude_aliases,
    );
    scenario(
        "role: unrecognised claude ids refused",
        &[478],
        unrecognised_ids,
    );
    scenario(
        "role: providers keep separate models",
        &[479],
        provider_separation,
    );
    scenario(
        "role: load refuses wrong claude id",
        &[480],
        wrong_id_on_load,
    );
}

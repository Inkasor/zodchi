use serde_json::{json, Map, Value};
use zodchi_flow_engine::models::{Pick, CLAUDE_ENTRY};

use super::review_request::review_repair_request::{
    pin_repair_confirmer, pinned_repair_confirmer, resolve_repair_confirmer,
};

const ROLE: &str = "repairConfirmer";
const VERSION: &str = "reviewRepairProtocolVersion";

fn pick(provider: &str, model: &str, effort: &str, account: &str) -> Pick {
    Pick {
        provider: provider.into(),
        model: model.into(),
        effort: effort.into(),
        account: account.into(),
    }
}

fn repairer() -> Pick {
    pick("codex", "review-model", "medium", "")
}

fn run() -> Value {
    json!({
        "inputs": { "args": { "reviewRepair": true } },
        "pair": {
            "reviewer": repairer().to_json(),
            "writer": pick("codex", "writer-model", "low", "").to_json()
        },
        "unrelated": ["keep"]
    })
}

fn role_table(value: Value) -> Map<String, Value> {
    serde_json::from_value(value).unwrap()
}

#[test]
fn shipped_confirmer_uses_the_shipped_writer_model_at_xhigh() {
    let shipped: Value = serde_json::from_str(include_str!("../../../../../models.json")).unwrap();
    let roles = &shipped["roles"];
    let writer = &roles["writer"]["candidates"][0];
    assert_eq!(
        roles[ROLE]["candidates"],
        json!([{ "provider": "codex", "model": "gpt-6.1-terra", "effort": "xhigh" }])
    );
    assert_eq!(roles[ROLE]["candidates"][0]["provider"], writer["provider"]);
    assert_eq!(roles[ROLE]["candidates"][0]["model"], writer["model"]);
}

#[test]
fn same_provider_and_model_are_skipped_before_codex_preflight() {
    let table = role_table(json!({
        "repairConfirmer": { "candidates": [
            { "provider": "codex", "model": "review-model", "effort": "high" }
        ] },
        "@sources": { "repairConfirmer": "args.models.repairConfirmer" }
    }));

    let error = resolve_repair_confirmer(&table, &repairer(), || {
        panic!("the repairer's model must not be preflighted")
    })
    .unwrap_err();

    assert!(error.contains("the same model as the repairer"), "{error}");
    assert!(error.contains("args.models.repairConfirmer"), "{error}");
}

#[test]
fn resolution_uses_table_order_and_can_choose_the_writers_model() {
    let mut table = role_table(json!({
        "writer": { "candidates": [
            { "provider": "codex", "model": "writer-model", "effort": "low" }
        ] },
        "repairConfirmer": { "candidates": [
            { "provider": "codex", "model": "review-model", "effort": "high" },
            { "provider": "claude", "model": "review-model", "effort": "high" },
            {
                "provider": "codex", "model": "writer-model", "effort": "high",
                "account": "untrusted-table-account"
            },
            { "provider": "codex", "model": "later-model", "effort": "high" }
        ] }
    }));
    table.insert(CLAUDE_ENTRY.into(), json!({ "enabled": false }));
    let mut probes = 0;
    let (selected, skipped) = resolve_repair_confirmer(&table, &repairer(), || {
        probes += 1;
        Ok(())
    })
    .unwrap();

    assert_eq!(probes, 1);
    assert_eq!(
        selected.to_json(),
        pick("codex", "writer-model", "high", "").to_json()
    );
    assert_eq!(skipped.len(), 2);
    assert!(skipped[0].contains("codex/review-model: the same model as the repairer"));
    assert!(skipped[1].contains("claude/review-model:"));
    assert!(skipped[1].contains("not enabled"));
}

#[test]
fn codex_availability_is_checked_once_and_refusal_keeps_candidate_reasons() {
    let table = role_table(json!({
        "repairConfirmer": { "candidates": [
            { "provider": "codex", "model": "first" },
            { "provider": "codex", "model": "second" }
        ] }
    }));
    let mut probes = 0;
    let error = resolve_repair_confirmer(&table, &repairer(), || {
        probes += 1;
        Err("fixture subscription unavailable".into())
    })
    .unwrap_err();

    assert_eq!(probes, 1);
    assert!(error.contains("codex/first: fixture subscription unavailable"));
    assert!(error.contains("codex/second: fixture subscription unavailable"));
}

#[test]
fn missing_empty_or_malformed_role_does_not_fall_back() {
    for input in [
        json!({}),
        json!({ "repairConfirmer": { "candidates": [] } }),
        json!({ "repairConfirmer": { "candidates": "invalid" } }),
    ] {
        let error = resolve_repair_confirmer(&role_table(input), &repairer(), || {
            panic!("no candidate may be inferred from another role")
        })
        .unwrap_err();
        assert!(error.contains(ROLE), "{error}");
    }
}

#[test]
fn pin_round_trips_the_claude_account_and_preserves_the_rest_of_the_run() {
    let mut actual = run();
    assert!(pinned_repair_confirmer(&actual).is_err());
    let selected = pick("claude", "review-model", "high", "claude-0123456789abcdef");

    pin_repair_confirmer(&mut actual, &selected).unwrap();
    let mut expected = run();
    expected["pair"][ROLE] = selected.to_json();
    expected[VERSION] = json!(1);
    assert_eq!(actual, expected);
    assert_eq!(
        pinned_repair_confirmer(&actual).unwrap().to_json(),
        selected.to_json()
    );

    pin_repair_confirmer(&mut actual, &selected).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn invalid_pick_or_run_is_refused_without_mutation() {
    for selected in [
        pick("codex", "review-model", "high", ""),
        pick("claude", "other-model", "high", ""),
        pick("codex", "other-model", "high", "unexpected-account"),
        pick("codex", "other-model", " ", ""),
        pick("codex", " ", "high", ""),
        pick("other", "other-model", "high", ""),
    ] {
        let mut actual = run();
        assert!(pin_repair_confirmer(&mut actual, &selected).is_err());
        assert_eq!(actual, run());
    }

    let selected = pick("codex", "writer-model", "high", "");
    let mut off = run();
    off["inputs"]["args"]["reviewRepair"] = json!(false);
    let mut bad_reviewer = run();
    bad_reviewer["pair"]["reviewer"]["model"] = json!(17);
    for mut actual in [off, bad_reviewer, json!({})] {
        let before = actual.clone();
        assert!(pin_repair_confirmer(&mut actual, &selected).is_err());
        assert_eq!(actual, before);
    }
}

#[test]
fn an_existing_valid_pin_cannot_change_effort_or_account() {
    let mut actual = run();
    let selected = pick("claude", "opus", "high", "claude-0123456789abcdef");
    pin_repair_confirmer(&mut actual, &selected).unwrap();
    let before = actual.clone();

    for conflict in [
        pick("claude", "opus", "medium", "claude-0123456789abcdef"),
        pick("claude", "opus", "high", "claude-fedcba9876543210"),
    ] {
        assert!(pin_repair_confirmer(&mut actual, &conflict).is_err());
        assert_eq!(actual, before);
    }
}

#[test]
fn read_back_and_repin_refuse_partial_or_corrupt_saved_pins() {
    let selected = pick("codex", "writer-model", "high", "");
    let mut valid = run();
    pin_repair_confirmer(&mut valid, &selected).unwrap();

    let mut no_version = valid.clone();
    no_version.as_object_mut().unwrap().remove(VERSION);
    let mut no_pick = valid.clone();
    no_pick["pair"].as_object_mut().unwrap().remove(ROLE);
    let mut old_version = valid.clone();
    old_version[VERSION] = json!(2);
    let mut string_version = valid.clone();
    string_version[VERSION] = json!("1");
    let mut wrong_effort_type = valid.clone();
    wrong_effort_type["pair"][ROLE]["effort"] = json!(false);
    let mut same_model = valid.clone();
    same_model["pair"][ROLE] = pick("codex", "review-model", "high", "").to_json();
    let mut no_claude_account = valid.clone();
    no_claude_account["pair"][ROLE] = pick("claude", "opus", "high", "").to_json();
    let mut off = valid;
    off["inputs"]["args"]["reviewRepair"] = json!(false);

    for mut actual in [
        no_version,
        no_pick,
        old_version,
        string_version,
        wrong_effort_type,
        same_model,
        no_claude_account,
        off,
    ] {
        let before = actual.clone();
        assert!(pinned_repair_confirmer(&actual).is_err(), "{actual}");
        assert!(pin_repair_confirmer(&mut actual, &selected).is_err());
        assert_eq!(actual, before);
    }
}

#[test]
fn shipped_ordinary_package_uses_the_selected_writing_and_review_efforts() {
    let shipped: Value = serde_json::from_str(include_str!("../../../../../models.json")).unwrap();
    let roles = &shipped["roles"];
    for (role, model, effort) in [
        ("writer", "gpt-6.1-terra", "low"),
        ("reviewer", "gpt-6.2-sol", "xhigh"),
        ("architect", "gpt-6.2-astra", "high"),
        ("repairConfirmer", "gpt-6.1-terra", "xhigh"),
    ] {
        assert_eq!(
            roles[role]["candidates"][0],
            json!({"provider": "codex", "model": model, "effort": effort}),
            "{role}"
        );
    }
}

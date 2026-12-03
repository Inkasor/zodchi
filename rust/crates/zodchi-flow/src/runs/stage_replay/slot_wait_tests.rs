use super::{parse_iso_ms, SlotWait};
use serde_json::{json, Value};

const FIRST: &str = "2026-12-03T00:00:00.000Z";
const CHANGED: &str = "2026-12-03T00:05:00.000Z";
const NOW: &str = "2026-12-03T00:07:00.000Z";

fn wait(at: &str, attempt: u32, reason: &str, held: u32) -> Value {
    json!({
        "kind": "waiting for the check slot",
        "step": "setup write (held by holder)",
        "checkStep": "setup write",
        "attempt": attempt,
        "at": at,
        "holder": "holder",
        "reason": reason,
        "lanesHeld": held,
        "laneCount": 1
    })
}

#[test]
fn slot_wait_uses_the_first_time_and_latest_reason_until_acquisition() {
    let first = wait(FIRST, 1, "all lanes busy", 1);
    let changed = wait(CHANGED, 1, "older waiter first", 0);
    let acquired = json!({"kind": "check slot acquired", "step": "setup write", "attempt": 1});
    let now = parse_iso_ms(NOW).unwrap();
    let mut active = SlotWait::default();

    active.advance(&first);
    active.advance(&changed);
    assert_eq!(
        active.text(now).as_deref(),
        Some("waiting for a check slot 7m · older waiter first · lanes held 0/1")
    );
    active.advance(&acquired);
    assert_eq!(active.text(now), None);
}

#[test]
fn a_new_attempt_gets_its_own_clock_and_legacy_rows_keep_their_rendering() {
    let first = wait(FIRST, 1, "all lanes busy", 1);
    let next = wait(CHANGED, 2, "all lanes busy", 1);
    let legacy = json!({
        "kind": "waiting for the check slot",
        "step": "setup write (held by holder)",
        "checkStep": "setup write",
        "attempt": 3,
        "at": CHANGED,
        "holder": "holder",
        "holderHome": null
    });
    let now = parse_iso_ms(NOW).unwrap();
    let mut active = SlotWait::default();

    active.advance(&first);
    active.advance(&next);
    assert_eq!(
        active.text(now).as_deref(),
        Some("waiting for a check slot 2m · all lanes busy · lanes held 1/1")
    );
    active.advance(&legacy);
    assert_eq!(active.text(now), None);
}

#[test]
fn maintenance_has_no_invented_occupancy_and_leaving_the_stage_clears_it() {
    let maintenance = json!({
        "kind": "waiting for the check slot",
        "step": "setup write",
        "checkStep": "setup write",
        "attempt": 1,
        "at": FIRST,
        "holder": null,
        "holderHome": null,
        "reason": "check slot maintenance",
        "lanesHeld": null,
        "laneCount": 1
    });
    let now = parse_iso_ms(NOW).unwrap();
    let mut active = SlotWait::default();

    active.advance(&maintenance);
    assert_eq!(
        active.text(now).as_deref(),
        Some("waiting for a check slot 7m · check slot maintenance")
    );
    active.clear();
    assert_eq!(active.text(now), None);
}

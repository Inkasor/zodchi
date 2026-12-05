use super::{brief, model_steps::check_draft_level};
use serde_json::json;
use zodchi_flow_engine::journal::ProjectLevel;

#[test]
fn brief_puts_one_declaration_after_the_marker_only_when_pinned() {
    let run = json!({"marker": "<!-- design-brief: fixture -->"});
    let draft = json!({"markdown": "  # Fixture\r\n\r\n## Checks\r\nCheck it.\r\n"});
    assert_eq!(
        brief(&run, &draft, None),
        "<!-- design-brief: fixture -->\n# Fixture\n\n## Checks\nCheck it.\n"
    );
    assert_eq!(
        brief(&run, &draft, Some(ProjectLevel::Enterprise)),
        "<!-- design-brief: fixture -->\nLevel: enterprise\n# Fixture\n\n## Checks\nCheck it.\n"
    );
}

#[test]
fn declaration_check_skips_unpinned_bodies_and_stops_at_the_first_declaration() {
    let rows = 256;
    for (level, first_declaration, budget) in [
        (None, Some(0), 0),
        (Some(ProjectLevel::Working), None, rows),
        (Some(ProjectLevel::Working), Some(72), 73),
    ] {
        let mut actual = 0;
        let lines = (0..rows).map(|index| {
            actual += 1;
            assert!(
                actual <= budget,
                "operation: draft lines inspected; rows: {rows}; actual: {actual}; budget: {budget}"
            );
            if Some(index) == first_declaration {
                "  Level: working"
            } else {
                "Explain what the project level means."
            }
        });
        let result = check_draft_level(level, lines);
        if level.is_some() && first_declaration.is_some() {
            assert_eq!(
                result.unwrap_err(),
                "The design draft must not contain a Level: declaration."
            );
        } else {
            result.unwrap();
        }
        assert_eq!(actual, budget);
    }
}

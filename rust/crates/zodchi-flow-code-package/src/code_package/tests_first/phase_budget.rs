use super::fixture_contract::{contract_manifest, ANCHOR, FORMATTED, ORIGINAL, SOURCE, TEST};
use super::{run_phases, FileImage, FileImages, Overlay};
use serde_json::json;
use zodchi_core::util::GatewayError;
use zodchi_flow_engine::verify::CONFIG;

const MISS: &str = "tests-first: fixture probe did not run exactly one passing test";

fn tree_id(number: usize) -> String {
    format!("{number:040x}")
}

fn exercise(probe: &str, expected_red: bool, budget: usize) {
    let mut manifest = contract_manifest(probe, &"1".repeat(40), &"2".repeat(40));
    if expected_red {
        manifest["frozen"][0]["checks"]["expectedRed"] = json!({
            "id": "prep.red",
            "test": "contract",
            "marker": "fixture marker"
        });
    }

    let bindings: Vec<_> = [
        ("format", "prep.format"),
        ("compile", "prep.compile"),
        ("lint", "prep.lint"),
        ("fixture", "prep.probe"),
        ("static", "prep.static"),
        ("expectedRed", "prep.red"),
    ]
    .into_iter()
    .map(|(role, id)| json!({"role": role, "id": id}))
    .collect();
    let image = FileImages::from([(
        SOURCE.to_string(),
        FileImage {
            mode: "100644".to_string(),
            bytes: ANCHOR.as_bytes().to_vec(),
        },
    )]);
    let red = Overlay::from([
        (TEST.to_string(), ORIGINAL.as_bytes().to_vec()),
        (CONFIG.to_string(), b"registered policy\n".to_vec()),
    ]);
    let stub = format!("{ANCHOR}pub fn answer() -> u32 {{ ::std::process::abort() }}\n");

    let mut proofs = 0;
    let mut roles = Vec::new();
    let mut trees = Vec::new();
    let outcome = run_phases(
        &manifest,
        &bindings,
        &image,
        red,
        |overlay| {
            proofs += 1;
            assert!(
                proofs <= budget,
                "operation=overlay_tree rows={} actual={proofs} budget={budget}",
                overlay.len()
            );
            Ok(tree_id(proofs))
        },
        |overlay, tree, phase| {
            let role = phase.binding["role"].as_str().unwrap();
            assert_eq!(phase.number, roles.len() + 1);
            roles.push(role.to_string());
            trees.push(tree.to_string());

            assert_eq!(overlay[CONFIG].as_slice(), b"registered policy\n");
            let is_format = role == "format";
            let expected_bytes = if is_format { ORIGINAL } else { FORMATTED };
            assert_eq!(overlay[TEST].as_slice(), expected_bytes.as_bytes());
            assert_eq!(phase.formatted, is_format.then_some(TEST));
            if matches!(role, "compile" | "lint" | "fixture") {
                assert_eq!(overlay[SOURCE].as_slice(), stub.as_bytes());
            } else {
                assert!(!overlay.contains_key(SOURCE));
            }

            let (test, marker) = match role {
                "fixture" => (Some(probe), None),
                "expectedRed" => (Some("contract"), Some("fixture marker")),
                _ => (None, None),
            };
            assert_eq!(phase.test, test);
            assert_eq!(phase.marker, marker);
            if role == "fixture" && probe == "missing_probe" {
                return Err(GatewayError(MISS.into()));
            }

            Ok((
                json!({"role": role, "inputTree": tree}),
                is_format.then(|| FORMATTED.as_bytes().to_vec()),
            ))
        },
    );

    assert_eq!(proofs, budget);
    let actual_roles: Vec<_> = roles.iter().map(String::as_str).collect();
    if probe == "missing_probe" {
        let Err(error) = outcome else {
            panic!("a failed fixture phase continued");
        };
        assert_eq!(error.0, MISS);
        assert_eq!(actual_roles, ["format", "compile", "lint", "fixture"]);
        assert_eq!(trees, [1, 2, 2, 2].map(tree_id));
    } else {
        let Ok(result) = outcome else {
            panic!("the phase sequence refused a valid fixture");
        };
        assert_eq!(
            actual_roles,
            [
                "format",
                "compile",
                "lint",
                "fixture",
                "static",
                "expectedRed"
            ]
        );
        assert_eq!(trees, [1, 2, 2, 2, 3, 3].map(tree_id));
        assert_eq!(result.tree, tree_id(3));
        assert_eq!(result.fixture_validation, "passed");
        assert_eq!(result.red[TEST].as_slice(), FORMATTED.as_bytes());
        assert!(!result.red.contains_key(SOURCE));
        assert_eq!(result.checks.len(), actual_roles.len());
        for (check, role) in result.checks.iter().zip(actual_roles) {
            assert_eq!(check["role"], role);
        }
    }
}

#[test]
fn proves_each_overlay_version_once_without_coalescing_phases() {
    exercise("fixture_probe", true, 3);
}

#[test]
fn fixture_refusal_never_proves_or_runs_the_static_input() {
    exercise("missing_probe", false, 2);
}

use serde_json::{json, Value};
use zodchi_core::util::sha256_hex;
use zodchi_flow_engine::verify::CONFIG;

pub(crate) const TEST: &str = "tests/contract.rs";
pub(crate) const SOURCE: &str = "src/lib.rs";
pub(crate) const ANCHOR: &str = "// public interface\n";
pub(crate) const INTERFACE: &str = "pub fn answer() -> u32;\n";
pub(crate) const ORIGINAL: &str = "\n#[test] fn fixture_probe(){ let path=std::path::Path::new(\"fixture\").join(\"item\"); assert_eq!(path.file_name().unwrap(), \"item\"); }\n\n#[test] fn contract(){ assert_eq!(fixture::answer(),42); }\n";
pub(crate) const FORMATTED: &str = "\
#[test]
fn fixture_probe() {
    let path = std::path::Path::new(\"fixture\").join(\"item\");
    assert_eq!(path.file_name().unwrap(), \"item\");
}

#[test]
fn contract() {
    assert_eq!(fixture::answer(), 42);
}
";

pub(crate) fn contract_manifest(probe: &str, policy_blob: &str, source_blob: &str) -> Value {
    json!({
        "version": 1,
        "frozen": [{
            "path": TEST, "artifact": "contract.rs", "sha256": sha256_hex(ORIGINAL),
            "prior": "absent",
            "target": {
                "kind": "integration", "manifest": "Cargo.toml",
                "package": "fixture", "name": "contract"
            },
            "checks": {
                "format": "prep.format", "compile": "prep.compile", "lint": "prep.lint",
                "fixture": {"id": "prep.probe", "test": probe}
            }
        }],
        "registrations": [{
            "kind": "policy", "path": CONFIG, "prior": policy_blob,
            "entries": [{"area": "src/", "loopId": "fixture.unit", "test": TEST}]
        }],
        "interface": {
            "text": INTERFACE,
            "scratch": [{
                "path": SOURCE, "prior": source_blob, "anchor": ANCHOR, "text": INTERFACE,
                "bodies": [{"line": 1, "body": "{ ::std::process::abort() }"}]
            }]
        },
        "static": "prep.static"
    })
}

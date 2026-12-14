//! User-facing demonstration, with independent checks of both attempts.
use crate::lab::*;
use serde_json::{json, Value};
use std::path::PathBuf;

fn result(l: &Lab, args: &[&str]) -> Out {
    if std::env::var_os("ZODCHI_E2E_PREFIX").is_some() {
        let mut argv = vec!["demo"];
        argv.extend_from_slice(args);
        return l.cli(&argv);
    }
    let root = std::env::var_os("ZODCHI_E2E_PACKAGE")
        .map(PathBuf::from)
        .unwrap_or_else(source);
    let mut c = l.product("node");
    c.arg(root.join("scripts/project-demo.mjs")).args(args);
    l.launch(&mut c, &[])
}

pub fn run() {
    scenario(
        "Delivery at the exact boundary rejects one change and accepts the other",
        &[601],
        || {
            let l = Lab::new();
            let data = result(&l, &["--json"]).ok_json();
            let base = data["base"].as_str().unwrap();
            assert!(matches!(base.len(), 40 | 64) && base.bytes().all(|b| b.is_ascii_hexdigit()));
            let rows = data["runs"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            for (r, op, code) in [(&rows[0], ">", 1), (&rows[1], ">=", 0)] {
                assert_eq!(r["op"], op);
                assert_eq!(r["status"], code);
                assert_eq!(r["head"], base);
                assert_eq!(r["clean"], true);
                let p = &r["receipt"];
                assert_eq!(p["base"], base);
                assert_eq!(p["ok"], code == 0);
                assert_eq!(
                    p.get("failure"),
                    Some(&if code == 0 {
                        Value::Null
                    } else {
                        json!("checks")
                    })
                );
                assert_eq!(p["checks"][0]["code"], code);
                for key in ["model", "commit"] {
                    assert_eq!(p.get(key), Some(&Value::Null));
                }
                assert_eq!(p["cleanup"], true);
            }
        },
    );
    scenario("The default demo still speaks to a person", &[602], || {
        let l = Lab::new();
        let out = result(&l, &[]);
        for word in ["4999", "5000", "5001", "отклонена", "пройдена"] {
            assert!(out.ok().stdout.contains(word), "{word}: {}", out.stdout);
        }
    });
}

//! Exercise the actual synchronization command and its native client adapter.
use crate::lab::*;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const OLD: &str = "1.0.14";
const NEW: &str = "1.0.15";
const PLUGIN: &str = "plugins/zodchi";
const CATALOGS: [&str; 2] = [
    ".agents/plugins/marketplace.json",
    ".claude-plugin/marketplace.json",
];

fn release(root: &Path, version: &str) {
    plugin_client::mirror(&source().join(PLUGIN), &root.join(PLUGIN));
    for catalog in CATALOGS {
        let path = source().join(catalog);
        assert!(path.symlink_metadata().unwrap().file_type().is_file());
        put(root.join(catalog), read(path));
    }
    for file in [
        "plugin.json",
        ".codex-plugin/plugin.json",
        ".claude-plugin/plugin.json",
    ] {
        let path = root.join(PLUGIN).join(file);
        let mut data = json_file(&path);
        data["version"] = json!(version);
        put(path, data.to_string());
    }
}
fn installed(version: &str) -> Value {
    json!({"enabled":true,"version":version})
}
struct Client {
    l: Lab,
    name: &'static str,
    old: PathBuf,
    new: PathBuf,
    legacy: PathBuf,
    state: PathBuf,
}
impl Client {
    fn new(name: &'static str) -> Self {
        let l = Lab::new();
        let (old, new, legacy) = (
            l.path(OLD),
            l.path(NEW),
            l.home.join("legacy/zodchi-marketplace"),
        );
        release(&old, OLD);
        release(&new, NEW);
        for file in [
            "project-skills",
            "project-skill-client",
            "tool-doctor",
            "tool-slots",
            "tool-catalog",
            "tool-entry",
        ] {
            let rel = format!("scripts/{file}.mjs");
            put(new.join(&rel), read(source().join(&rel)));
        }
        let state = l.home.join("client-state.json");
        Self {
            l,
            name,
            old,
            new,
            legacy,
            state,
        }
    }
    fn prepare(&self, source: Option<&Path>, plugin: Value, fail: &str) {
        put(
            &self.state,
            json!({"name":self.name,"source":source,"plugin":plugin,"calls":[],"fail":fail})
                .to_string(),
        );
    }
    fn cache(&self) -> PathBuf {
        self.l
            .home
            .join("plugins/cache/zodchi-local/zodchi")
            .join(NEW)
    }
    fn run(&self, install: bool, legacy: bool, expected: &str) {
        let mut c = self.l.product("node");
        let bin = std::env::current_exe().unwrap();
        c.arg(self.new.join("scripts/project-skills.mjs"))
            .arg(self.name)
            .env("ZODCHI_CODEX_BIN", &bin)
            .env("ZODCHI_CLAUDE_BIN", &bin)
            .env("CODEX_HOME", &self.l.home)
            .env("CLAUDE_CONFIG_DIR", &self.l.home)
            .env(
                "ZODCHI_HOME",
                if legacy {
                    self.legacy.parent().unwrap()
                } else {
                    &self.l.store
                },
            );
        if install {
            c.arg("--install");
        }
        let out = self.l.launch(&mut c, &[]);
        if expected.starts_with("E_") {
            assert_eq!(out.fail().code, 1);
            assert_eq!(
                serde_json::from_str::<Value>(out.stderr.trim()).unwrap(),
                json!({"name":self.name,"error":expected})
            );
        } else {
            assert_eq!(
                out.ok_json(),
                json!({"name":self.name,"version":NEW,"status":expected})
            );
        }
    }
    fn verify(&self, source: Option<&Path>, plugin: Value, actions: &[&str]) {
        let state = json_file(&self.state);
        assert_eq!(state["calls"], json!(actions));
        assert_eq!(state["plugin"], plugin);
        if let Some(path) = source {
            assert_eq!(
                fs::canonicalize(state["source"].as_str().unwrap()).unwrap(),
                fs::canonicalize(path).unwrap()
            );
        } else {
            assert!(state["source"].is_null());
        }
    }
    fn fresh(&self) -> bool {
        let skill = "skills/zodchi-brief/SKILL.md";
        fs::read(self.cache().join(skill)).ok()
            == Some(fs::read(self.new.join(PLUGIN).join(skill)).unwrap())
    }
}
pub fn run() {
    for (name, base, upgrade) in [("codex", 312, 309), ("claude", 323, 310)] {
        let switched: &[&str] = if name == "codex" {
            &["removeSource", "addSource", "update"]
        } else {
            &["addSource", "update"]
        };
        let case = |id: u16, title: &str, body: &dyn Fn(&Client)| {
            scenario(&format!("{name} {title}"), &[id], || {
                body(&Client::new(name))
            })
        };
        case(upgrade, "upgrade enabled plugin", &|p| {
            p.prepare(Some(&p.old), installed(OLD), "");
            p.run(false, false, "updated");
            p.verify(Some(&p.new), installed(NEW), switched);
            assert!(p.fresh());
        });
        if name == "codex" {
            case(311, "roll back new source on failed install", &|p| {
                p.prepare(None, Value::Null, "install");
                p.run(true, false, "E_SYNC");
                p.verify(None, Value::Null, &["addSource", "install", "removeSource"]);
            });
        }
        case(base, "do not add absent plugin", &|p| {
            for src in [None, Some(p.old.as_path())] {
                p.prepare(src, Value::Null, "");
                p.run(false, false, "missing");
                p.verify(src, Value::Null, &[]);
            }
        });
        case(base + 1, "leave disabled plugin alone", &|p| {
            let disabled = json!({"enabled":false,"version":OLD});
            p.prepare(Some(&p.old), disabled.clone(), "");
            p.run(false, false, "disabled");
            p.verify(Some(&p.old), disabled.clone(), &[]);
            p.run(true, false, "E_DISABLED");
            p.verify(Some(&p.old), disabled, &[]);
        });
        case(base + 2, "explicit install", &|p| {
            p.prepare(None, Value::Null, "");
            p.run(true, false, "installed");
            p.verify(Some(&p.new), installed(NEW), &["addSource", "install"]);
        });
        case(base + 3, "refuse foreign folder", &|p| {
            p.prepare(Some(&p.l.tools), installed(OLD), "");
            p.run(false, false, "E_FOREIGN_SOURCE");
            p.verify(Some(&p.l.tools), installed(OLD), &[]);
        });
        case(base + 4, "restore old source after failed update", &|p| {
            p.prepare(Some(&p.old), installed(OLD), "update");
            p.run(false, false, "E_SYNC");
            let restore: &[&str] = if name == "codex" {
                &["removeSource", "addSource"]
            } else {
                &["addSource"]
            };
            p.verify(Some(&p.old), installed(OLD), &[switched, restore].concat());
        });
        case(base + 5, "idempotent current release", &|p| {
            plugin_client::mirror(&p.new.join(PLUGIN), &p.cache());
            p.prepare(Some(&p.new), installed(NEW), "");
            for _ in 0..2 {
                p.run(false, false, "current");
                p.verify(Some(&p.new), installed(NEW), &[]);
            }
        });
        case(base + 6, "refuse downgrade", &|p| {
            p.prepare(Some(&p.old), installed("1.0.16"), "");
            p.run(false, false, "E_DOWNGRADE");
            p.verify(Some(&p.old), installed("1.0.16"), &[]);
        });
        for (n, fail) in ["", "cache"].into_iter().enumerate() {
            case(
                base + 7 + n as u16,
                if n == 0 {
                    "refresh stale cache"
                } else {
                    "report stale cache after update"
                },
                &|p| {
                    plugin_client::mirror(&p.new.join(PLUGIN), &p.cache());
                    put(p.cache().join("skills/zodchi-brief/SKILL.md"), "old");
                    p.prepare(Some(&p.new), installed(NEW), fail);
                    p.run(false, false, if n == 0 { "updated" } else { "E_VERIFY" });
                    p.verify(Some(&p.new), installed(NEW), &["update"]);
                    assert_eq!(p.fresh(), n == 0);
                },
            );
        }
        case(
            base + 9,
            "reject unrelated marketplace in version folder",
            &|p| {
                let sibling = p.l.path("1.0.13");
                release(&sibling, "1.0.13");
                fs::create_dir_all(sibling.join("plugins/other")).unwrap();
                for (file, entry) in CATALOGS.into_iter().zip([
                    json!({"source":"local","path":"./plugins/other"}),
                    json!("./plugins/other"),
                ]) {
                    put(
                        sibling.join(file),
                        json!({"name":"other-local","plugins":[{"name":"other","source":entry}]})
                            .to_string(),
                    );
                }
                p.prepare(Some(&sibling), installed(OLD), "");
                p.run(false, false, "E_FOREIGN_MARKETPLACE");
                p.verify(Some(&sibling), installed(OLD), &[]);
            },
        );
        case(
            base + 10,
            "only migrate an explicitly known legacy store",
            &|p| {
                release(&p.legacy, OLD);
                p.prepare(Some(&p.legacy), installed(OLD), "");
                p.run(false, false, "E_FOREIGN_SOURCE");
                p.verify(Some(&p.legacy), installed(OLD), &[]);
                p.run(false, true, "updated");
                p.verify(Some(&p.new), installed(NEW), switched);
            },
        );
    }
}

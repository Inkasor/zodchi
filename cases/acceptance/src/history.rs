use crate::lab::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HINT: &str = "checked patch awaiting explicit transfer, not applied";
const USAGE: &str = "history: usage project history [UUID [--patch]]";

fn sha(data: impl AsRef<[u8]>) -> String {
    Sha256::digest(data.as_ref())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn uuid() -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let h = sha(format!(
        "{}-{n}-{:?}",
        std::process::id(),
        SystemTime::now()
    ));
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}
type PatchFixture = (Value, fn(&mut Value));
fn canon(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut names: Vec<&String> = map.keys().collect();
            names.sort();
            Value::Object(
                names
                    .into_iter()
                    .map(|k| (k.clone(), canon(&map[k.as_str()])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canon).collect()),
        other => other.clone(),
    }
}
fn merge(mut base: Value, over: &Value) -> Value {
    for (k, v) in over.as_object().unwrap() {
        base[k.as_str()] = v.clone();
    }
    base
}
pub(crate) fn fixture() -> Lab {
    let l = Lab::new();
    l.init();
    l.write("app/greet.js", GREET);
    let check = json!({"name":"unit","argv":["node","--version"],"timeoutMs":60000});
    l.write(
        PROFILE,
        json!({"version":1,"name":"work","files":["app/greet.js"],"checks":[check]}).to_string(),
    );
    l.commit();
    l
}
fn run_cli(l: &Lab, args: &[&str]) -> Out {
    let mut c = l.cli_cmd(args);
    c.env("PATH", l.minimal_path());
    l.launch(&mut c, &[])
}
fn hist(l: &Lab, args: &[&str]) -> Out {
    run_cli(l, &[&["project", "history"][..], args].concat())
}
fn read_hist(l: &Lab, args: &[&str]) -> Value {
    hist(l, args).ok_json()
}
fn detail(l: &Lab, key: &str) -> Value {
    read_hist(l, &[key])["session"].clone()
}
fn guide(l: &Lab) -> Value {
    let out = run_cli(l, &["project", "guide"]);
    out.ok();
    assert!(!out.stdout.contains("MARKER"));
    out.json()
}
fn real(path: &Path) -> String {
    let s = fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    if cfg!(windows) {
        s.strip_prefix(r"\\?\").map(String::from).unwrap_or(s)
    } else {
        s
    }
}
pub(crate) fn store(l: &Lab) -> PathBuf {
    l.store
        .join("project-staged")
        .join(&sha(real(&l.repo))[..16])
}
pub(crate) fn session(store: &Path, data: Value, identity: Value, done: bool) -> String {
    let base = json!({"base":"a".repeat(40),"profilePath":"profile.json","profileHash":"c".repeat(64),"goalHash":"d".repeat(64)});
    let id = merge(base, &identity);
    let key = uuid();
    let root = store.join(format!("state-{key}"));
    fs::create_dir_all(root.join("files")).unwrap();
    let checksum = sha(canon(&json!([id, data])).to_string());
    put(
        root.join("state.json"),
        json!({"identity":id,"data":data,"checksum":checksum}).to_string(),
    );
    put(
        root.join("lock.1"),
        json!({"pid":1,"host":"HOSTMARKER"}).to_string(),
    );
    if done {
        put(root.join("lock.1.done"), "");
    }
    key
}
fn add(l: &Lab, data: Value) -> String {
    session(&store(l), data, json!({}), true)
}
fn add_work(l: &Lab, data: Value) -> String {
    session(&store(l), data, json!({"work":true}), true)
}
fn plan() -> Value {
    json!({"steps":["GOALMARKER step"]})
}
fn written() -> Value {
    json!({"file":"FILEMARKER.json","patchHash":"b".repeat(64),
        "receipt":{"patch":"PATCHMARKER","checks":[{"name":"unit","code":0,"file":"FILEMARKER.js"}]}})
}
fn approved() -> Value {
    json!({"approved":true,"findings":[]})
}
fn edits() -> Value {
    json!([{"file":"a.js","old":"one","new":"two"}])
}
fn full_patch() -> Value {
    json!({"edits":edits(),"create":[{"file":"b.js","content":"three"}]})
}
fn keep(_: &mut Value) {}
fn skip(data: &mut Value) {
    data.as_object_mut().unwrap().remove("review");
    data["skippedReview"] = json!(true);
}
fn patch_session(
    l: &Lab,
    identity: Value,
    envelope: Value,
    patch: Value,
    text: Option<&str>,
    change: fn(&mut Value),
) -> (String, PathBuf) {
    let hash = sha(patch.to_string());
    let base = json!({"version":1,"base":"a".repeat(40),"profileHash":"c".repeat(64),"patch":patch,"hash":hash,
        "goal":"GOALMARKER","secret":"SECRETMARKER"});
    let bytes = text
        .map(String::from)
        .unwrap_or_else(|| merge(base, &envelope).to_string());
    let name = format!("patch-{}.json", uuid());
    let receipt = json!({"ok":true,"checks":[{"name":"unit","code":0}],"error":"ERRORMARKER"});
    let mut data = json!({"plan":plan(),"review":approved(),
        "write":{"file":name,"patchHash":sha(&bytes),"receipt":receipt}});
    change(&mut data);
    let key = session(&store(l), data, identity, true);
    let file = store(l)
        .join(format!("state-{key}"))
        .join("files")
        .join(name);
    put(&file, bytes);
    (key, file)
}
fn ready_patch(l: &Lab) -> (String, PathBuf) {
    patch_session(l, json!({}), json!({}), full_patch(), None, keep)
}
fn refused(l: &Lab, key: &str, reason: &str) {
    let out = hist(l, &[key, "--patch"]);
    out.fail();
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr
            .contains(&format!("history: patch unavailable: {reason}")),
        "wrong refusal, wanted {reason}"
    );
}
fn bad_usage(l: &Lab, args: &[&str]) {
    let out = hist(l, args);
    out.fail();
    assert_eq!(out.stdout, "");
    assert!(out.stderr.contains(USAGE));
}
fn no_leak(text: &str, l: &Lab) {
    assert!(!text.contains("MARKER"));
    for path in [l.dir.to_string_lossy().into_owned(), real(&l.dir)] {
        let quoted = Value::from(path).to_string();
        assert!(!text.contains(&quoted[1..quoted.len() - 1]));
    }
}
fn snap(dir: &Path) -> Vec<String> {
    let mut items: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    items.sort_by_key(|e| e.file_name());
    let mut out = Vec::new();
    for item in items {
        let path = item.path();
        if item.file_type().unwrap().is_dir() {
            out.push(path.display().to_string());
            out.extend(snap(&path));
        } else {
            out.push(format!(
                "{} {}",
                path.display(),
                sha(fs::read(&path).unwrap())
            ));
        }
    }
    out
}
fn snapshots(l: &Lab) -> [Vec<String>; 2] {
    [snap(&l.store), snap(&l.repo.join(".git"))]
}
pub(crate) fn link_dir(l: &Lab, target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        let mut c = l.command("pwsh.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:LINK_PATH -Target $env:LINK_TARGET | Out-Null"])
            .env("LINK_PATH", link)
            .env("LINK_TARGET", target);
        execute(&mut c, &[]).ok();
    }
    #[cfg(unix)]
    {
        let _ = l;
        std::os::unix::fs::symlink(target, link).unwrap();
    }
}
fn dated(path: &Path, text: &str, secs: u64) {
    put(path, text);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}
fn row<'a>(items: &'a Value, key: &str) -> &'a Value {
    items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == key)
        .expect("session not listed")
}
fn names(value: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    names.sort_unstable();
    names
}

pub fn run() {
    scenario("history: missing store stays missing", &[197], || {
        let l = fixture();
        fs::remove_dir(&l.store).unwrap();
        assert_eq!(
            read_hist(&l, &[]),
            json!({"sessions":[],"receipts":{"items":[],"corrupt":0}})
        );
        assert!(!l.store.exists());
    });
    scenario("history: list and detail correlate by UUID", &[198], || {
        let l = fixture();
        let key = add(
            &l,
            json!({"plan":plan(),"write":written(),"review":{"approved":true,"findings":["ERRORMARKER"]},
                "planJob":{"key":uuid(),"usage":{"input":5,"note":"GOALMARKER"}}}),
        );
        assert_eq!(read_hist(&l, &[])["sessions"][0]["key"], key);
        let out = hist(&l, &[&key]);
        out.ok();
        assert!(!out.stdout.contains("MARKER"));
        let found = out.json()["session"].clone();
        assert_eq!(found["base"], "a".repeat(40));
        assert_eq!(found["profilePath"], "profile.json");
        assert_eq!(found["review"], json!({"approved":true,"findingsCount":1}));
        assert_eq!(found["planJob"]["usage"], json!({"input":5}));
        assert_eq!(found["write"]["checks"], json!([{"name":"unit","code":0}]));
        let missing = uuid();
        assert_eq!(
            detail(&l, &missing),
            json!({"key":missing,"status":"missing"})
        );
    });
    scenario("history: stage and next action", &[199], || {
        let l = fixture();
        let (p, w, r) = (plan(), written(), approved());
        let cases = [
            (json!({}), "none", "plan"),
            (json!({"plan":p}), "plan", "write"),
            (json!({"plan":p,"write":w}), "write", "review"),
            (
                json!({"plan":p,"write":w,"review":{"approved":false,"findings":[]}}),
                "review",
                "rejected",
            ),
            (
                json!({"plan":p,"write":w,"review":r}),
                "review",
                "commit (--commit)",
            ),
            (
                json!({"plan":p,"write":w,"review":r,"commit":"e".repeat(40)}),
                "commit",
                "none",
            ),
        ];
        for (data, stage, next) in cases {
            let found = detail(&l, &add(&l, data));
            assert_eq!(found["stage"], stage);
            assert_eq!(found["nextAction"], next);
        }
    });
    scenario(
        "history: work failures, cancellation and unapplied patch",
        &[200],
        || {
            let l = fixture();
            let unit = json!([{"name":"unit","code":1}]);
            let data = json!({"plan":plan(),"write":written(),"skippedReview":true,"baseline":{"checks":unit}});
            let skipped = detail(&l, &add_work(&l, data));
            assert_eq!(skipped["mode"], "work");
            assert_eq!(skipped["nextAction"], "transfer");
            assert_eq!(skipped["transfer"], HINT);
            assert_eq!(skipped["baseline"], json!({"recorded":true,"checks":unit}));
            let data = json!({"plan":plan(),"workFailure":{"phase":"write","checks":unit}});
            let failed = detail(&l, &add_work(&l, data));
            assert_eq!(failed["nextAction"], "fix-and-resume");
            assert_eq!(failed["failure"], json!({"phase":"write","checks":unit}));
            let data = json!({"plan":plan(),"write":written(),"cancelled":true});
            let cancelled = detail(&l, &add_work(&l, data));
            assert_eq!(cancelled["status"], "cancelled");
            assert_eq!(cancelled["nextAction"], "none");
            assert!(cancelled.get("transfer").is_none());
        },
    );
    scenario("history: corrupt state is reported", &[201], || {
        let l = fixture();
        let (broken, changed) = (add(&l, json!({})), add(&l, json!({})));
        put(
            store(&l).join(format!("state-{broken}")).join("state.json"),
            "{ERRORMARKER",
        );
        let file = store(&l)
            .join(format!("state-{changed}"))
            .join("state.json");
        let mut saved = json_file(&file);
        saved["data"] = json!({"plan":plan()});
        put(&file, saved.to_string());
        for key in [broken, changed] {
            assert_eq!(detail(&l, &key), json!({"key":key,"status":"corrupt"}));
        }
        assert_eq!(read_hist(&l, &[])["sessions"].as_array().unwrap().len(), 2);
    });
    scenario("history: unreleased lock is not active", &[202], || {
        let l = fixture();
        let key = session(&store(&l), json!({"plan":plan()}), json!({}), false);
        let found = detail(&l, &key);
        assert_eq!(found["lock"], "unreleased");
        assert_eq!(found["lockNote"], "may be running or interrupted");
    });
    scenario("history: invalid arguments are refused", &[203], || {
        let l = fixture();
        let (a, b) = (uuid(), uuid());
        let cases: [&[&str]; 2] = [&["nope"], &[&a, &b]];
        for args in cases {
            bad_usage(&l, args);
        }
    });
    scenario(
        "history: linked state and receipts are rejected",
        &[204],
        || {
            let l = fixture();
            let outside = l.dir.join("outside");
            let key = session(&outside, json!({"plan":plan()}), json!({}), true);
            fs::create_dir_all(store(&l)).unwrap();
            let name = format!("state-{key}");
            link_dir(&l, &outside.join(&name), &store(&l).join(&name));
            link_dir(&l, &outside, &l.repo.join(".git/zodchi-project"));
            let result = read_hist(&l, &[&key]);
            assert_eq!(
                result["session"],
                json!({"key":key,"status":"rejected-link"})
            );
            assert_eq!(result["receipts"]["status"], "rejected-link");
        },
    );
    scenario(
        "history: receipts are bounded, filtered and read only",
        &[205],
        || {
            let l = fixture();
            session(
                &store(&l),
                json!({"plan":plan(),"write":written()}),
                json!({}),
                false,
            );
            let dir = l.repo.join(".git").join("zodchi-project");
            fs::create_dir(&dir).unwrap();
            for i in 0..25u64 {
                let value = json!({"kind":"run","phase":"write","goal":"GOALMARKER","patch":"PATCHMARKER",
                "error":"ERRORMARKER","file":"FILEMARKER.js","host":"HOSTMARKER",
                "checks":[{"name":"unit","code":0,"output":"ERRORMARKER"}],"totals":{"tokens":i},
                "usage":{"input":1,"note":"GOALMARKER"}});
                dated(
                    &dir.join(format!("run-{i}.json")),
                    &value.to_string(),
                    1000 + i,
                );
            }
            let before = snapshots(&l);
            let out = hist(&l, &[]);
            out.ok();
            assert!(!out.stdout.contains("MARKER"));
            let result = out.json();
            let items = result["receipts"]["items"].as_array().unwrap();
            assert_eq!(items.len(), 20);
            assert_eq!(
                items[0],
                json!({"kind":"run","phase":"write","phases":null,"checks":[{"name":"unit","code":0}],
                "totals":{"tokens":24},"usage":{"input":1}})
            );
            assert_eq!(snapshots(&l), before);
            dated(&dir.join("broken.json"), "{ERRORMARKER", 2000);
            assert_eq!(read_hist(&l, &[])["receipts"]["corrupt"], 1);
        },
    );
    scenario(
        "history: allowlisted work options and writer usage",
        &[206],
        || {
            let l = fixture();
            let mut write = written();
            write["receipt"]["usage"] = json!({"input":3,"output":4,"note":"GOALMARKER"});
            let work = json!({"prove":"unit","review":false,"regression":false,"extra":"GOALMARKER","file":"FILEMARKER.js"});
            let key = session(
                &store(&l),
                json!({"plan":plan(),"write":write}),
                json!({"work":work}),
                true,
            );
            let out = hist(&l, &[&key]);
            out.ok();
            no_leak(&out.stdout, &l);
            let found = out.json()["session"].clone();
            assert_eq!(found["mode"], "work");
            assert_eq!(
                found["workOptions"],
                json!({"prove":"unit","review":false,"regression":false})
            );
            assert_eq!(found["write"]["usage"], json!({"input":3,"output":4}));
            assert!(read_hist(&l, &[])["sessions"][0]
                .get("workOptions")
                .is_none());
            let bare = add_work(&l, json!({"plan":plan()}));
            assert_eq!(detail(&l, &bare).get("workOptions"), Some(&Value::Null));
        },
    );
    scenario(
        "history: receipt modes without extra fields",
        &[207],
        || {
            let l = fixture();
            let dir = l.repo.join(".git").join("zodchi-project");
            fs::create_dir(&dir).unwrap();
            for (mode, phase, time) in [
                ("check", "baseline", 3000),
                ("apply", "apply", 2000),
                ("bogus", "write", 1000),
            ] {
                let value = json!({"mode":mode,"phase":phase,"key":uuid(),"usage":{"input":2,"note":"GOALMARKER"},
                "checks":[{"name":"unit","code":0,"output":"ERRORMARKER"}],"file":"FILEMARKER.js"});
                dated(&dir.join(format!("{mode}.json")), &value.to_string(), time);
            }
            let out = hist(&l, &[]);
            out.ok();
            no_leak(&out.stdout, &l);
            let expected = |kind: Value, phase: &str| json!({"kind":kind,"phase":phase,"phases":null,"checks":[{"name":"unit","code":0}],"totals":null,"usage":{"input":2}});
            assert_eq!(
                out.json()["receipts"]["items"],
                json!([
                    expected(json!("check"), "baseline"),
                    expected(json!("apply"), "apply"),
                    expected(Value::Null, "write")
                ])
            );
        },
    );
    scenario(
        "history: prove is only a lower-case check name",
        &[208],
        || {
            let l = fixture();
            for (prove, expected) in [
                (json!("unit"), json!("unit")),
                (json!(true), Value::Null),
                (json!("Unit"), Value::Null),
                (json!("bad/name"), Value::Null),
                (Value::Null, Value::Null),
            ] {
                let identity = json!({"work":{"prove":prove,"review":true,"regression":false}});
                let key = session(&store(&l), json!({"plan":plan()}), identity, true);
                assert_eq!(
                    detail(&l, &key)["workOptions"],
                    json!({"prove":expected,"review":true,"regression":false})
                );
            }
        },
    );
    scenario("history: transfer hint needs a decision", &[209], || {
        let l = fixture();
        let (p, w, r) = (plan(), written(), approved());
        let no = json!({"approved":false,"findings":[]});
        let cases = [
            (json!({"plan":p,"write":w}), false, None),
            (json!({"plan":p,"write":w}), true, None),
            (json!({"plan":p,"write":w,"review":no}), false, None),
            (
                json!({"plan":p,"write":w,"review":no,"skippedReview":true}),
                true,
                None,
            ),
            (
                json!({"plan":p,"write":w,"skippedReview":true}),
                false,
                None,
            ),
            (
                json!({"plan":p,"write":w,"skippedReview":true}),
                true,
                Some(HINT),
            ),
            (json!({"plan":p,"write":w,"review":r}), false, Some(HINT)),
            (json!({"plan":p,"write":w,"review":r}), true, Some(HINT)),
        ];
        for (data, work, expected) in cases {
            let key = if work {
                add_work(&l, data)
            } else {
                add(&l, data)
            };
            assert_eq!(
                detail(&l, &key).get("transfer").cloned(),
                expected.map(Value::from)
            );
        }
        let key = add(&l, json!({"plan":p,"write":w}));
        assert_eq!(detail(&l, &key)["nextAction"], "review");
    });
    scenario(
        "history: explicit patch shows only checked edits",
        &[210],
        || {
            let l = fixture();
            fs::create_dir(l.repo.join(".git").join("zodchi-project")).unwrap();
            let mut noted = full_patch();
            noted["note"] = json!("SECRETMARKER");
            let staged = patch_session(&l, json!({}), json!({}), noted.clone(), None, keep).0;
            let work = json!({"work":{"prove":"unit","review":false,"regression":false}});
            let skipped = patch_session(&l, work, json!({}), noted, None, skip).0;
            let only = json!({"edits":edits()});
            let bare = patch_session(&l, json!({}), json!({}), only.clone(), None, keep).0;
            let before = snapshots(&l);
            for (key, expected) in [
                (&staged, full_patch()),
                (&skipped, full_patch()),
                (&bare, only),
            ] {
                let out = hist(&l, &[key, "--patch"]);
                out.ok();
                no_leak(&out.stdout, &l);
                let result = out.json();
                assert_eq!(names(&result), ["patch", "session"]);
                assert_eq!(result["session"]["key"], *key);
                assert_eq!(result["patch"], expected);
            }
            assert!(read_hist(&l, &[&staged]).get("patch").is_none());
            assert_eq!(snapshots(&l), before);
        },
    );
    scenario(
        "history: patch refuses unready and untrusted files",
        &[211],
        || {
            let l = fixture();
            refused(&l, &uuid(), "session not found");
            let unready: [PatchFixture; 7] = [
                (json!({}), |d| d["write"]["receipt"]["ok"] = json!(false)),
                (json!({}), |d| {
                    d["write"]["receipt"].as_object_mut().unwrap().remove("ok");
                }),
                (json!({}), |d| d["cancelled"] = json!(true)),
                (json!({}), |d| d["review"]["approved"] = json!(false)),
                (json!({}), |d| {
                    d.as_object_mut().unwrap().remove("review");
                }),
                (json!({}), skip),
                (json!({"work":true}), |d| {
                    d["review"]["approved"] = json!(false);
                    d["skippedReview"] = json!(true);
                }),
            ];
            for (identity, change) in unready {
                let key = patch_session(&l, identity, json!({}), full_patch(), None, change).0;
                refused(&l, &key, "not ready");
            }
            let invalid: [PatchFixture; 3] = [
                (json!({}), |d| d["write"]["file"] = json!("FILEMARKER.json")),
                (json!({}), |d| {
                    let name = format!("../{}", d["write"]["file"].as_str().unwrap());
                    d["write"]["file"] = json!(name);
                }),
                (json!({"pad":"x".repeat(1 << 20)}), keep),
            ];
            for (envelope, change) in invalid {
                let key = patch_session(&l, json!({}), envelope, full_patch(), None, change).0;
                refused(&l, &key, "file invalid");
            }
            let (key, file) = ready_patch(&l);
            fs::remove_file(file).unwrap();
            refused(&l, &key, "file invalid");
            let (key, file) = ready_patch(&l);
            put(&file, format!("{} ", read(&file)));
            refused(&l, &key, "hash mismatch");
            for (envelope, patch, text) in [
                (json!({"hash":"e".repeat(64)}), full_patch(), None),
                (json!({"base":"f".repeat(40)}), full_patch(), None),
                (json!({"profileHash":"f".repeat(64)}), full_patch(), None),
                (json!({"version":2}), full_patch(), None),
                (json!({}), json!({"edits":"SECRETMARKER"}), None),
                (json!({}), full_patch(), Some("{ERRORMARKER")),
            ] {
                let key = patch_session(&l, json!({}), envelope, patch, text, keep).0;
                refused(&l, &key, "envelope mismatch");
            }
            let broken = ready_patch(&l).0;
            put(
                store(&l).join(format!("state-{broken}")).join("state.json"),
                "{ERRORMARKER",
            );
            refused(&l, &broken, "session not found");
            let cases: [&[&str]; 3] = [
                &["--patch"],
                &[&broken, "--PATCH"],
                &[&broken, "--patch", "x"],
            ];
            for args in cases {
                bad_usage(&l, args);
            }
        },
    );
    scenario(
        "history: hard-linked patch file is rejected",
        &[212],
        || {
            let l = fixture();
            let (key, file) = ready_patch(&l);
            fs::hard_link(file, l.dir.join("second")).unwrap();
            refused(&l, &key, "file invalid");
        },
    );
    scenario(
        "history: linked files directory is rejected",
        &[213],
        || {
            let l = fixture();
            let (key, file) = ready_patch(&l);
            let files = file.parent().unwrap();
            let outside = l.dir.join("outside");
            fs::rename(files, &outside).unwrap();
            link_dir(&l, &outside, files);
            refused(&l, &key, "session not found");
        },
    );
    scenario(
        "history: guide reports decisions and check counts",
        &[214],
        || {
            let l = fixture();
            let commit = "e".repeat(40);
            let passed = json!({"name":"unit","code":0});
            let mut mixed = written();
            mixed["receipt"] = json!({"checks":[passed,{"name":"lint","code":1}]});
            let (p, w, r) = (plan(), written(), approved());
            let staged = add(&l, json!({"plan":p,"write":mixed,"review":r}));
            let committed = add(
                &l,
                json!({"plan":p,"write":w,"review":r,"commit":commit,"applyChecks":[passed,passed,passed]}),
            );
            let skipped = add_work(&l, json!({"plan":p,"write":w,"skippedReview":true}));
            let rejected = add(
                &l,
                json!({"plan":p,"write":w,"review":{"approved":false,"findings":[]}}),
            );
            let planned = add(&l, json!({"plan":p}));
            let info = guide(&l);
            let items = &info["history"];
            assert_eq!(items.as_array().unwrap().len(), 5);
            for (key, extra) in [
                (
                    staged,
                    json!({"stage":"review","nextAction":"commit","transfer":HINT,"reviewApproved":true,"checks":{"passed":1,"total":2}}),
                ),
                (
                    committed,
                    json!({"stage":"commit","nextAction":"none","commit":commit,"reviewApproved":true,"checks":{"passed":3,"total":3}}),
                ),
                (
                    skipped,
                    json!({"mode":"work","stage":"write","nextAction":"transfer","transfer":HINT,"skippedReview":true}),
                ),
                (
                    rejected,
                    json!({"stage":"review","nextAction":"rejected","reviewApproved":false}),
                ),
                (
                    planned,
                    json!({"stage":"plan","nextAction":"write","checks":null}),
                ),
            ] {
                let common = json!({"key":key,"status":"ok","mode":"staged","profilePath":"profile.json","commit":null,
                "reviewApproved":null,"skippedReview":false,"checks":{"passed":1,"total":1}});
                let mut found = row(items, &key).clone();
                let short = found.as_object_mut().unwrap().remove("shortId");
                assert_eq!(short, Some(json!(&key[..8])));
                assert_eq!(found, merge(common, &extra));
            }
        },
    );
    scenario("history: guide drops untrusted values", &[215], || {
        let l = fixture();
        let noisy = json!({"name":"unit","code":0,"output":"ERRORMARKER","file":"FILEMARKER.js"});
        let mut risky = written();
        risky["receipt"] =
            json!({"output":"ERRORMARKER","checks":[noisy,{"name":"lint","code":null}]});
        let absolute = session(
            &store(&l),
            json!({"plan":plan(),"write":risky,"review":{"approved":true,"findings":["ERRORMARKER"]},"commit":"COMMITMARKER"}),
            json!({"profilePath":l.dir.join("PROFILEMARKER.json").to_string_lossy()}),
            true,
        );
        let parent = session(
            &store(&l),
            json!({"plan":plan(),"write":written(),"commit":"e".repeat(40),"applyChecks":[noisy]}),
            json!({"profilePath":"../PROFILEMARKER"}),
            true,
        );
        let broken = add(&l, json!({}));
        put(
            store(&l).join(format!("state-{broken}")).join("state.json"),
            "{ERRORMARKER",
        );
        let info = guide(&l);
        let items = &info["history"];
        let text = items.to_string();
        no_leak(&text, &l);
        assert!(!text.contains("--commit"));
        let first = row(items, &absolute);
        assert_eq!(first["profilePath"], Value::Null);
        assert_eq!(first["commit"], Value::Null);
        assert_eq!(first["checks"], json!({"passed":1,"total":2}));
        let second = row(items, &parent);
        assert_eq!(second["profilePath"], Value::Null);
        assert_eq!(second["checks"], json!({"passed":1,"total":1}));
        let mut corrupt = row(items, &broken).clone();
        corrupt.as_object_mut().unwrap().remove("shortId");
        assert_eq!(
            corrupt,
            json!({"key":broken,"status":"corrupt","profilePath":null,"commit":null,"reviewApproved":null,
                "skippedReview":false,"checks":null})
        );
        for found in [first, second] {
            let mut keys = names(found);
            keys.retain(|k| *k != "transfer" && *k != "shortId");
            assert_eq!(
                keys,
                [
                    "checks",
                    "commit",
                    "key",
                    "mode",
                    "nextAction",
                    "profilePath",
                    "reviewApproved",
                    "skippedReview",
                    "stage",
                    "status"
                ]
            );
        }
        for item in items.as_array().unwrap() {
            assert!(!item.as_object().unwrap().values().any(Value::is_array));
        }
    });
    scenario(
        "history: guide history is bounded and read only",
        &[216],
        || {
            let l = fixture();
            fs::remove_dir(&l.store).unwrap();
            assert_eq!(guide(&l)["history"], json!([]));
            assert!(!l.store.exists());
            let make = || {
                session(
                    &store(&l),
                    json!({"plan":plan(),"write":written()}),
                    json!({}),
                    false,
                );
            };
            let count = || guide(&l)["history"].as_array().unwrap().len();
            (0..2).for_each(|_| make());
            assert_eq!(count(), 2);
            (0..5).for_each(|_| make());
            let stable = || {
                let mut all = snapshots(&l);
                let index = format!("{}index ", std::path::MAIN_SEPARATOR);
                all[1].retain(|line| !line.contains(&index));
                all
            };
            let before = stable();
            assert_eq!(count(), 5);
            assert_eq!(stable(), before);
        },
    );
    scenario("history: list keeps its own fields", &[217], || {
        let l = fixture();
        add(
            &l,
            json!({"plan":plan(),"write":written(),"review":approved()}),
        );
        let found = read_hist(&l, &[])["sessions"][0].clone();
        assert_eq!(
            names(&found),
            [
                "base",
                "commit",
                "key",
                "lock",
                "mode",
                "nextAction",
                "profilePath",
                "review",
                "stage",
                "status",
                "transfer"
            ]
        );
        assert_eq!(found["nextAction"], "commit (--commit)");
    });
    scenario("history: unique short references read only", &[218], || {
        let l = fixture();
        let work = json!({"work":{"prove":"unit","review":false,"regression":false}});
        let key = patch_session(&l, work, json!({}), full_patch(), None, skip).0;
        let short = key[..8].to_string();
        let upper = short.to_uppercase();
        let before = snap(&l.store);
        assert_eq!(read_hist(&l, &[&upper]), read_hist(&l, &[&key]));
        let patch = read_hist(&l, &[&key, "--patch"]);
        assert_eq!(read_hist(&l, &[&short, "--patch"]), patch);
        let info = guide(&l);
        assert_eq!(info["history"][0]["key"], key);
        assert_eq!(info["history"][0]["shortId"], short);
        assert_eq!(
            info["commands"]["detail"],
            json!(["project", "history", short])
        );
        assert_eq!(
            info["commands"]["inspect"],
            json!(["project", "history", short, "--patch"])
        );
        assert!(info["next"].as_str().unwrap().contains(&short));
        assert_eq!(snap(&l.store), before);
        let other = format!("{short}{}", &uuid()[8..]);
        fs::create_dir(store(&l).join(format!("state-{other}"))).unwrap();
        let long = format!("{short}0");
        let absent = if short == "ffffffff" {
            "00000000"
        } else {
            "ffffffff"
        };
        for reference in [&short, &upper, &short[..7], &long, "../../..", absent] {
            let cases: [&[&str]; 2] = [&[reference], &[reference, "--patch"]];
            for args in cases {
                let out = hist(&l, args);
                out.fail();
                assert_eq!(out.stdout, "");
                assert!(!out.stderr.contains("MARKER"));
            }
        }
        assert_eq!(read_hist(&l, &[&key, "--patch"]), patch);
        let ambiguous = guide(&l);
        assert!(row(&ambiguous["history"], &key)["shortId"].is_null());
        assert_eq!(
            ambiguous["commands"]["inspect"],
            json!(["project", "history", key, "--patch"])
        );
    });
    scenario(
        "history: completed work only offers history",
        &[219],
        || {
            let l = fixture();
            let key = add(
                &l,
                json!({"plan":plan(),"write":written(),"review":approved(),"commit":"d".repeat(40)}),
            );
            let info = guide(&l);
            assert_eq!(info["history"][0]["nextAction"], "none");
            assert_eq!(
                info["commands"]["detail"],
                json!(["project", "history", &key[..8]])
            );
            assert_eq!(info["commands"].get("inspect"), Some(&Value::Null));
            let next = info["next"].as_str().unwrap();
            assert!(!next.contains("--patch") && !next.contains("--commit"));
        },
    );
}

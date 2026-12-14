use crate::lab::{
    gateway_client::{decisions, sha},
    *,
};
use serde_json::{json, Value};
use std::{fs, path::Path};

fn journal(l: &Lab, selected: Option<&Path>, user: Option<&Path>, root: Option<&Path>) -> Value {
    let mut cmd = l.observation();
    cmd.env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("ZODCHI_HOME");
    for (name, path) in [
        ("USERPROFILE", user),
        ("ZODCHI_HOME", selected),
        ("ZODCHI_TEST_PRIVATE_ROOT", root),
    ] {
        if let Some(p) = path {
            cmd.env(name, p);
        }
    }
    execute(&mut cmd, br#"{"op":"home"}"#).ok_json()
}

fn stored(l: &Lab, key: &str, select: bool, limit: Option<&Path>) {
    l.queue(key, &decisions());
    let mut cmd = l.work_cmd(key, true);
    if !select {
        cmd.env_remove("ZODCHI_HOME");
    }
    if let Some(root) = limit {
        cmd.env("ZODCHI_TEST_PRIVATE_ROOT", root);
    } else {
        cmd.env_remove("ZODCHI_TEST_PRIVATE_ROOT");
    }
    l.launch(&mut cmd, &[]).ok();
    assert_eq!(
        json_file(l.job(key).join("final.json"))["status"],
        "succeeded"
    );
}

pub fn run() {
    scenario(
        "Job home follows the selected or user directory",
        &[465],
        || {
            let mut l = Lab::gateway();
            let user = Path::new("user");
            let rel = Path::new("relative/home");
            assert_eq!(journal(&l, Some(rel), Some(user), None), json!(rel));
            assert_eq!(
                journal(&l, None, Some(user), None),
                json!(user.join(".zodchi"))
            );
            assert_eq!(
                journal(&l, None, None, None),
                json!(Path::new(".").join(".zodchi"))
            );
            let mut c = l.work_cmd("relative", true);
            c.env("ZODCHI_HOME", rel);
            assert!(l.launch(&mut c, &[]).fail().stderr.contains("absolute"));
            l.store = l.home.join(".zodchi");
            fs::create_dir_all(&l.store).unwrap();
            stored(&l, "default", false, None);
            let expected = sha(l
                .store
                .canonicalize()
                .unwrap()
                .as_os_str()
                .as_encoded_bytes());
            assert_eq!(l.read("service.txt"), format!("zodchi-openai-{expected}"));
        },
    );
    scenario(
        "A private run reads only credentials under its own root",
        &[466],
        || {
            let l = Lab::gateway();
            let rule = |path: &Path| journal(&l, Some(path), None, Some(&l.dir));
            assert_eq!(rule(&l.dir), json!(l.dir));
            let missing = l.dir.join("missing").join("home");
            assert_eq!(rule(&missing), json!(missing));
            assert!(!missing.exists());
            assert_eq!(rule(l.dir.parent().unwrap()), Value::Null);
            assert_eq!(rule(Path::new("missing-relative")), Value::Null);
            assert_eq!(
                rule(&l.dir.join("missing").join("..").join("other")),
                Value::Null
            );
            assert_eq!(journal(&l, None, Some(&l.dir), Some(&l.dir)), Value::Null);
            stored(&l, "outside", true, Some(&l.home));
            assert!(!l.path("service.txt").exists());
            stored(&l, "inside", true, Some(&l.dir));
            assert!(l.path("service.txt").exists());
        },
    );
}

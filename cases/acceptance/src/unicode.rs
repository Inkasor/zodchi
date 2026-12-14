use crate::lab::*;
use serde_json::{json, Value};

// Escapes keep both spellings stable even if an editor normalizes this file.
const NFC: &str = "\u{0419}";
const NFD: &str = "\u{0418}\u{0306}";
const PROFILE_REL: &str = "config/профиль.json";

fn profile(files: &[&str], create: &[&str]) -> String {
    let mut value = json!({"version":1,"name":"unicode","files":files,
        "checks":[{"name":"syntax","argv":["node","--check","main.js"],"timeoutMs":60000}]});
    if !create.is_empty() {
        value["create"] = json!(create);
    }
    value.to_string()
}

// Index entries are added by exact name, independent of file system normalization.
fn repo(entries: &[(&str, &str)]) -> Lab {
    let lab = Lab::new();
    lab.init();
    lab.git(&["config", "core.precomposeunicode", "false"]);
    let blob = lab.dir.join("blob");
    for &(file, content) in entries {
        lab.write(file, content);
        put(&blob, content);
        let oid = lab.git(&["hash-object", "-w", "--no-filters", blob.to_str().unwrap()]);
        let info = format!("100644,{oid},{file}");
        lab.git(&[
            "-c",
            "core.precomposeunicode=false",
            "-c",
            "core.fsmonitor=false",
            "update-index",
            "--add",
            "--cacheinfo",
            &info,
        ]);
    }
    lab.git(&["commit", "--no-verify", "-qm", "fixture"]);
    lab
}

fn call(lab: &Lab, args: &[&str]) -> Out {
    let mut command = lab.cli_cmd(args);
    command.env("PATH", lab.minimal_path());
    lab.launch(&mut command, &[])
}

fn accept(lab: &Lab, rel: &str) {
    let out = call(lab, &["doctor", "profile", rel]);
    assert_eq!(out.code, 0, "{rel}: {out:?}");
    let api = lab.api("project-profile", "readProfile", json!([lab.repo, rel]));
    assert_eq!(api["value"]["files"], json_file(lab.path(rel))["files"]);
    assert_eq!(api["value"]["create"], json_file(lab.path(rel))["create"]);
}

fn reject(lab: &Lab, rel: &str, needle: &str) {
    let out = call(lab, &["doctor", "profile", rel]);
    assert_eq!(out.code, 1, "{rel}: {out:?}");
    assert!(
        out.json()["error"] == "profile"
            && lab.api("project-profile", "readProfile", json!([lab.repo, rel]))["error"]
                .as_str()
                .unwrap_or("")
                .contains(needle),
        "{rel}: expected {needle}: {out:?}"
    );
}

fn recommend(lab: &Lab) -> Value {
    call(lab, &["recommend"]).ok_json()
}

fn drafted(value: &Value) -> Vec<String> {
    value["drafts"]
        .as_array()
        .expect("drafts")
        .iter()
        .flat_map(|draft| draft["profile"]["files"].as_array().expect("files"))
        .map(|file| file.as_str().unwrap().to_owned())
        .collect()
}

// Each profile lists one set of names that exist only as JSON strings.
fn raw_profiles(profiles: &[String], extra: &[(&str, &str)]) -> (Lab, Vec<String>) {
    let names: Vec<String> = (0..profiles.len())
        .map(|index| format!("config/{index}.json"))
        .collect();
    let mut entries: Vec<(&str, &str)> = names
        .iter()
        .zip(profiles)
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    entries.extend_from_slice(extra);
    (repo(&entries), names)
}

fn path_keys() {
    let pairs = [
        (NFD, NFC),
        (NFD, "\u{0439}"),
        (NFC, "\u{0439}"),
        ("\u{0130}", "i\u{0307}"),
        ("Src/A.js", "src/a.js"),
    ];
    let profiles: Vec<String> = pairs
        .iter()
        .map(|&(file, other)| profile(&[file], &[other]))
        .collect();
    let control = profile(&["main.js"], &["\u{0130}.js", "i.js"]);
    let (lab, names) = raw_profiles(
        &profiles,
        &[("main.js", "\n"), ("config/control.json", &control)],
    );
    for name in &names {
        reject(&lab, name, "duplicate file");
    }
    accept(&lab, "config/control.json");
}

fn unsafe_names() {
    let values = [
        "CON",
        "con.txt",
        "Nul",
        "COM1.js",
        "com\u{00b9}",
        "LPT\u{00b2} .txt",
        "aux /x",
        ":(glob)a",
        "a*",
        "a?b",
        "[a]",
        "a\\b",
        "!a",
    ];
    let profiles: Vec<String> = values.iter().map(|&value| profile(&[value], &[])).collect();
    let safe = profile(&["Консоль.txt", "con1"], &[]);
    let (lab, names) = raw_profiles(
        &profiles,
        &[
            ("Консоль.txt", "\n"),
            ("con1", "\n"),
            ("config/safe.json", &safe),
        ],
    );
    for name in &names {
        reject(&lab, name, "unsafe path");
    }
    accept(&lab, "config/safe.json");
}

fn draft_spellings() {
    let composed = format!("src/{NFC}/a.js");
    let decomposed = format!("src/{NFD}/b.js");
    let lab = repo(&[
        (&composed, "\n"),
        (&decomposed, "\n"),
        ("src/main.js", "\n"),
    ]);
    assert_eq!(drafted(&recommend(&lab)), ["src/main.js"]);
    let unique = format!("src/{NFD}/x.js");
    for file in [unique.as_str(), "src/Проект/главный.js"] {
        let lab = repo(&[(file, "\n")]);
        assert_eq!(drafted(&recommend(&lab)), [file]);
    }
}

fn cyrillic_files() {
    let accepted = profile(&["Проект/главный.js"], &["Проект/новый.js"]);
    let hidden = profile(&["Проект/главный.js"], &["Проект/скрытый.js"]);
    let missing = profile(&["Проект/новый.js"], &[]);
    let lab = repo(&[
        ("Проект/главный.js", "\n"),
        (".gitignore", "Проект/скрытый.js\n"),
        (PROFILE_REL, &accepted),
        ("config/hidden.json", &hidden),
        ("config/missing.json", &missing),
    ]);
    accept(&lab, PROFILE_REL);
    assert!(!lab.path("Проект/новый.js").exists());
    assert_eq!(lab.read(PROFILE_REL), accepted);
    reject(&lab, "config/hidden.json", "ignored");
    reject(&lab, "config/missing.json", "not a tracked regular file");
}

fn decomposed_spelling() {
    let file = format!("{NFD}/x.js");
    let own = profile(&[&file], &[]);
    let other = profile(&[&format!("{NFC}/x.js")], &[]);
    let lab = repo(&[
        (&file, "\n"),
        (PROFILE_REL, &own),
        ("config/composed.json", &other),
    ]);
    accept(&lab, PROFILE_REL);
    assert_eq!(lab.read(PROFILE_REL), own);
    reject(&lab, "config/composed.json", "not a tracked regular file");
}

fn parent_conflict() {
    let composed = format!("{NFC}/a.js");
    let decomposed = format!("{NFD}/b.js");
    let text = profile(&[&composed], &[]);
    let lab = repo(&[(&composed, "\n"), (&decomposed, "\n"), (PROFILE_REL, &text)]);
    reject(&lab, PROFILE_REL, "collision");
}

fn new_file_collisions() {
    let index = profile(&["main.js"], &[&format!("{NFC}/new.js")]);
    let disk = profile(&["main.js"], &[&format!("Проект/{NFC}.js")]);
    let lab = repo(&[
        ("main.js", "\n"),
        (&format!("{NFD}/x.js"), "\n"),
        ("Проект/x.js", "\n"),
        (PROFILE_REL, &index),
        ("config/disk.json", &disk),
    ]);
    reject(&lab, PROFILE_REL, "index collision");
    lab.write(&format!("Проект/{NFD}.js"), "\n");
    reject(&lab, "config/disk.json", "existing file");
}

fn profile_aliases() {
    let own = format!("config/{NFC}.json");
    let editable = profile(&[&format!("config/{NFD}.json")], &[]);
    let twice = profile(&[&format!("{NFC}/a.js")], &[&format!("{NFD}/a.js")]);
    let lab = repo(&[(&own, &editable), ("config/twice.json", &twice)]);
    reject(&lab, &own, "profile cannot be editable");
    reject(&lab, "config/twice.json", "duplicate file");
}

fn recommend_ambiguous() {
    let lab = repo(&[
        ("main.js", "\n"),
        (&format!("{NFC}/a.js"), "\n"),
        (&format!("{NFD}/b.js"), "\n"),
    ]);
    let value = recommend(&lab);
    assert_eq!(value["status"], "draft");
    assert_eq!(drafted(&value), ["main.js"]);
    assert!(
        value["notes"]
            .as_array()
            .expect("notes")
            .iter()
            .filter_map(Value::as_str)
            .any(|note| note.starts_with("Пропущено ") && note.ends_with(" 2")),
        "{value}"
    );
}

pub fn run() {
    scenario(
        "unicode path keys lowercase then normalize",
        &[229],
        path_keys,
    );
    scenario(
        "unicode device names and pathspec magic",
        &[230],
        unsafe_names,
    );
    scenario("unicode draft spellings", &[231], draft_spellings);
    scenario("unicode Cyrillic and new files", &[232], cyrillic_files);
    scenario(
        "unicode unique decomposed spelling",
        &[233],
        decomposed_spelling,
    );
    scenario("unicode conflicting parents", &[234], parent_conflict);
    scenario("unicode new file collisions", &[235], new_file_collisions);
    scenario("unicode profile aliases", &[236], profile_aliases);
    scenario(
        "unicode recommend skips ambiguity",
        &[237],
        recommend_ambiguous,
    );
}

use crate::lab::*;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

const SOURCE: &str = "export const greeting = 'hello';\nexport const city = 'Тула';\n";
const ADDED: &str = "export const added = 1;\n";
const NEW: &str = "app/added.js";
const CREATE: &str = "profiles/create.json";
const MODULE: &str = "CommonModules/ОбменЭДО/Ext/Module.bsl";
const REPORT: &str = "Документы и отчёты/Реализация Товаров.bsl";

fn edit(file: &str, old: &str, new: &str) -> Value {
    json!({"file":file,"old":old,"new":new})
}
fn good() -> Value {
    edit("app/greet.js", "'hello'", "'hi'")
}
fn create() -> Value {
    edit(NEW, "", ADDED)
}
fn lf(s: &str) -> String {
    s.replace("\r\n", "\n")
}
fn text(p: PathBuf) -> String {
    p.to_str().unwrap().to_owned()
}
fn patch(l: &Lab, edits: &[Value]) -> String {
    let p = l.dir.join("patch.json");
    put(&p, json!({"edits":edits}).to_string());
    text(p)
}
fn profile(l: &Lab, at: &str, create: &[&str], mode: &str) {
    let mut v = json!({"version":1,"name":"gateway","files":["app/greet.js"],"checks":[l.probe("test", mode)]});
    if !create.is_empty() {
        v["create"] = json!(create);
    }
    l.write(at, v.to_string());
    l.commit();
}
fn lab(mode: &str) -> Lab {
    let l = Lab::greeting("valid");
    l.write("app/greet.js", SOURCE);
    profile(&l, PROFILE, &[], mode);
    l
}
fn create_lab(mode: &str, create: &[&str]) -> Lab {
    let l = lab("valid");
    profile(&l, CREATE, create, mode);
    l
}
fn clean_tmp(l: &Lab) {
    let left = fs::read_dir(l.dir.join("tmp")).unwrap().count();
    assert_eq!(left, 0, "temporary files left behind");
}
fn snap(l: &Lab) -> [String; 4] {
    [
        l.head(),
        l.git(&["status", "--porcelain", "--untracked-files=all"]),
        l.read("app/greet.js"),
        l.read("app/other.js"),
    ]
}
fn ok_with(l: &Lab, args: &[&str], names: &[&str]) -> Value {
    let r = l.project(args).ok_json();
    clean_tmp(l);
    assert_eq!(r["ok"], true);
    let rows: Vec<Value> = r["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| json!({"name":c["name"],"code":c["code"]}))
        .collect();
    let expected: Vec<Value> = names.iter().map(|n| json!({"name":n,"code":0})).collect();
    assert_eq!(rows, expected);
    let commit = if args.contains(&"--commit") {
        json!(l.head())
    } else {
        Value::Null
    };
    assert_eq!(r["commit"], commit);
    r
}
fn ok(l: &Lab, args: &[&str]) -> Value {
    ok_with(l, args, &["test"])
}
fn fails(l: &Lab, args: &[&str], phase: Option<&str>) -> Value {
    let before = snap(l);
    let out = l.project(args);
    out.fail();
    clean_tmp(l);
    assert_eq!(snap(l), before, "{args:?}");
    let Some(phase) = phase else {
        return Value::Null;
    };
    let line = out.stdout.lines().next().expect("receipt required");
    let r: Value = serde_json::from_str(line).unwrap();
    assert_eq!(r["failure"], phase, "{}", out.stderr);
    r
}

pub fn run() {
    scenario(
        "create is dry by default and commits with an edit",
        &[289],
        || {
            let l = create_lab("candidate", &[NEW]);
            let before = snap(&l);
            let file = patch(&l, &[good(), create()]);
            ok(&l, &["apply", CREATE, &file]);
            assert_eq!(snap(&l), before);
            assert!(!l.path(NEW).exists());
            let cwd = read(l.dir.join("runs.cwd"));
            let root = fs::canonicalize(&l.repo).unwrap();
            assert!(fs::canonicalize(cwd).map_or(true, |p| p != root));
            ok(&l, &["apply", CREATE, &file, "--commit"]);
            assert_eq!(l.git(&["rev-parse", "HEAD^"]), before[0]);
            let diff = l.git(&["diff", "--name-only", "HEAD^", "HEAD"]);
            let mut names: Vec<_> = diff.lines().collect();
            names.sort_unstable();
            assert_eq!(names, [NEW, "app/greet.js"]);
            assert_eq!(snap(&l)[1], "");
            assert_eq!(lf(&l.read(NEW)), ADDED);
            assert_eq!(
                lf(&l.read("app/greet.js")),
                SOURCE.replace("'hello'", "'hi'")
            );
            ok(&l, &["check", CREATE]);
            let file = patch(&l, &[edit(NEW, "1", "2")]);
            fails(&l, &["apply", CREATE, &file], None);
        },
    );
    scenario(
        "create refuses unauthorized paths and empty content",
        &[290],
        || {
            let l = create_lab("valid", &[NEW]);
            ok(&l, &["apply", CREATE, &patch(&l, &[create()])]);
            let absolute = text(l.path(NEW));
            let bad = [
                edit("app/rogue.js", "", ADDED),
                edit("../outside.js", "", ADDED),
                edit(&absolute, "", ADDED),
                edit("app/greet.js", "", ADDED),
                edit(NEW, "", ""),
            ];
            for item in bad {
                let file = patch(&l, &[item]);
                fails(&l, &["apply", CREATE, &file, "--commit"], None);
            }
            assert!(!l.path(NEW).exists());
            assert!(!l.path("app/rogue.js").exists());
            assert!(!l.dir.join("outside.js").exists());
        },
    );
    scenario(
        "create refuses ignored paths and missing parents",
        &[291],
        || {
            for target in ["app/ignored.js", "missing/added.js"] {
                let l = create_lab("valid", &[target]);
                l.write(".gitignore", "app/ignored.js\n");
                l.commit();
                let file = patch(&l, &[edit(target, "", ADDED)]);
                fails(&l, &["apply", CREATE, &file, "--commit"], None);
                assert!(!l.path(target).exists());
            }
        },
    );
    scenario("failed check leaves no created file", &[292], || {
        let l = create_lab("1", &[NEW]);
        let file = patch(&l, &[good(), create()]);
        fails(&l, &["apply", CREATE, &file, "--commit"], Some("checks"));
        assert!(!l.path(NEW).exists());
    });
    scenario("create never overwrites a tracked file", &[293], || {
        let l = create_lab("valid", &["app/other.js"]);
        let file = patch(&l, &[edit("app/other.js", "", ADDED)]);
        fails(&l, &["apply", CREATE, &file, "--commit"], None);
        assert_eq!(l.read("app/other.js"), OTHER);
    });
    scenario(
        "check tampering with the added file is refused",
        &[294],
        || {
            let l = create_lab("valid", &[NEW]);
            let file = patch(&l, &[create()]);
            ok(&l, &["apply", CREATE, &file]);
            profile(&l, CREATE, &[NEW], "tamper-added");
            fails(&l, &["apply", CREATE, &file, "--commit"], Some("checks"));
            assert!(!l.path(NEW).exists());
        },
    );
    scenario(
        "explicit retry exports verified work bound to its base",
        &[295],
        || {
            let l = lab("candidate");
            l.replies(
                "author",
                &[
                    json!({"edits":[edit("app/greet.js", "'hello'", "'wrong'")]}),
                    json!({"edits":[good()]}),
                ],
            );
            let goal = text(l.dir.join("goal.txt"));
            let out = l.dir.join("saved.json");
            let saved = text(out.clone());
            let rejected = fails(
                &l,
                &["run", PROFILE, &goal, "--save-patch", &saved],
                Some("checks"),
            );
            assert!(!out.exists());
            let key = rejected["key"].as_str().unwrap();
            let other = l.dir.join("another.txt");
            put(&other, "different\n");
            let other = text(other);
            fails(&l, &["run", PROFILE, &other, "--retry", key], Some("input"));
            let args = [
                "run",
                PROFILE,
                &goal,
                "--retry",
                key,
                "--save-patch",
                &saved,
            ];
            let passed = ok(&l, &args);
            assert_eq!(passed["retryOf"], key);
            assert_eq!(json_file(&out)["patch"], json!({"edits":[good()]}));
            assert!(l
                .prompt("author", 1)
                .contains(&format!("Previous attempt key: {key}")));
            fails(&l, &args, None);
            ok(&l, &["apply", PROFILE, &saved]);
            l.write("new.txt", "different base");
            l.commit();
            fails(&l, &["apply", PROFILE, &saved, "--commit"], Some("patch"));
        },
    );
    scenario(
        "path rule accepts Unicode and refuses unsafe names",
        &[296],
        || {
            let l = lab("valid");
            ok(&l, &["check", PROFILE]);
            let safe = |args: Value| l.api("project-profile", "isSafePath", args)["value"].clone();
            let longest = "a".repeat(240);
            for value in [
                MODULE,
                REPORT,
                "И\u{306}/файл ².txt",
                ".zodchi/profile.json",
                &longest,
            ] {
                assert_eq!(safe(json!([value])), true, "{value:?}");
            }
            let too_long = "a".repeat(241);
            for value in [
                "a/../b",
                "a\\b",
                "con.txt",
                "com1.txt",
                "-x",
                "a/ b",
                "a /b",
                "a:b",
                "a/./b",
                "COM¹.txt",
                "LPT².bsl",
                "a/com³",
                "con .txt",
                "a/-b",
                "a//b",
                "/a",
                "a/",
                "a.",
                "a\tb",
                "a\nb",
                "a\0b",
                ".git/config",
                &too_long,
            ] {
                assert_eq!(safe(json!([value])), false, "{value:?}");
            }
            assert_eq!(safe(json!([])), false);
        },
    );
    scenario(
        "rejected profile path is named in the error",
        &[297],
        || {
            let l = lab("valid");
            l.write(
            "profiles/unsafe.json",
            json!({"version":1,"name":"gateway","files":["a:b"],"checks":[l.probe("test", "valid")]})
                .to_string(),
        );
            l.commit();
            let out = l.project(&["check", "profiles/unsafe.json"]);
            out.fail();
            clean_tmp(&l);
            let message = format!("{}{}", out.stderr, out.stdout);
            assert!(message.contains("unsafe path a:b"), "{message}");
        },
    );
    scenario(
        "Unicode paths with spaces pass from check to commit",
        &[298],
        || {
            let l = lab("valid");
            let source = "Процедура Обмен()\n Версия = 1;\nКонецПроцедуры\n";
            let report = "// Реализация\n";
            let patched = source.replace("1;", "2;");
            l.write(MODULE, source);
            l.write(REPORT, report);
            let check = |name: &str, pattern: &str, file: &str| json!({"name":name,"argv":["git","grep","-q","-e",pattern,"--",file],"timeoutMs":60000});
            let checks = [
                check("test", "Версия = [12];", MODULE),
                check("report", "Реализация", REPORT),
            ];
            l.write(
                "profiles/unicode.json",
                json!({"version":1,"name":"gateway","files":[MODULE, REPORT],"checks":checks})
                    .to_string(),
            );
            l.replies(
                "scope",
                &[json!({"steps":["change version"],"files":[MODULE],"create":[],"risk":false})],
            );
            l.replies(
                "author",
                &[json!({"edits":[edit(MODULE, "Версия = 1;", "Версия = 2;")]})],
            );
            l.commit();
            let before = snap(&l);
            let names = ["test", "report"];
            ok_with(&l, &["check", "profiles/unicode.json"], &names);
            assert_eq!(snap(&l), before);
            let goal = l.dir.join("goal.txt");
            put(&goal, "change version");
            let goal = text(goal);
            let receipt = ok_with(
                &l,
                &["run", "profiles/unicode.json", &goal, "--commit"],
                &names,
            );
            let files: Vec<Value> = receipt["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["file"].clone())
                .collect();
            assert_eq!(files, [json!(MODULE)]);
            assert_eq!(l.git(&["rev-parse", "HEAD^"]), before[0]);
            assert_eq!(
                l.git(&["diff", "--name-only", "-z", "HEAD^", "HEAD"]),
                format!("{MODULE}\0")
            );
            assert_eq!(l.git(&["show", &format!("HEAD:{MODULE}")]), patched.trim());
            assert_eq!(lf(&l.read(MODULE)), patched);
            assert_eq!(l.read(REPORT), report);
            assert_eq!(snap(&l)[1], "");
        },
    );
}

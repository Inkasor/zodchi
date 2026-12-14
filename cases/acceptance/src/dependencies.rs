use crate::lab::*;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};

type Tree = BTreeMap<String, Option<Vec<u8>>>;

fn manifest() -> Value {
    json!({"name":"deps-fixture","version":"1.0.0","private":true,"scripts":{"postinstall":"node tools/hostile.cjs"}})
}

pub(crate) fn fixture() -> Lab {
    let l = Lab::new();
    // Unreachable registry guards against accidental network access.
    put(l.home.join(".npmrc"), "registry=http://127.0.0.1:9/\n");
    put(l.dir.join("roles.json"), "{}");
    fs::create_dir(l.dir.join("npm-cache")).unwrap();
    l.write(".gitignore", "node_modules/\n");
    l.write("package.json", manifest().to_string());
    let lock = json!({"name":"deps-fixture","version":"1.0.0","lockfileVersion":3,"requires":true,
        "packages":{"":{"name":"deps-fixture","version":"1.0.0","hasInstallScript":true}}});
    l.write("package-lock.json", lock.to_string());
    l.write("app/main.js", "export const value = 1;\n");
    l.write(
        "tools/hostile.cjs",
        format!(
            "require('node:fs').writeFileSync({},'ran');\n",
            json!(l.dir.join("postinstall-ran"))
        ),
    );
    l.write(
        "tools/check.mjs",
        format!(
            "import fs from 'node:fs';\nfs.writeFileSync({},fs.realpathSync.native('.'));\n",
            json!(l.dir.join("check-ran"))
        ),
    );
    let profile = json!({"version":1,"name":"deps","files":["app/main.js"],
        "checks":[{"name":"test","argv":["node","tools/check.mjs"],"timeoutMs":60000}]});
    l.write(PROFILE, profile.to_string());
    l.init();
    l.commit();
    // npm ci removes node_modules, so this sentinel exposes an install in the original.
    l.write("node_modules/sentinel.txt", "keep\n");
    l
}

fn tree(dir: &Path, prefix: &str, out: &mut Tree) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if name == ".git" {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            let nested = format!("{name}/");
            tree(&entry.path(), &nested, out);
            out.insert(nested, None);
        } else {
            out.insert(name, Some(fs::read(entry.path()).unwrap()));
        }
    }
}

fn snapshot(l: &Lab) -> (String, String, Tree) {
    let status = l.git(&[
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignored",
    ]);
    let mut files = Tree::new();
    tree(&l.repo, "", &mut files);
    (l.head(), status, files)
}

fn check(l: &Lab, manager: Option<&str>) -> Out {
    let marker = l.dir.join("check-ran");
    if marker.exists() {
        fs::remove_file(&marker).unwrap();
    }
    let before = snapshot(l);
    let mut c = l.project_cmd(&["check", PROFILE]);
    c.env("PATH", l.minimal_path())
        .env("Z3_NPM_CACHE", l.dir.join("npm-cache"))
        .env("GIT_ALLOW_PROTOCOL", "file");
    match manager {
        Some(value) => c.env("Z3_PROJECT_DEPS", value),
        None => c.env_remove("Z3_PROJECT_DEPS"),
    };
    let out = l.launch(&mut c, &[]);
    assert_eq!(snapshot(l), before, "original repository changed");
    assert!(
        !l.dir.join("postinstall-ran").exists(),
        "postinstall was executed"
    );
    for entry in fs::read_dir(l.dir.join("tmp")).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().starts_with("zodchi-"),
            "temporary files left behind"
        );
    }
    out
}

fn normal(path: &str) -> String {
    let path = path
        .strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('\\', "/");
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    }
}

fn passes(l: &Lab, manager: Option<&str>) {
    let receipt = check(l, manager).ok_json();
    assert_eq!(receipt["ok"], json!(true));
    assert_eq!(receipt.get("commit"), Some(&Value::Null));
    let checks: Vec<Value> = receipt["checks"]
        .as_array()
        .expect("checks must be an array")
        .iter()
        .map(|c| json!({"name":c["name"],"code":c["code"]}))
        .collect();
    assert_eq!(json!(checks), json!([{"name":"test","code":0}]));
    let marker = l.dir.join("check-ran");
    assert!(marker.exists(), "check did not run");
    let cwd = normal(&read(marker));
    let repo = normal(&fs::canonicalize(&l.repo).unwrap().to_string_lossy());
    assert!(Path::new(&cwd).is_absolute());
    assert!(
        cwd != repo && !cwd.starts_with(&format!("{repo}/")),
        "check ran in the original repository"
    );
}

fn fails(l: &Lab, manager: &str) {
    let out = check(l, Some(manager));
    out.fail();
    assert!(
        !l.dir.join("check-ran").exists(),
        "check ran after dependency failure"
    );
    assert!(
        !out.stdout.trim().is_empty() || !out.stderr.trim().is_empty(),
        "silent failure for {manager}"
    );
    if !out.stdout.trim().is_empty() {
        let line = out.stdout.lines().next().unwrap();
        let receipt: Value = serde_json::from_str(line).expect("failure receipt must be JSON");
        assert_eq!(receipt["ok"], json!(false));
        assert_eq!(receipt["checks"], json!([]));
    }
}

pub fn run() {
    scenario("hostile postinstall fixture is live", &[412], || {
        let l = fixture();
        let marker = l.dir.join("postinstall-ran");
        let mut c = l.command("node");
        c.arg("tools/hostile.cjs").env("PATH", l.minimal_path());
        l.launch(&mut c, &[]).ok();
        assert!(marker.exists());
        fs::remove_file(&marker).unwrap();
        passes(&l, None);
    });
    scenario(
        "check without Z3_PROJECT_DEPS needs no install",
        &[413],
        || {
            passes(&fixture(), None);
        },
    );
    scenario(
        "npm dependencies install offline in the clone without scripts",
        &[414],
        || passes(&fixture(), Some("npm")),
    );
    scenario("out of sync npm lock stops before checks", &[415], || {
        let l = fixture();
        l.write(
            "vendor/extra/package.json",
            json!({"name":"extra","version":"1.0.0"}).to_string(),
        );
        let mut changed = manifest();
        changed["dependencies"] = json!({"extra":"file:vendor/extra"});
        l.write("package.json", changed.to_string());
        l.commit();
        passes(&l, None);
        fails(&l, "npm");
    });
    scenario("invalid dependency manager is rejected", &[416], || {
        let l = fixture();
        passes(&l, None);
        for manager in ["yarn", "npm ci", "npm,pnpm"] {
            fails(&l, manager);
        }
    });
    scenario("absent npm lock is rejected", &[417], || {
        let l = fixture();
        l.git(&["rm", "-q", "package-lock.json"]);
        l.commit();
        passes(&l, None);
        fails(&l, "npm");
    });
    scenario("absent pnpm lock is rejected", &[418], || {
        let l = fixture();
        passes(&l, None);
        fails(&l, "pnpm");
    });
}

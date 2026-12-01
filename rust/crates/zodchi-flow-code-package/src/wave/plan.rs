use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};
use zodchi_core::config::Config;
use zodchi_flow_engine::{args, claims};
use zodchi_flow_engine::{git::Git, input_common::Scrubber};

pub(crate) fn parse_args(value: &Value) -> Result<args::Args, String> {
    let mut ordinary = value.clone();
    if let Some(object) = ordinary.as_object_mut() {
        object.remove("allowInputLines");
    }
    args::parse(&ordinary)
}

pub(crate) fn validate_inputs(plan: &Plan, base: &str) -> Result<(), String> {
    let repo = Path::new(&plan.repo);
    let git = Git::new(repo);
    let cfg = Config::new(Some(repo)).map_err(|e| e.0)?;
    let scrubber = Scrubber::new(&cfg).map_err(|e| e.0)?;
    let mut errors = Vec::new();
    for node in &plan.packages {
        let result = (|| -> zodchi_core::util::Result<()> {
            let parsed =
                parse_args(&node.isolated_args).map_err(zodchi_core::util::GatewayError)?;
            let receipts = node
                .isolated_args
                .get("allowInputLines")
                .map(|value| {
                    crate::code_package::pin_input_allowances(
                        &git,
                        base,
                        &parsed.repo_norm,
                        value,
                        &scrubber,
                    )
                })
                .transpose()?;
            let allowed = crate::code_package::input_allowance_digests(
                receipts.as_deref().unwrap_or_default(),
            )?;
            let omissions = crate::code_package::input_omissions(
                &git,
                base,
                &parsed.files,
                "",
                &scrubber,
                &allowed,
            )?;
            if !omissions.is_empty() {
                return Err(zodchi_core::util::GatewayError(
                    crate::code_package::input_refusal(&omissions),
                ));
            }
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(format!("package {}: {}", node.id, error.0));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub id: String,
    pub args: PathBuf,
    pub after: Vec<String>,
    pub files: Vec<String>,
    pub isolated_args: Value,
}
#[derive(Clone, Debug)]
pub struct Plan {
    pub label: String,
    pub repo: String,
    pub max_parallel: usize,
    pub check: Vec<String>,
    pub derived: Vec<String>,
    pub packages: Vec<Node>,
    pub layers: Vec<Vec<String>>,
}

fn strings(v: Option<&Value>, name: &str) -> Result<Vec<String>, String> {
    match v {
        None => Ok(vec![]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{name} must contain strings"))
            })
            .collect(),
        _ => Err(format!("{name} must be an array")),
    }
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("{key} must be a nonempty string"))
}
fn reaches(
    i: usize,
    target: usize,
    nodes: &[Node],
    ids: &HashMap<String, usize>,
    seen: &mut HashSet<usize>,
) -> bool {
    if !seen.insert(i) {
        return false;
    }
    nodes[i].after.iter().any(|d| {
        let j = ids[d];
        j == target || reaches(j, target, nodes, ids, seen)
    })
}
fn cycle(
    i: usize,
    nodes: &[Node],
    ids: &HashMap<String, usize>,
    marks: &mut [u8],
    stack: &mut Vec<usize>,
) -> Option<Vec<String>> {
    marks[i] = 1;
    stack.push(i);
    for dep in &nodes[i].after {
        let j = ids[dep];
        if marks[j] == 1 {
            let pos = stack.iter().position(|&x| x == j).unwrap();
            let mut c: Vec<_> = stack[pos..].iter().map(|&x| nodes[x].id.clone()).collect();
            c.push(nodes[j].id.clone());
            return Some(c);
        }
        if marks[j] == 0 {
            if let Some(c) = cycle(j, nodes, ids, marks, stack) {
                return Some(c);
            }
        }
    }
    stack.pop();
    marks[i] = 2;
    None
}
fn covers(a: &str, b: &str) -> bool {
    a == b || b.strip_prefix(a).is_some_and(|s| s.starts_with('/'))
}
fn safe_id(id: &str) -> bool {
    let stem = id.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    !reserved
        && id.len() <= 40
        && !id.ends_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn load(path: &Path) -> Result<Plan, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("plan {}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("plan JSON: {e}"))?;
    let label = text(&v, "label")?.to_owned();
    let repo = text(&v, "repo")?.to_owned();
    let repo_abs = std::path::absolute(&repo).map_err(|e| format!("repo: {e}"))?;
    let repo_norm = claims::norm(&repo_abs.display().to_string()).map_err(|e| e.0)?;
    let max_parallel = match v.get("maxParallel") {
        None => 2,
        Some(x) => x
            .as_u64()
            .filter(|n| (1..=8).contains(n))
            .ok_or("maxParallel must be from 1 to 8")? as usize,
    };
    let check = strings(v.get("check"), "check")?;
    let derived = strings(v.get("derived"), "derived")?
        .iter()
        .map(|p| args::rel(&repo_norm, p))
        .collect::<Result<Vec<_>, _>>()?;
    let entries = v["packages"]
        .as_array()
        .ok_or("packages must be an array")?;
    let mut packages = Vec::new();
    let mut ids = HashMap::new();
    let mut filenames = HashSet::new();
    for entry in entries {
        let id = text(entry, "id")?.to_owned();
        if !safe_id(&id) {
            return Err(format!("unsafe package id {id:?}"));
        }
        if !filenames.insert(id.to_ascii_lowercase()) {
            return Err(format!("duplicate package id {id}"));
        }
        ids.insert(id.clone(), packages.len());
        let args_path = path
            .parent()
            .unwrap_or(Path::new("."))
            .join(text(entry, "args")?);
        let raw = fs::read_to_string(&args_path)
            .map_err(|e| format!("package {id} args {}: {e}", args_path.display()))?;
        let mut value: Value =
            serde_json::from_str(&raw).map_err(|e| format!("package {id} args JSON: {e}"))?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| format!("package {id} args must be an object"))?;
        object.insert("isolated".into(), Value::Bool(true));
        let parsed = parse_args(&value).map_err(|e| format!("package {id}: {e}"))?;
        let same = match (fs::canonicalize(&repo_abs), fs::canonicalize(&parsed.repo)) {
            (Ok(a), Ok(b)) => a == b,
            _ => {
                claims::fold(&repo_norm, &repo_norm) == claims::fold(&repo_norm, &parsed.repo_norm)
            }
        };
        if !same {
            return Err(format!(
                "package {id} args names foreign repo {}",
                parsed.repo
            ));
        }
        packages.push(Node {
            id,
            args: args_path,
            after: strings(entry.get("after"), "after")?,
            files: parsed.files,
            isolated_args: value,
        });
    }
    for n in &packages {
        for dep in &n.after {
            if !ids.contains_key(dep) {
                return Err(format!("package {} has unknown after id {dep}", n.id));
            }
        }
    }
    let mut marks = vec![0; packages.len()];
    for i in 0..packages.len() {
        if marks[i] == 0 {
            if let Some(c) = cycle(i, &packages, &ids, &mut marks, &mut vec![]) {
                return Err(format!("cycle: {}", c.join(" -> ")));
            }
        }
    }
    for i in 0..packages.len() {
        for j in i + 1..packages.len() {
            if reaches(i, j, &packages, &ids, &mut HashSet::new())
                || reaches(j, i, &packages, &ids, &mut HashSet::new())
            {
                continue;
            }
            for a in &packages[i].files {
                for b in &packages[j].files {
                    let a = claims::fold(&repo_norm, a);
                    let b = claims::fold(&repo_norm, b);
                    let overlap = if covers(&a, &b) {
                        Some(&b)
                    } else if covers(&b, &a) {
                        Some(&a)
                    } else {
                        None
                    };
                    if let Some(p) = overlap {
                        if !derived
                            .iter()
                            .any(|d| covers(&claims::fold(&repo_norm, d), p))
                        {
                            return Err(format!(
                                "parallel packages {} and {} overlap at {p}",
                                packages[i].id, packages[j].id
                            ));
                        }
                    }
                }
            }
        }
    }
    let mut done = HashSet::new();
    let mut layers = Vec::new();
    while done.len() < packages.len() {
        let layer: Vec<_> = packages
            .iter()
            .filter(|n| !done.contains(&n.id) && n.after.iter().all(|d| done.contains(d)))
            .map(|n| n.id.clone())
            .collect();
        for id in &layer {
            done.insert(id.clone());
        }
        layers.push(layer);
    }
    let plan = Plan {
        label,
        repo,
        max_parallel,
        check,
        derived,
        packages,
        layers,
    };
    let git = Git::new(&repo_abs);
    match git.rev("HEAD^{commit}") {
        Ok(base) => validate_inputs(&plan, &base)?,
        Err(_)
            if plan
                .packages
                .iter()
                .any(|node| node.isolated_args.get("allowInputLines").is_some()) =>
        {
            validate_inputs(&plan, "HEAD")?;
        }
        Err(_) => {}
    }
    Ok(plan)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    pub(crate) fn input_fixture() -> (PathBuf, PathBuf, String) {
        let dir = std::env::temp_dir().join(format!(
            "wave-inputs-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q", "--template="]).unwrap();
        let value = ["sk-", "abcdefghijklmnop1234567890"].concat();
        let line = format!("{}{}{}\"", "api_", "key = \"", value);
        fs::write(
            dir.join("claimed.txt"),
            format!("ordinary\n{line}\nother\n"),
        )
        .unwrap();
        fs::write(dir.join("brief.md"), "Brief for the package.\n").unwrap();
        git.run(&["add", "claimed.txt"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=disabled-hooks",
            "commit",
            "--no-verify",
            "-q",
            "-m",
            "base",
        ])
        .unwrap();
        let args_path = dir.join("args.json");
        fs::write(
            &args_path,
            json!({"label":"pkg", "brief":dir.join("brief.md"),
            "repo":dir, "files":["claimed.txt"]})
            .to_string(),
        )
        .unwrap();
        let plan_path = dir.join("wave.json");
        fs::write(
            &plan_path,
            json!({"label":"wave", "repo":dir,
            "packages":[{"id":"one", "args":"args.json"}]})
            .to_string(),
        )
        .unwrap();
        (dir, plan_path, line)
    }

    pub(crate) fn set_allowance(dir: &Path, value: Value) {
        let path = dir.join("args.json");
        let mut args: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        args["allowInputLines"] = value;
        fs::write(path, args.to_string()).unwrap();
    }

    #[test]
    fn input_gate_validates_all_entries_and_reports_safe_locations() {
        let (dir, path, line) = input_fixture();
        let refusal = load(&path).unwrap_err();
        assert!(refusal.contains("package one:") && refusal.contains("claimed.txt:2 (credential)"));
        assert!(!refusal.contains(&line));
        fs::write(dir.join("claimed.txt"), "working tree changed\n").unwrap();
        assert!(load(&path)
            .unwrap_err()
            .contains("claimed.txt:2 (credential)"));

        set_allowance(&dir, json!(["claimed.txt:2"]));
        let plan = load(&path).unwrap();
        assert_eq!(
            plan.packages[0].isolated_args["allowInputLines"],
            json!(["claimed.txt:2"])
        );

        set_allowance(&dir, json!("wrong type"));
        assert!(load(&path)
            .unwrap_err()
            .contains("args.allowInputLines must be an array of path:line strings."));

        set_allowance(&dir, json!(["claimed.txt:1", "claimed.txt:3", "malformed"]));
        let refusal = load(&path).unwrap_err();
        let first = refusal
            .find("entry 1 names a line the input gate would pass.")
            .unwrap();
        let second = refusal
            .find("entry 2 names a line the input gate would pass.")
            .unwrap();
        let third = refusal.find("entry 3 must name a repository file").unwrap();
        assert!(first < second && second < third);
        assert!(refusal.contains("claimed.txt:2 (credential)"));
        assert!(!refusal.contains(&line));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn input_check_uses_the_requested_commit_and_reports_each_package() {
        let (dir, path, line) = input_fixture();
        let mut wave: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        wave["packages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"two", "args":"args.json", "after":["one"]}));
        fs::write(&path, wave.to_string()).unwrap();
        let refusal = load(&path).unwrap_err();
        assert!(refusal.contains("package one:") && refusal.contains("package two:"));
        assert!(!refusal.contains(&line));
        set_allowance(&dir, json!(["claimed.txt:2"]));
        let plan = load(&path).unwrap();
        let git = Git::new(&dir);
        let base = git.rev("HEAD^{commit}").unwrap();
        let value = ["rk-", "zyxwvutsrqponmlk1234567890"].concat();
        let later = format!("{}{}{}\"", "api_", "key = \"", value);
        fs::write(
            dir.join("claimed.txt"),
            format!("ordinary\n{line}\nother\n{later}\n"),
        )
        .unwrap();
        git.run(&["add", "claimed.txt"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=disabled-hooks",
            "commit",
            "--no-verify",
            "-q",
            "-m",
            "later",
        ])
        .unwrap();
        assert!(validate_inputs(&plan, &base).is_ok());
        drop(git);
        let tip = Git::new(&dir).rev("HEAD^{commit}").unwrap();
        let refusal = validate_inputs(&plan, &tip).unwrap_err();
        assert!(refusal.contains("claimed.txt:4 (credential)"));
        assert!(!refusal.contains(&later));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn windows_filename_ids() {
        for id in ["CON", "nul.txt", "Lpt9.log", "com1", "name.", ".", ".."] {
            assert!(!safe_id(id), "{id}");
        }
        for id in ["console", "com0", "lpt10", "build.txt"] {
            assert!(safe_id(id), "{id}");
        }
        let dir = std::env::temp_dir().join(format!(
            "wave-ids-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("a.json"),
            json!({"label":"pkg","brief":"brief","repo":dir,"files":["src"]}).to_string(),
        )
        .unwrap();
        let path = dir.join("wave.json");
        fs::write(&path, json!({"label":"wave","repo":dir,"packages":[{"id":"Build","args":"a.json"},{"id":"build","args":"a.json"}]}).to_string()).unwrap();
        assert!(load(&path).unwrap_err().contains("duplicate package id"));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn parser_and_validation_refusals() {
        let dir = std::env::temp_dir().join(format!(
            "wave-plan-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let repo = dir.to_string_lossy().to_string();
        let args =
            |files: Vec<&str>| json!({"label":"pkg","brief":"brief","repo":repo,"files":files});
        fs::write(dir.join("a.json"), args(vec!["src"]).to_string()).unwrap();
        fs::write(dir.join("b.json"), args(vec!["src/file"]).to_string()).unwrap();
        let path = dir.join("wave.json");
        let mut v = json!({"label":"wave","repo":repo,"packages":[{"id":"a","args":"a.json"},{"id":"b","args":"b.json","after":["a"]}]});
        let write = |v: &Value| fs::write(&path, v.to_string()).unwrap();
        write(&v);
        let p = load(&path).unwrap();
        assert_eq!(p.max_parallel, 2);
        assert_eq!(p.layers, vec![vec!["a"], vec!["b"]]);
        assert_eq!(p.packages[0].isolated_args["isolated"], true);
        v["packages"][0]["after"] = json!(["b"]);
        write(&v);
        assert!(load(&path).unwrap_err().contains("cycle:"));
        v["packages"][0]["after"] = json!(["missing"]);
        write(&v);
        assert!(load(&path).unwrap_err().contains("unknown after"));
        v["packages"][0]["after"] = json!([]);
        v["packages"][1]["after"] = json!([]);
        write(&v);
        assert!(load(&path).unwrap_err().contains("overlap"));
        v["derived"] = json!(["src/file"]);
        write(&v);
        assert!(load(&path).is_ok());
        v["packages"][0]["args"] = json!("missing.json");
        write(&v);
        assert!(load(&path).unwrap_err().contains("missing.json"));
        v["packages"][0]["args"] = json!("a.json");
        fs::write(
            dir.join("a.json"),
            json!({"label":"pkg","brief":"brief","repo":dir.join("foreign"),"files":["src"]})
                .to_string(),
        )
        .unwrap();
        write(&v);
        assert!(load(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}

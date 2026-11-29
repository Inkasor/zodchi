use crate::harness::World;
use serde_json::json;
use std::{fs, io, path::Path};

pub fn run(
    bin: &Path,
    out: &Path,
    mutation: Option<&str>,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let mut w = World::new(out, scratch)?;
    let result = execute(&mut w, bin, mutation);
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    let record = json!({"scenario": "gateway-wait-keys-first-missing", "root": w.root, "commands": w.commands, "assertions": w.assertions, "verdict": verdict});
    fs::write(
        out.join("gateway-wait-keys-first-missing.json"),
        serde_json::to_vec_pretty(&record)?,
    )?;
    // Log only step numbers, executable names and assertion names, keeping raw data local.
    let mut log = String::new();
    for (i, command) in record["commands"].as_array().unwrap().iter().enumerate() {
        let program = command["program"]
            .as_str()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|p| p.to_str())
            .unwrap_or("?");
        log.push_str(&format!(
            "command {i}: {program} exit {}{}\n",
            command["code"],
            if command.get("error").is_some() {
                " (launch or capture error)"
            } else {
                ""
            }
        ));
    }
    for assertion in record["assertions"].as_array().unwrap() {
        log.push_str(&format!(
            "assertion {}: {}\n",
            assertion["name"].as_str().unwrap_or("?"),
            if assertion["passed"] == true {
                "pass"
            } else {
                "fail"
            }
        ));
    }
    log.push_str(&format!("scenario {verdict}\n"));
    fs::write(out.join("gateway-wait-keys-first-missing.log"), log)?;
    result
}

fn execute(w: &mut World, bin: &Path, mutation: Option<&str>) -> io::Result<()> {
    let repo = w.repo.clone();
    let root = w.root.clone();
    fs::create_dir_all(&repo)?;
    let (code, _, _) = w.command(
        Path::new("git"),
        &[
            "-c".into(),
            "init.defaultBranch=main".into(),
            "init".into(),
            "-q".into(),
            repo.to_string_lossy().into_owned(),
        ],
        &root,
    )?;
    w.assertion("git init repo".into(), code == 0)?;
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n")?;
    let list = repo.join("wait-keys-order.json");
    let bytes = b"{\"jobs\":[{\"key\":\"present\"}]}";
    fs::write(&list, bytes)?;
    let mut exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    if mutation == Some("executable") {
        let other = w.root.join("other");
        fs::create_dir(&other)?;
        let copy = other.join(exe.file_name().unwrap());
        fs::copy(&exe, &copy)?;
        exe = copy;
    }
    let cases = [
        ("--any", "present,missing1,missing2,missing3", "missing1"),
        ("--all", "missing3,present,missing2,missing1", "missing3"),
    ];
    for attempt in 0..12 {
        for (mode, keys, missing) in cases {
            if mutation == Some("omit") && attempt == 11 && mode == "--all" {
                continue;
            }
            let keys = if mutation == Some("order") && attempt == 0 && mode == "--any" {
                "present,missing1,missing3,missing2"
            } else {
                keys
            };
            let cwd = if mutation == Some("cwd") && attempt == 0 && mode == "--any" {
                let child = repo.join("child");
                fs::create_dir_all(&child)?;
                child
            } else {
                repo.clone()
            };
            let diagnostic_control =
                mutation == Some("diagnostic") && attempt == 0 && mode == "--any";
            let config = root.join("gateway-wait-keys-first-missing/zodchi-home/config.json");
            if diagnostic_control {
                fs::write(&config, "invalid json")?;
            }
            let (code, _, err) = w.command(
                &exe,
                &[
                    "wait".into(),
                    mode.into(),
                    "--list".into(),
                    list.to_string_lossy().into_owned(),
                    "--keys".into(),
                    keys.into(),
                ],
                &cwd,
            )?;
            if diagnostic_control {
                fs::remove_file(config)?;
            }
            w.assertion(format!("{mode} attempt {} exits 1", attempt + 1), code == 1)?;
            w.assertion(
                format!("{mode} attempt {} reports {missing}", attempt + 1),
                err.contains(&format!("{}: no entry for '{missing}'", list.display())),
            )?;
        }
    }
    Ok(())
}

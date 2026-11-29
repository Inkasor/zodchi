use crate::harness::World;
use std::{fs, io, path::Path};

pub fn wait_many(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let mut w = World::for_scenario(out, scratch, "gateway-wait-many")?;
    let result = (|| {
        fs::create_dir_all(&w.repo)?;
        let repo = w.repo.clone();
        let root = w.root.clone();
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
        let exe = bin.join(if cfg!(windows) {
            "zodchi.exe"
        } else {
            "zodchi"
        });
        wait_many_preflight(&mut w, &exe)?;
        wait_many_any(&mut w, &exe)?;
        wait_many_remaining(&mut w, &exe)
    })();
    for key in ["a", "b", "c", "d", "e"] {
        let _ = w.release(key);
    }
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join("gateway-wait-many.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "scenario": "gateway-wait-many", "root": w.root, "commands": w.commands,
            "assertions": w.assertions, "verdict": verdict
        }))?,
    )?;
    result
}

pub fn submit(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let mut w = World::for_scenario(out, scratch, "gateway-batch-submit")?;
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let fixture = std::env::var_os("ZODCHI_E2E_GATEWAY_BATCH_FIXTURE");
    let trial_delivery = fixture.is_some()
        || std::env::var_os("ZODCHI_E2E_GATEWAY_BATCH_DELIVERY").is_some();
    let result = (|| {
        fs::create_dir_all(&w.repo)?;
        let repo = w.repo.clone();
        let root = w.root.clone();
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
        // Apply the explicit trial fixture to the CLI calls after Git setup.
        if let Some(path) = &fixture {
            w.set_command_fixture(&exe, path.as_os_str().into())?;
        }
        submit_preflight(&mut w, &exe)
    })();
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join("gateway-batch-submit.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "scenario": "gateway-batch-submit", "root": w.root, "commands": w.commands,
            "assertions": w.assertions, "verdict": verdict
        }))?,
    )?;
    result?;
    if trial_delivery {
        record_trial_delivery(&mut w, &exe)?;
    }
    Ok(())
}

fn record_trial_delivery(w: &mut World, exe: &Path) -> io::Result<()> {
    // Record a new wait on the completed jobs after the original trace is saved.
    let jobs = r#"[{"key":"plain","out":"delivered/plain.txt"},{"key":"attached","out":"delivered/attached.txt"},{"key":"structured","out":"delivered/structured.json"},{"key":"k1","out":"delivered/k1.txt"},{"key":"k2","out":"delivered/k2.txt"}]"#;
    let file = list(w, "trial-delivery", jobs, None)?;
    w.out = w.out.join("delivery");
    fs::create_dir(&w.out)?;
    w.commands.clear();
    let result = call(
        w,
        exe,
        &["wait", "--all", "--list", &file, "--wait-sec", "30"],
    );
    fs::write(
        w.out.join("command.json"),
        serde_json::to_vec_pretty(&w.commands[0])?,
    )?;
    let (code, _, _) = result?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "trial delivery wait exited {code}"
        )));
    }
    Ok(())
}

// The caller supplies a JSON string in Node's property order: list input bytes
// are part of the paired record, not just the parsed value.
fn list(w: &World, name: &str, jobs: &str, role: Option<&str>) -> io::Result<String> {
    let file = w.repo.join(format!("{name}.json"));
    let contents = match role {
        Some(role) => format!("{{\"role\":{role},\"jobs\":{jobs}}}"),
        None => format!("{{\"jobs\":{jobs}}}"),
    };
    fs::write(&file, contents)?;
    Ok(file.to_string_lossy().into_owned())
}

fn call(w: &mut World, exe: &Path, args: &[&str]) -> io::Result<(i32, String, String)> {
    let cwd = w.repo.clone();
    w.command(
        exe,
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        &cwd,
    )
}

fn absent(w: &mut World, exe: &Path, key: &str) -> io::Result<()> {
    w.assertion(
        format!("no job folder for {key}"),
        !w.repo.join(".agent-tmp/gateway").join(key).exists(),
    )?;
    let (code, out, _) = call(w, exe, &["status", "--json", key])?;
    let rows: serde_json::Value = serde_json::from_str(&out)?;
    w.assertion(
        format!("no status for {key}"),
        code == 2 && rows == serde_json::json!([]),
    )
}

// Initial collision and argument-validation portion of gateway-wait-many.
#[allow(dead_code)]
fn wait_many_preflight(w: &mut World, exe: &Path) -> io::Result<()> {
    let plain = w
        .prompt("plain.md", "plain prompt")?
        .to_string_lossy()
        .into_owned();
    for (key, role) in [("text-job", "ask"), ("x", "picture")] {
        let (code, _, _) = call(
            w,
            exe,
            &["submit", "--key", key, "--role", role, "--prompt", &plain],
        )?;
        w.assertion(format!("store {key} separately"), code == 0)?;
    }
    for (name, first, second) in [
        ("same", "Output.md", "Output.md"),
        ("siblings", "img/p.png", "img/p-2.png"),
    ] {
        let jobs = format!(
            "[{{\"key\":\"x\",\"out\":\"{first}\"}},{{\"key\":\"text-job\",\"out\":\"{second}\"}}]"
        );
        let file = list(w, name, &jobs, None)?;
        let (code, _, err) = call(
            w,
            exe,
            &["wait", "--all", "--list", &file, "--wait-sec", "0"],
        )?;
        w.assertion(format!("refuse {name} collision"), code == 1)?;
        let has_x = err
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|part| part == "x");
        w.assertion(
            "collision identifies both owners and path".into(),
            has_x
                && err.contains("text-job")
                && err.contains(
                    Path::new(second)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .as_ref(),
                ),
        )?;
        w.assertion(
            "collision writes nothing".into(),
            !w.repo.join(first).exists() && !w.repo.join(second).exists(),
        )?;
    }
    let form = list(w, "form", "[{\"key\":\"text-job\"}]", None)?;
    let empty = list(w, "empty", "[]", None)?;
    let repeat = list(w, "repeat", "[{\"key\":\"x\"},{\"key\":\"x\"}]", None)?;
    let cases: Vec<Vec<&str>> = vec![
        vec!["--list", &form],
        vec!["--all"],
        vec!["--all", "--any", "--list", &form],
        vec!["--all", "--key", "text-job"],
        vec!["--all", "--list", &form, "--out", "wrong.md"],
        vec!["--all", "--keys", ""],
        vec!["--any", "--keys", "text-job,text-job"],
        vec!["--all", "--list", &empty],
        vec!["--all", "--keys", "x", "--keys", "x"],
        vec!["--all", "--keys", "../bad"],
        vec!["--all", "--list", &repeat],
    ];
    for args in cases {
        let mut full = vec!["wait"];
        full.extend_from_slice(&args);
        full.extend_from_slice(&["--wait-sec", "2"]);
        let (code, _, err) = call(w, exe, &full)?;
        w.assertion(
            format!("refuse wait {}", args.join(" ")),
            code == 1 && !err.trim().is_empty(),
        )?;
    }
    Ok(())
}

// Store a group together so that batch waits exercise the same list and output
// destinations as the Node scenario. Callers release every key on all exits.
#[allow(dead_code)]
fn held(w: &mut World, exe: &Path, keys: &[&str]) -> io::Result<String> {
    let mut jobs = Vec::new();
    for key in keys {
        let prompt = w.prompt(&format!("{key}.md"), &format!("HOLD:{key}"))?;
        jobs.push(format!(
            "{{\"key\":{},\"prompt\":{},\"out\":{}}}",
            serde_json::to_string(key)?,
            serde_json::to_string(&prompt)?,
            serde_json::to_string(&format!("{key}.out"))?,
        ));
    }
    let file = list(
        w,
        &format!("held-{}", keys.join("-")),
        &format!("[{}]", jobs.join(",")),
        Some("\"ask\""),
    )?;
    let (code, _, _) = call(w, exe, &["submit", "--list", &file])?;
    w.assertion("store held jobs".into(), code == 0)?;
    for key in keys {
        w.wait_entered(key, std::time::Duration::from_secs(30))?;
    }
    Ok(file)
}

struct ExpectedWaitReport<'a> {
    code: i32,
    mode: &'a str,
    keys: &'a [&'a str],
    done: &'a [&'a str],
    pending: &'a [&'a str],
}

#[allow(dead_code)]
fn check_report(
    w: &mut World,
    code: i32,
    out: &str,
    expected: ExpectedWaitReport<'_>,
) -> io::Result<serde_json::Value> {
    let ExpectedWaitReport {
        code: expected_code,
        mode,
        keys,
        done,
        pending,
    } = expected;
    w.assertion(format!("exit code of --{mode}"), code == expected_code)?;
    let report: serde_json::Value = serde_json::from_str(out)?;
    let jobs = report["jobs"]
        .as_array()
        .ok_or_else(|| io::Error::other("jobs is not an array"))?;
    w.assertion(
        "ordered jobs and final and pending keys".into(),
        report["mode"] == mode
            && jobs
                .iter()
                .map(|job| job["key"].as_str())
                .collect::<Vec<_>>()
                == keys.iter().map(|key| Some(*key)).collect::<Vec<_>>()
            && report["done"] == serde_json::json!(done)
            && report["pending"] == serde_json::json!(pending),
    )?;
    w.assertion(
        "every job has elapsed seconds and a written array".into(),
        jobs.iter().all(|job| {
            job["elapsedSeconds"]
                .as_f64()
                .is_some_and(|n| n.is_finite() && n >= 0.0 && n.fract() == 0.0)
                && job["written"].is_array()
        }),
    )?;
    Ok(report)
}

#[allow(dead_code)]
fn start_wait(
    w: &World,
    exe: &Path,
    mode: &str,
    file: &str,
) -> io::Result<crate::harness::PendingCommand> {
    let args = ["wait", mode, "--list", file, "--wait-sec", "30"]
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    w.start_command(exe, &args, &w.repo)
}

#[allow(dead_code)]
fn still_waiting(
    w: &mut World,
    command: &crate::harness::PendingCommand,
    message: &str,
) -> io::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !command.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    w.assertion(message.into(), !command.is_finished())
}

#[allow(dead_code)]
fn delivered(w: &mut World, row: &serde_json::Value, output: &str) -> io::Result<()> {
    let key = row["key"].as_str().unwrap_or("");
    let expected = w.repo.join(output);
    let written = row["written"].as_array();
    let matches = written.is_some_and(|paths| {
        paths.len() == 1
            && paths[0].as_str().is_some_and(|path| {
                let path = Path::new(path);
                path.is_absolute()
                    && fs::canonicalize(path)
                        .ok()
                        .zip(fs::canonicalize(&expected).ok())
                        .is_some_and(|(a, b)| a == b)
            })
    });
    w.assertion(
        format!("{key} delivered to {output}"),
        row["status"] == "succeeded" && matches && expected.exists(),
    )
}

// First held pair of gateway-wait-many. The caller must release a and b on
// every error path, including a failure before a pending wait is joined.
#[allow(dead_code)]
fn wait_many_any(w: &mut World, exe: &Path) -> io::Result<()> {
    use std::time::{Duration, Instant};
    let file = held(w, exe, &["a", "b"])?;
    let started = Instant::now();
    let (code, _, err) = call(
        w,
        exe,
        &[
            "wait",
            "--all",
            "--keys",
            "b,missing-job",
            "--wait-sec",
            "30",
        ],
    )?;
    w.assertion(
        "unknown key after a running job is reported before waiting".into(),
        code == 1 && err.contains("missing-job") && started.elapsed() < Duration::from_secs(10),
    )?;
    let any = start_wait(w, exe, "--any", &file)?;
    still_waiting(w, &any, "--any blocks with both turns held")?;
    let released = Instant::now();
    w.release("a")?;
    let (code, out, _) = any.finish(w)?;
    w.assertion(
        "--any wakes on completion before its deadline".into(),
        released.elapsed() < Duration::from_secs(15),
    )?;
    let report = check_report(
        w,
        code,
        &out,
        ExpectedWaitReport {
            code: 0,
            mode: "any",
            keys: &["a", "b"],
            done: &["a"],
            pending: &["b"],
        },
    )?;
    delivered(w, &report["jobs"][0], "a.out")?;
    w.assertion(
        "pending b has no delivery".into(),
        report["jobs"][1]["status"] == "running"
            && report["jobs"][1]["written"] == serde_json::json!([])
            && !w.repo.join("b.out").exists(),
    )?;
    w.release("b")?;
    let (code, _, _) = call(w, exe, &["wait", "--key", "b", "--wait-sec", "30"])?;
    w.assertion("b finishes before the next held pair".into(), code == 0)?;
    let (code, out, _) = call(w, exe, &["wait", "--key", "a"])?;
    let legacy: serde_json::Value = serde_json::from_str(&out)?;
    w.assertion(
        "legacy wait keeps its single-job result".into(),
        code == 0 && legacy["job"]["key"] == "a" && legacy["job"]["status"] == "succeeded",
    )
}

#[allow(dead_code)]
fn wait_many_remaining(w: &mut World, exe: &Path) -> io::Result<()> {
    use std::time::{Duration, Instant};
    let pair = held(w, exe, &["c", "d"])?;
    let all = start_wait(w, exe, "--all", &pair)?;
    still_waiting(w, &all, "--all blocks with both turns held")?;
    w.release("c")?;
    still_waiting(w, &all, "--all keeps waiting after c is released")?;
    w.assertion(
        "no delivery before --all completes".into(),
        !w.repo.join("c.out").exists() && !w.repo.join("d.out").exists(),
    )?;
    w.release("d")?;
    let (code, out, _) = all.finish(w)?;
    let report = check_report(
        w,
        code,
        &out,
        ExpectedWaitReport {
            code: 0,
            mode: "all",
            keys: &["c", "d"],
            done: &["c", "d"],
            pending: &[],
        },
    )?;
    for key in ["c", "d"] {
        let row = &report["jobs"][if key == "c" { 0 } else { 1 }];
        delivered(w, row, &format!("{key}.out"))?;
    }
    held(w, exe, &["e"])?;
    for mode in ["all", "any"] {
        let start = Instant::now();
        let (code, out, _) = call(
            w,
            exe,
            &[
                "wait",
                &format!("--{mode}"),
                "--keys",
                "e",
                "--wait-sec",
                "2",
            ],
        )?;
        let report = check_report(
            w,
            code,
            &out,
            ExpectedWaitReport {
                code: 3,
                mode,
                keys: &["e"],
                done: &[],
                pending: &["e"],
            },
        )?;
        w.assertion(
            "timeout leaves e pending".into(),
            report["jobs"][0]["status"] == "running"
                && report["jobs"][0]["written"] == serde_json::json!([])
                && !w.repo.join("e.out").exists(),
        )?;
        w.assertion(
            "wait reached its deadline".into(),
            start.elapsed() >= Duration::from_millis(1900),
        )?;
    }
    w.release("e")?;
    let (code, _, _) = call(w, exe, &["wait", "--key", "e", "--wait-sec", "30"])?;
    w.assertion("e finishes".into(), code == 0)?;
    let subset = list(
        w,
        "subset",
        r#"[{"key":"a","out":"subset/a","ignored":true},{"key":"b","out":"subset/b","ignored":true},{"key":"c","out":"subset/c","ignored":true}]"#,
        None,
    )?;
    let (code, out, _) = call(w, exe, &["wait", "--any", "--list", &subset, "--keys", "b"])?;
    let report = check_report(
        w,
        code,
        &out,
        ExpectedWaitReport {
            code: 0,
            mode: "any",
            keys: &["b"],
            done: &["b"],
            pending: &[],
        },
    )?;
    delivered(w, &report["jobs"][0], "subset/b")?;
    w.assertion(
        "only the selected file was written".into(),
        !w.repo.join("subset/a").exists() && !w.repo.join("subset/c").exists(),
    )?;
    let prompt = w.prompt("fail.md", "FAIL")?.to_string_lossy().into_owned();
    let (code, _, _) = call(
        w,
        exe,
        &[
            "submit", "--key", "failed", "--role", "ask", "--prompt", &prompt,
        ],
    )?;
    w.assertion("store failing turn".into(), code == 0)?;
    let mixed = list(
        w,
        "mixed",
        r#"[{"key":"failed","out":"failed.out"},{"key":"c","out":"mixed.out"}]"#,
        None,
    )?;
    for mode in ["all", "any"] {
        let (code, out, _) = call(
            w,
            exe,
            &[
                "wait",
                &format!("--{mode}"),
                "--list",
                &mixed,
                "--wait-sec",
                "30",
            ],
        )?;
        let report = check_report(
            w,
            code,
            &out,
            ExpectedWaitReport {
                code: 2,
                mode,
                keys: &["failed", "c"],
                done: &["failed", "c"],
                pending: &[],
            },
        )?;
        w.assertion(
            "the failed job has no delivery".into(),
            report["jobs"][0]["status"] == "failed"
                && report["jobs"][0]["written"] == serde_json::json!([])
                && !w.repo.join("failed.out").exists(),
        )?;
        delivered(w, &report["jobs"][1], "mixed.out")?;
    }
    let unwritable = list(
        w,
        "unwritable",
        r#"[{"key":"a","out":"first.out"},{"key":"b","out":"first.out/b"}]"#,
        None,
    )?;
    let (code, out, err) = call(w, exe, &["wait", "--all", "--list", &unwritable])?;
    w.assertion(
        "a delivery error preserves preceding output and prints only the error".into(),
        code == 1
            && err.contains("deliver b:")
            && out.is_empty()
            && w.repo.join("first.out").exists(),
    )
}

pub fn submit_preflight(w: &mut World, exe: &Path) -> io::Result<()> {
    check_list_fields(w, exe)?;
    for key in ["plain", "attached", "structured"] {
        fs::write(w.repo.join(format!("{key}.md")), format!("marker-{key}"))?;
    }
    fs::write(w.repo.join("notes.md"), "attachment-marker")?;
    let entries = r#"[{"key":"plain","prompt":"plain.md"},{"key":"attached","prompt":"attached.md","attach":["notes.md"]},{"key":"structured","prompt":"structured.md","role":"structured"}]"#;
    let file = list(w, "submit", entries, Some("\"ask\""))?;
    let (code, out, _) = call(w, exe, &["submit", "--list", &file, "--quiet"])?;
    w.assertion("quiet list submission succeeds".into(), code == 0)?;
    let lines: Vec<_> = out.trim_end().lines().collect();
    w.assertion("one line per entry".into(), lines.len() == 3)?;
    for (index, key) in ["plain", "attached", "structured"].iter().enumerate() {
        let valid = ["queued", "running", "succeeded"]
            .iter()
            .any(|state| lines[index].trim_end_matches('\r') == format!("{key} {state}"));
        w.assertion(format!("quiet status for {key} in order"), valid)?;
        let request: serde_json::Value = serde_json::from_slice(&fs::read(
            w.repo
                .join(".agent-tmp/gateway")
                .join(key)
                .join("request.json"),
        )?)?;
        w.assertion(
            format!("stored role for {key}"),
            request["role"]["name"] == if index == 2 { "structured" } else { "ask" },
        )?;
    }
    for reason in [
        "duplicate",
        "role",
        "prompt",
        "out",
        "mixed",
        "field",
        "sibling",
    ] {
        let mut keys: Vec<String> = (0..3).map(|i| format!("{reason}-{i}")).collect();
        if reason == "duplicate" {
            keys[2] = keys[0].clone();
        }
        let mut jobs = Vec::new();
        for i in 0..3 {
            let prompt = if reason == "prompt" && i == 2 {
                "missing.md"
            } else {
                ["plain.md", "attached.md", "structured.md"][i]
            };
            let mut job = format!("{{\"key\":\"{}\",\"prompt\":\"{prompt}\"", keys[i]);
            if reason == "role" && i == 2 {
                job.push_str(",\"role\":\"missing-role\"");
            }
            if reason == "out" && (i == 0 || i == 2) {
                job.push_str(if i == 0 {
                    ",\"out\":\"answer.md\""
                } else {
                    ",\"out\":\"ANSWER.md\""
                });
            }
            if reason == "field" && i == 2 {
                job.push_str(",\"unknownField\":true");
            }
            if reason == "sibling" && i == 0 {
                job.push_str(",\"out\":\"img/p-12.png\"");
            }
            if reason == "sibling" && i == 2 {
                job.push_str(",\"role\":\"picture\",\"out\":\"img/p.png\"");
            }
            job.push('}');
            jobs.push(job);
        }
        let file = list(w, reason, &format!("[{}]", jobs.join(",")), Some("\"ask\""))?;
        let mut args = vec!["submit", "--list", file.as_str()];
        if reason == "mixed" {
            args.extend(["--key", keys[2].as_str()]);
        }
        let (code, _, err) = call(w, exe, &args)?;
        w.assertion(format!("preflight refuses {reason}"), code == 1)?;
        w.assertion(
            "stderr identifies the entry or file".into(),
            err.contains(&keys[2]) || err.contains(&file),
        )?;
        if reason == "field" {
            w.assertion(
                "the unknown field is named".into(),
                err.contains("unknownField"),
            )?;
        }
        for (i, key) in keys.iter().enumerate() {
            if !keys[..i].contains(key) {
                absent(w, exe, key)?;
            }
        }
    }
    let original = w
        .prompt("original.md", "original-marker")?
        .to_string_lossy()
        .into_owned();
    let changed = w
        .prompt("changed.md", "changed-marker")?
        .to_string_lossy()
        .into_owned();
    let fresh = w
        .prompt("fresh.md", "fresh-marker")?
        .to_string_lossy()
        .into_owned();
    let (code, _, _) = call(
        w,
        exe,
        &[
            "submit", "--key", "k2", "--role", "ask", "--prompt", &original,
        ],
    )?;
    w.assertion("store original k2".into(), code == 0)?;
    let jobs = format!("[{{\"key\":\"k1\",\"prompt\":{}}},{{\"key\":\"k2\",\"prompt\":{}}},{{\"key\":\"k3\",\"prompt\":{}}}]", serde_json::to_string(&fresh)?, serde_json::to_string(&changed)?, serde_json::to_string(&changed)?);
    let conflict = list(w, "conflict", &jobs, None)?;
    let (code, _, err) = call(w, exe, &["submit", "--list", &conflict, "--role", "ask"])?;
    w.assertion(
        "submission stops on the conflicting k2".into(),
        code == 1 && err.contains("k2"),
    )?;
    for (key, expected, name) in [
        ("k1", "fresh-marker", "the preceding entry stays stored"),
        (
            "k2",
            "original-marker",
            "k2 still holds its original request",
        ),
    ] {
        let request: serde_json::Value = serde_json::from_slice(&fs::read(
            w.repo
                .join(".agent-tmp/gateway")
                .join(key)
                .join("request.json"),
        )?)?;
        w.assertion(
            name.into(),
            request["prompt"]
                .as_str()
                .is_some_and(|p| p.trim() == expected),
        )?;
    }
    absent(w, exe, "k3")?;
    let (code, _, _) = call(
        w,
        exe,
        &[
            "wait",
            "--all",
            "--keys",
            "plain,attached,structured,k1,k2",
            "--wait-sec",
            "30",
        ],
    )?;
    w.assertion("all submitted jobs finish".into(), code == 0)?;
    let turns = || -> io::Result<Vec<serde_json::Value>> {
        fs::read_to_string(w.codex.join("fake-turns.jsonl"))?
            .lines()
            .map(|line| serde_json::from_str(line).map_err(io::Error::from))
            .collect()
    };
    let all_turns = turns()?;
    for (index, key) in ["plain", "attached", "structured"].iter().enumerate() {
        let needle = format!("marker-{key}");
        let matches: Vec<_> = all_turns
            .iter()
            .filter(|turn| turn["prompt"].as_str().is_some_and(|p| p.contains(&needle)))
            .collect();
        w.assertion(
            format!("one turn with the resolved schema for {key}"),
            matches.len() == 1 && matches[0]["schema"] == (index == 2),
        )?;
        if index == 1 {
            w.assertion(
                "the second prompt includes the attachment".into(),
                matches[0]["prompt"]
                    .as_str()
                    .is_some_and(|p| p.contains("attachment-marker")),
            )?;
        }
    }
    let (code, out, _) = call(w, exe, &["submit", "--list", &file])?;
    w.assertion("repeat succeeds".into(), code == 0)?;
    let response: serde_json::Value = serde_json::from_str(&out)?;
    let rows = response["jobs"].as_array();
    w.assertion(
        "repeat reuses every finished job".into(),
        rows.is_some_and(|rows| {
            rows.len() == 3
                && rows
                    .iter()
                    .zip(["plain", "attached", "structured"])
                    .all(|(row, key)| {
                        row["key"] == key && row["status"] == "succeeded" && row["created"] == false
                    })
        }),
    )?;
    let all_turns = fs::read_to_string(w.codex.join("fake-turns.jsonl"))?
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let count = |needle: &str| {
        all_turns
            .iter()
            .filter(|turn| turn["prompt"].as_str().is_some_and(|p| p.contains(needle)))
            .count()
    };
    for key in ["plain", "attached", "structured"] {
        w.assertion(
            format!("repeat did not rerun {key}"),
            count(&format!("marker-{key}")) == 1,
        )?;
    }
    w.assertion(
        "the partial submission ran only the two original requests".into(),
        [
            count("fresh-marker"),
            count("original-marker"),
            count("changed-marker"),
        ] == [1, 1, 0],
    )
}

// The list-field preflight is shared with gateway-batch-submit. Keep the
// sequence intact: the last call exercises the wait parser, not submit.
pub fn check_list_fields(w: &mut World, exe: &Path) -> io::Result<()> {
    let prompt = w.prompt("batch-list-fields-prompt.txt", "Reply briefly.")?;
    let file = w.repo.join("batch-list-fields.json");
    let key = "batch-list-fields-rejected";
    let cwd = w.repo.clone();
    let file_arg = file.to_string_lossy().into_owned();
    let call = |w: &mut World, args: &[&str]| {
        w.command(
            exe,
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            &cwd,
        )
    };
    let prompt_json = serde_json::to_string(&prompt)?;
    fs::write(&file, format!("{{\"role\":\"ask\",\"jobs\":[{{\"key\":\"{key}\",\"prompt\":{prompt_json}}}],\"roel\":\"ask\"}}"))?;
    let (code, _, err) = call(w, &["submit", "--list", &file_arg])?;
    w.assertion("unknown top-level field is rejected".into(), code == 1)?;
    w.assertion(
        "diagnostic names the list file".into(),
        err.contains(&file_arg),
    )?;
    w.assertion(
        "diagnostic names the unexpected field".into(),
        err.contains("unknown field 'roel'"),
    )?;
    w.assertion(
        "no job is saved".into(),
        !cwd.join(".agent-tmp/gateway").join(key).exists(),
    )?;

    fs::write(&file, "{\"role\":42,\"jobs\":[],\"roel\":\"ask\"}")?;
    let (code, _, err) = call(w, &["submit", "--list", &file_arg])?;
    w.assertion(
        "unknown field with invalid role is rejected".into(),
        code == 1,
    )?;
    w.assertion(
        "top-level fields are checked before the role".into(),
        err.contains("unknown field 'roel'"),
    )?;

    fs::write(&file, "{\"role\":\"ask\",\"jobs\":[{}],\"roel\":\"ask\"}")?;
    let (code, _, err) = call(w, &["submit", "--list", &file_arg])?;
    w.assertion(
        "unknown field with invalid job is rejected".into(),
        code == 1,
    )?;
    w.assertion(
        "top-level fields are checked before jobs".into(),
        err.contains("unknown field 'roel'"),
    )?;

    fs::write(&file, "{\"role\":\"ask\",\"jobs\":[],\"roel\":\"ask\"}")?;
    let (code, _, err) = call(w, &["wait", "--all", "--list", &file_arg])?;
    w.assertion("empty wait list is rejected".into(), code == 1)?;
    w.assertion(
        "wait retains its existing list behavior".into(),
        err.contains("batch wait needs at least one key"),
    )
}

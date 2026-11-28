use crate::harness::World;
use serde_json::{json, Value};
use std::{fs, io, path::Path, time::Duration};

pub fn pipe(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    use std::thread;
    let mut w = World::for_scenario(out, scratch, "cli-submit-pipe")?;
    let result = (|| -> io::Result<()> {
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
        let prompt = w
            .prompt("pipe.md", "HOLD:pipe")?
            .to_string_lossy()
            .into_owned();
        let args: Vec<String> = [
            "submit", "--role", "ask", "--key", "pipe", "--prompt", &prompt,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // Node: spawn with stdout piped and stderr inherited, wait for the hold marker, then release the turn
        // after six seconds, await the exit and stdout EOF (EOF within eight seconds of the marker).
        let release = w.codex.join("fake-release-pipe");
        let marker = w.codex.join("fake-entered-pipe");
        let piped = w.piped_command(
            &exe,
            &args,
            &repo,
            &marker,
            Duration::from_secs(30),
            Duration::from_secs(8),
            move || {
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(6));
                    let _ = fs::write(release, "");
                });
            },
        );
        let piped = match piped {
            Ok(piped) => piped,
            Err(e) => {
                let _ = w.release("pipe");
                return Err(e);
            }
        };
        w.assertion(
            "submit process exited successfully".into(),
            piped.code == Some(0),
        )?;
        let (Some(entered), Some(eof)) = (piped.entered, piped.eof) else {
            return Err(io::Error::other("stdout reached EOF"));
        };
        // Node rounds eofAt - enteredAt, which is negative when the submit closed stdout before the turn
        // entered; a saturated zero gives the same verdict against the 3000 ms bound.
        w.assertion(
            "pipe closed well before the six-second turn ended".into(),
            (eof.saturating_duration_since(entered).as_secs_f64() * 1000.0).round() < 3000.0,
        )?;
        let value: Value = serde_json::from_slice(&piped.stdout)?;
        w.assertion(
            "the pipe carries the usual JSON".into(),
            value["job"]["key"] == "pipe",
        )?;
        let (code, text, _) = call(
            &mut w,
            &exe,
            &[
                "submit", "--quiet", "--role", "ask", "--key", "pipe", "--prompt", &prompt,
            ],
        )?;
        w.assertion("quiet submit reads the same running job".into(), code == 0)?;
        w.assertion(
            "quiet stdout is exactly one key/status line".into(),
            text == "pipe running\n" || text == "pipe running\r\n",
        )?;
        let (code, _, _) = call(&mut w, &exe, &["wait", "--key", "pipe", "--wait-sec", "60"])?;
        w.assertion(
            "the worker completed after its caller exited".into(),
            code == 0,
        )?;
        let turns = fs::read_to_string(w.codex.join("fake-turns.jsonl"))?;
        w.assertion(
            "repeat submit ran the model once".into(),
            turns.trim().split('\n').count() == 1,
        )
    })();
    let _ = w.release("pipe");
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join("cli-submit-pipe.json"),
        serde_json::to_vec_pretty(
            &json!({"scenario":"cli-submit-pipe", "root":w.root, "commands":w.commands, "assertions":w.assertions, "verdict":verdict}),
        )?,
    )?;
    result
}

pub fn status(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let mut w = World::for_scenario(out, scratch, "cli-status")?;
    let result = status_inner(&mut w, bin);
    let _ = w.release("live");
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join("cli-status.json"),
        serde_json::to_vec_pretty(&json!({
            "scenario": "cli-status", "root": w.root, "commands": w.commands,
            "assertions": w.assertions, "verdict": verdict
        }))?,
    )?;
    result
}

fn call(w: &mut World, exe: &Path, args: &[&str]) -> io::Result<(i32, String, String)> {
    let cwd = w.repo.clone();
    w.command(
        exe,
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        &cwd,
    )
}

fn lines_match(s: &str) -> bool {
    let lines: Vec<_> = s.split_inclusive('\n').collect();
    lines.len() == 2
        && [("live", "running"), ("done", "succeeded")]
            .iter()
            .zip(lines)
            .all(|((key, status), line)| {
                let Some(line) = line.strip_suffix('\n') else {
                    return false;
                };
                let line = line.strip_suffix('\r').unwrap_or(line);
                line.strip_prefix(&format!("{key} {status} "))
                    .and_then(|s| s.strip_suffix('s'))
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            })
}

pub fn parallel(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let mut w = World::for_scenario(out, scratch, "cli-parallel-jobs")?;
    let result = parallel_inner(&mut w, bin);
    for key in [
        "reader-1",
        "reader-2",
        "reader-3",
        "reader-4",
        "m-second",
        "a-third",
        "default-1",
        "default-2",
        "default-3",
        "default-4",
        "default-5",
        "writer-1",
        "writer-2",
    ] {
        let _ = w.release(key);
    }
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join("cli-parallel-jobs.json"),
        serde_json::to_vec_pretty(&json!({
            "scenario":"cli-parallel-jobs", "root":w.root, "commands":w.commands,
            "assertions":w.assertions, "verdict":verdict
        }))?,
    )?;
    result
}

fn parallel_submit(w: &mut World, exe: &Path, key: &str, role: &str) -> io::Result<Value> {
    let prompt = w
        .prompt(key, &format!("HOLD:{key}"))?
        .to_string_lossy()
        .into_owned();
    let (code, out, _) = call(
        w,
        exe,
        &["submit", "--role", role, "--key", key, "--prompt", &prompt],
    )?;
    w.assertion(format!("submitted {key}"), code == 0)?;
    let job = serde_json::from_str::<Value>(&out)?["job"].clone();
    w.assertion(
        format!("write access for {key}"),
        job["writes"] == (role == "builder"),
    )?;
    Ok(job)
}

fn parallel_finish(w: &mut World, exe: &Path, key: &str) -> io::Result<Value> {
    w.release(key)?;
    let (code, out, _) = call(w, exe, &["wait", "--key", key, "--wait-sec", "60"])?;
    w.assertion(format!("{key} finished successfully"), code == 0)?;
    Ok(serde_json::from_str::<Value>(&out)?["job"].clone())
}

fn expect_queued(w: &mut World, exe: &Path, key: &str) -> io::Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let (_, out, _) = call(w, exe, &["job", "--key", key])?;
        // Node probes `result.json?.job.workerPid`: stdout that is not JSON is another probe, not a failure.
        let job = serde_json::from_str::<Value>(&out).map_or(Value::Null, |v| v["job"].clone());
        if job["workerPid"].as_u64().is_some_and(|pid| pid != 0) {
            return w.assertion(format!("{key} is queued"), job["status"] == "queued");
        }
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::other("worker did not start"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn parallel_inner(w: &mut World, bin: &Path) -> io::Result<()> {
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
    fs::write(w.zhome.join("config.json"), r#"{"maxParallelJobs":3}"#)?;
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let readers = ["reader-1", "reader-2", "reader-3"];
    for key in readers {
        parallel_submit(w, &exe, key, "ask")?;
    }
    for key in readers {
        w.wait_entered(key, Duration::from_secs(30))?;
    }
    let queued = ["reader-4", "m-second", "a-third"];
    for key in queued {
        let job = parallel_submit(w, &exe, key, "ask")?;
        w.assertion(
            format!("{key} waits while all slots are occupied"),
            job["status"] == "queued",
        )?;
    }
    expect_queued(w, &exe, "reader-4")?;
    let first = parallel_finish(w, &exe, readers[0])?;
    for (i, key) in queued.iter().enumerate() {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !queued[i..]
            .iter()
            .any(|pending| w.codex.join(format!("fake-entered-{pending}")).exists())
        {
            if std::time::Instant::now() >= deadline {
                return Err(io::Error::other("timed out waiting for a queued reader"));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        w.assertion(
            format!("only {key} takes the free slot"),
            queued[i..]
                .iter()
                .filter(|k| w.codex.join(format!("fake-entered-{k}")).exists())
                .copied()
                .collect::<Vec<_>>()
                == vec![*key],
        )?;
        let job = parallel_finish(w, &exe, key)?;
        if i == 0 {
            w.assertion(
                "the fourth reader started after a slot was free".into(),
                job["startedAt"]
                    .as_str()
                    .zip(first["finishedAt"].as_str())
                    .is_some_and(|(start, end)| start >= end),
            )?;
        }
    }
    for key in &readers[1..] {
        parallel_finish(w, &exe, key)?;
    }
    fs::write(w.zhome.join("config.json"), "{}")?;
    let defaults = [
        "default-1",
        "default-2",
        "default-3",
        "default-4",
        "default-5",
    ];
    for key in defaults {
        parallel_submit(w, &exe, key, "ask")?;
    }
    for key in defaults {
        w.wait_entered(key, Duration::from_secs(30))?;
    }
    for key in defaults {
        parallel_finish(w, &exe, key)?;
    }
    parallel_submit(w, &exe, "writer-1", "builder")?;
    w.wait_entered("writer-1", Duration::from_secs(30))?;
    parallel_submit(w, &exe, "writer-2", "builder")?;
    expect_queued(w, &exe, "writer-2")?;
    let first = parallel_finish(w, &exe, "writer-1")?;
    let second = parallel_finish(w, &exe, "writer-2")?;
    w.assertion(
        "the writers never overlapped".into(),
        second["startedAt"]
            .as_str()
            .zip(first["finishedAt"].as_str())
            .is_some_and(|(start, end)| start >= end),
    )?;
    for value in [json!(0), json!(-1), json!(1.5), json!("3"), Value::Null] {
        fs::write(
            w.zhome.join("config.json"),
            serde_json::to_vec(&json!({"maxParallelJobs":value}))?,
        )?;
        let (code, _, err) = call(w, &exe, &["roles"])?;
        w.assertion(
            "a defaulted limit still permits gateway commands".into(),
            code == 0,
        )?;
        w.assertion(
            format!("fallback diagnostic for {value}"),
            err.contains("no limit on parallel jobs") == (value != json!(0)),
        )?;
    }
    Ok(())
}

fn status_inner(w: &mut World, bin: &Path) -> io::Result<()> {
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
    let done = w.prompt("done.md", "finish")?;
    let live = w.prompt("live.md", "HOLD:live")?;
    let done = done.to_string_lossy();
    let live = live.to_string_lossy();
    let (code, _, _) = call(
        w,
        &exe,
        &[
            "run",
            "--role",
            "ask",
            "--key",
            "done",
            "--prompt",
            &done,
            "--wait-sec",
            "10",
        ],
    )?;
    w.assertion("the first job finished".into(), code == 0)?;
    let (code, _, _) = call(
        w,
        &exe,
        &[
            "submit", "--role", "ask", "--key", "live", "--prompt", &live,
        ],
    )?;
    w.assertion("the second job was submitted".into(), code == 0)?;
    w.wait_entered("live", Duration::from_secs(30))?;
    let (code, out, _) = call(w, &exe, &["status", "live", "done"])?;
    w.assertion("polling succeeds for both states".into(), code == 0)?;
    w.assertion(
        "one elapsed time and status per key, in order".into(),
        lines_match(&out),
    )?;
    let (code, out, _) = call(w, &exe, &["status", "done", "--json", "live"])?;
    w.assertion("JSON poll succeeds".into(), code == 0)?;
    let rows: Value = serde_json::from_str(&out)?;
    let rows = rows
        .as_array()
        .ok_or_else(|| io::Error::other("status is not an array"))?;
    w.assertion(
        "one ordered JSON array".into(),
        rows.len() == 2
            && rows[0]["key"] == "done"
            && rows[0]["status"] == "succeeded"
            && rows[1]["key"] == "live"
            && rows[1]["status"] == "running",
    )?;
    w.assertion(
        "JSON elapsed times are seconds".into(),
        rows.iter().all(|r| {
            r["elapsedSeconds"]
                .as_f64()
                .is_some_and(|n| n.is_finite() && n >= 0.0 && n.fract() == 0.0)
        }),
    )?;
    let (code, out, err) = call(w, &exe, &["status", "live", "missing", "done"])?;
    w.assertion("a missing key makes the poll exit 2".into(), code == 2)?;
    w.assertion(
        "the missing key is diagnosed and both known keys are printed".into(),
        err.contains("No job missing") && lines_match(&out),
    )?;
    for args in [&[][..], &["--json"], &["--root"], &["--bad", "live"]] {
        let mut full = vec!["status"];
        full.extend_from_slice(args);
        let (code, _, _) = call(w, &exe, &full)?;
        w.assertion("a malformed status call exits 2".into(), code == 2)?;
    }
    for args in [&["job"][..], &["wait", "--wait-sec", "0"]] {
        let mut full = args.to_vec();
        full.extend_from_slice(&["--key", "live"]);
        let (code, _, _) = call(w, &exe, &full)?;
        w.assertion("existing running-job exit code".into(), code == 3)?;
    }
    w.release("live")?;
    let (code, _, _) = call(w, &exe, &["wait", "--key", "live", "--wait-sec", "60"])?;
    w.assertion("the second job finished".into(), code == 0)
}

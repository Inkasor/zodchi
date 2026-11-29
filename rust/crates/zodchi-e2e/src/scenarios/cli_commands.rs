use crate::harness::World;
use serde_json::{Map, Value, json};
use std::{
    fs, io,
    path::Path,
    thread,
    time::{Duration, Instant},
};

pub const ID: &str = "cli-commands";

pub fn run(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let mut w = World::for_scenario(out, scratch, ID)?;
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let mut shipped = Value::Null;
    let mut worlds = Vec::new();
    let result = (|| -> io::Result<()> {
        init(&mut w)?;
        let (code, stdout) = cli(&mut w, &exe, &["help"])?;
        w.assertion(
            "help prints the usage".into(),
            code == 0 && stdout.contains("Usage: zodchi"),
        )?;
        let (code, _) = cli(&mut w, &exe, &["frobnicate"])?;
        w.assertion("an unknown command exits 1".into(), code == 1)?;

        let roles = w.checkout()?.join("roles");
        let mut files = Vec::new();
        for name in entries(&roles)?.ok_or_else(|| io::Error::other("missing shipped roles"))? {
            files.push(json!([name, fs::read(roles.join(&name))?]));
        }
        shipped = json!({"dir": roles, "files": files});
        let repo = w.repo.clone();
        let (code, stdout) = command(&mut w, &exe, &["roles"], &repo, &roles)?;
        let rows = serde_json::from_str::<Value>(&stdout).unwrap_or(Value::Null);
        w.assertion("roles prints a list".into(), code == 0 && rows.is_array())?;
        let rows = rows.as_array().unwrap();
        w.assertion(
            "every role of this repository loads".into(),
            rows.iter().all(|row| !truthy(&row["error"])),
        )?;
        w.assertion(
            format!("the repository has its roles ({})", rows.len()),
            rows.len() >= 10,
        )?;

        let (code, stdout) = cli(&mut w, &exe, &["account"])?;
        let account: Value = serde_json::from_str(&stdout)?;
        w.assertion(
            "account shows the sign-in, masked".into(),
            code == 0
                && account["connected"] == true
                && account["plan"] == "plus"
                && account["email"] == "t***@example.org",
        )?;
        let (code, stdout) = cli(&mut w, &exe, &["check", "--role", "ask"])?;
        let check: Value = serde_json::from_str(&stdout)?;
        w.assertion(
            "check opens the thread of the role and starts no turn".into(),
            code == 0 && check["ok"] == true && check["sandbox"] == "read-only",
        )?;
        let turns = read(&w.codex.join("fake-turns.jsonl"))?.unwrap_or_default();
        let turns = turns
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .map(serde_json::from_slice::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        w.assertion("no turn ran".into(), turns.is_empty())?;
        worlds.push(observe(&w)?);

        w = w.next_unsigned_fixture("cli-commands-unsigned")?;
        init(&mut w)?;
        let prompt = w.prompt("p.md", "hi\n")?;
        let (code, stdout) = cli(
            &mut w,
            &exe,
            &[
                "run",
                "--role",
                "ask",
                "--key",
                "s1",
                "--prompt",
                &prompt.to_string_lossy(),
                "--wait-sec",
                "60",
            ],
        )?;
        let job: Value = serde_json::from_str(&stdout)?;
        w.assertion(
            "without a sign-in the job ends auth_required".into(),
            code == 2 && job["job"]["status"] == "auth_required",
        )?;
        worlds.push(observe(&w)?);
        Ok(())
    })();
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join(format!("{ID}.json")),
        serde_json::to_vec_pretty(&json!({
            "scenario": ID, "root": w.root, "commands": w.commands, "assertions": w.assertions,
            "verdict": verdict, "shippedRoles": shipped, "worlds": worlds,
        }))?,
    )?;
    result
}

// The legacy assertion filters role errors using JavaScript truthiness.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

fn init(w: &mut World) -> io::Result<()> {
    let repo = w.repo.clone();
    fs::create_dir_all(&repo)?;
    let (code, _) = command(
        w,
        Path::new("git"),
        &[
            "-c",
            "init.defaultBranch=main",
            "init",
            "-q",
            &repo.to_string_lossy(),
        ],
        &w.root.clone(),
        &w.roles.clone(),
    )?;
    w.assertion("git init repo".into(), code == 0)?;
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n")
}

fn cli(w: &mut World, exe: &Path, args: &[&str]) -> io::Result<(i32, String)> {
    command(w, exe, args, &w.repo.clone(), &w.roles.clone())
}

fn command(
    w: &mut World,
    exe: &Path,
    args: &[&str],
    cwd: &Path,
    roles: &Path,
) -> io::Result<(i32, String)> {
    let fake = w
        .checkout()?
        .join("scripts")
        .join("e2e")
        .join("fake-codex.mjs");
    let slot = w.dir.join("check-slot");
    let paths: [(&str, &Path); 7] = [
        ("HOME", &w.home),
        ("USERPROFILE", &w.home),
        ("ZODCHI_HOME", &w.zhome),
        ("CODEX_HOME", &w.codex),
        ("ZODCHI_ROLES", roles),
        ("ZODCHI_CODEX_BIN", &fake),
        ("ZODCHI_CHECK_SLOT_DIR", &slot),
    ];
    let values = paths.map(|(key, path)| (key, path.to_string_lossy().into_owned()));
    let env: Vec<_> = values
        .iter()
        .map(|(key, path)| (*key, path.as_str()))
        .chain([("GIT_TERMINAL_PROMPT", "0"), ("LC_ALL", "C"), ("TZ", "UTC")])
        .collect();
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let result = w.command_with_env(exe, &args, cwd, &env);
    let entry = w.commands.last_mut().unwrap();
    entry["env"] = json!(
        env.into_iter()
            .collect::<std::collections::BTreeMap<_, _>>()
    );
    let (code, stdout, _) = result?;
    if matches!(args[0].as_str(), "account" | "check") {
        entry["fakeExitedBytes"] = json!(read(&w.codex.join("fake-exited"))?);
    }
    Ok((code, stdout))
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn entries(path: &Path) -> io::Result<Option<Vec<String>>> {
    let dir = match fs::read_dir(path) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut names = dir
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(Some(names))
}

fn observe(w: &World) -> io::Result<Value> {
    const GATEWAY: &str = "repo/.agent-tmp/gateway";
    let job = format!("{GATEWAY}/s1");
    // The CLI can return after final.json is visible and before job.json is updated.
    if let Some(final_bytes) = read(&w.dir.join(&job).join("final.json"))? {
        let deadline = Instant::now() + Duration::from_secs(2);
        while read(&w.dir.join(&job).join("job.json"))?.as_ref() != Some(&final_bytes) {
            if Instant::now() >= deadline {
                return Err(io::Error::other("job.json did not mirror final.json"));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    let mut files = Map::new();
    for name in [
        "repo/.git/HEAD",
        "repo/.gitignore",
        "roles/ask.json",
        "codex-home/fake-auth.json",
        "codex-home/fake-turns.jsonl",
        "codex-home/fake-exited",
        "prompts/p.md",
    ]
    .map(String::from)
    .into_iter()
    .chain(
        [
            "job.json",
            "final.json",
            "request.json",
            "worker.lock",
            "codex-stderr.log",
        ]
        .map(|name| format!("{job}/{name}")),
    ) {
        files.insert(name.clone(), json!(read(&w.dir.join(name))?));
    }
    Ok(
        json!({"dir": w.dir, "codexFiles": entries(&w.codex)?, "jobs": entries(&w.dir.join(GATEWAY))?,
        "jobFiles": entries(&w.dir.join(job))?, "files": files}),
    )
}

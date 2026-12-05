use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{git, FlowWorld, FIXED, STUB},
    harness::{real_path, selected_codex_fixture, World},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, ErrorKind},
    net::SocketAddrV4,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const MATH: &str = "src/math.mjs";

struct PackageGuide {
    help: Value,
    rerun: Vec<String>,
}

impl PackageGuide {
    fn read(w: &mut World, f: &FlowWorld, exe: &Path) -> io::Result<Self> {
        let cwd = w.dir.clone();
        let guide = invoke(
            w,
            exe,
            &cwd,
            &[
                "flow",
                "guide",
                "--repo",
                &f.repo.to_string_lossy(),
                "--json",
            ],
            &[],
        )?;
        w.assertion(
            "the guide describes the selected package base".into(),
            guide.code == 0
                && guide.value["schemaVersion"] == 1
                && guide.value["target"]["head"] == f.base,
        )?;
        let routes = guide.value["routes"]["workflows"]
            .as_array()
            .ok_or_else(|| io::Error::other("missing guide workflow routes"))?;
        let package = routes
            .iter()
            .find(|route| route["name"] == "code-package")
            .ok_or_else(|| io::Error::other("guide has no code-package route"))?;
        let help: Vec<String> = serde_json::from_value(package["help"].clone())?;
        w.assertion(
            "the guide points to the public package help".into(),
            help == ["zodchi", "flow", "code-package", "--help"],
        )?;
        let help_args: Vec<_> = help[1..].iter().map(String::as_str).collect();
        let help = invoke(w, exe, &cwd, &help_args, &[])?;
        w.assertion(
            "the CLI returns code-package help".into(),
            help.code == 0 && help.value["name"] == "code-package",
        )?;
        Ok(Self {
            help: help.value,
            rerun: serde_json::from_value(guide.value["recover"]["rerun"].clone())?,
        })
    }

    fn args(&self, w: &mut World, f: &FlowWorld, extra: &Value) -> io::Result<PathBuf> {
        let dir = f.repo.join(".agent-tmp/flow/two words");
        fs::create_dir_all(&dir)?;
        let brief = dir.join("clamp-brief.md");
        let template: Vec<String> = serde_json::from_value(self.help["briefTemplate"].clone())?;
        let title = template.first().map(String::as_str).unwrap_or_default();
        w.assertion(
            "the brief template starts with its title".into(),
            title == "# Brief: <package name>",
        )?;
        let names: Vec<_> = template
            .iter()
            .filter_map(|line| line.strip_prefix("## "))
            .collect();
        w.assertion(
            "the brief template has the sections the doc names, the review boundary last".into(),
            names
                == [
                    "Goal",
                    "Files",
                    "Done",
                    "Checks",
                    "Verify",
                    "Review boundary",
                ],
        )?;
        let words = [
            "Make clamp(x, lo, hi) keep x between lo and hi.",
            "- src/math.mjs",
            "node test/math.test.mjs passes.",
            "- node test/math.test.mjs: clamp stays in range",
            "- node smoke.mjs",
            "Important: a clamp that lets a value out of its range.\nOut of scope: a second run started at the same instant by the same person.",
        ];
        let sections: Vec<_> = names
            .into_iter()
            .zip(words)
            .map(|(name, content)| format!("## {name}\n{content}\n"))
            .collect();
        let title = title.replace("<package name>", "clamp");
        fs::write(&brief, format!("{title}\n\n{}", sections.join("\n")))?;
        let defaults = json!({ "label": "clamp", "brief": brief, "repo": f.repo,
            "files": [MATH], "checks": ["node test/math.test.mjs"], "verify": ["node smoke.mjs"] });
        let mut args = self.help["example"].clone();
        w.assertion(
            "the help example has the required package inputs".into(),
            ["label", "brief", "repo"]
                .into_iter()
                .all(|key| args[key].as_str().is_some_and(|value| !value.is_empty()))
                && args["files"].as_array().is_some_and(|files| {
                    !files.is_empty()
                        && files
                            .iter()
                            .all(|file| file.as_str().is_some_and(|path| !path.is_empty()))
                }),
        )?;
        extend_args(&mut args, &defaults)?;
        extend_args(&mut args, extra)?;
        let file = dir.join("clamp-args.json");
        fs::write(&file, serde_json::to_vec_pretty(&args)?)?;
        w.assertion(
            "the brief and the args are in the ignored .agent-tmp/: the work tree is clean".into(),
            git(&f.repo, &["status", "--porcelain"])?.is_empty(),
        )?;
        w.assertion(
            "the args file is at a path with a space in it".into(),
            file.to_string_lossy().contains(' '),
        )?;
        Ok(file)
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        file: &Path,
        overrides: &[(&str, &str)],
    ) -> io::Result<Invocation> {
        let start = required_str(&self.help["commands"]["start"], "package start command")?;
        let words: Vec<_> = start.split_whitespace().collect();
        w.assertion(
            "package help gives the start command with an args file".into(),
            words
                == [
                    "zodchi",
                    "flow",
                    "code-package",
                    "--args",
                    "<file.json>",
                    "--detach",
                ],
        )?;
        // Omit --detach so this invocation returns the engine's result and exit code.
        let path = file.to_string_lossy();
        let args = [words[1], words[2], words[3], path.as_ref()];
        let cwd = w.dir.clone();
        invoke(w, exe, &cwd, &args, overrides)
    }

    fn rerun(
        &self,
        w: &mut World,
        exe: &Path,
        run_id: &str,
        step: &str,
        overrides: &[(&str, &str)],
    ) -> io::Result<Invocation> {
        w.assertion(
            "the guide gives a rerun command for the same run and stopped step".into(),
            self.rerun
                == [
                    "zodchi",
                    "flow",
                    "<workflow>",
                    "--resume",
                    "<run-id>",
                    "--rerun",
                    "<step>",
                ],
        )?;
        let args: Vec<_> = self.rerun[1..]
            .iter()
            .map(|arg| match arg.as_str() {
                "<workflow>" => "code-package",
                "<run-id>" => run_id,
                "<step>" => step,
                arg => arg,
            })
            .collect();
        let cwd = w.dir.clone();
        invoke(w, exe, &cwd, &args, overrides)
    }
}

fn extend_args(args: &mut Value, extra: &Value) -> io::Result<()> {
    let args = args
        .as_object_mut()
        .ok_or_else(|| io::Error::other("package args must be an object"))?;
    let extra = extra
        .as_object()
        .ok_or_else(|| io::Error::other("args overrides must be an object"))?;
    args.extend(extra.clone());
    Ok(())
}

struct Invocation {
    code: i32,
    out: String,
    err: String,
    value: Value,
}

fn invoke(
    w: &mut World,
    exe: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> io::Result<Invocation> {
    let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let (code, out, err) = w.command_with_env(exe, &args, cwd, env)?;
    let value = serde_json::from_str(&out).unwrap_or(Value::Null);
    Ok(Invocation {
        code,
        out,
        err,
        value,
    })
}

fn flow_args(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    args: &Path,
    dry: bool,
    env: &[(&str, &str)],
) -> io::Result<Invocation> {
    let path = args.to_string_lossy();
    let mut argv = vec!["flow", "code-package", "--args", &path];
    if dry {
        argv.push("--dry-run");
    }
    invoke(w, exe, &f.repo, &argv, env)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn required_str<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing or empty {name}")))
}

fn clamp_patch(f: &FlowWorld) -> io::Result<Value> {
    Ok(FlowWorld::patch(
        vec![f.modify_from(MATH, STUB, FIXED)?],
        "clamp keeps x in range",
    ))
}

fn check_approved_result(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    res: &Invocation,
    observations: &mut Observations,
) -> io::Result<()> {
    let value = &res.value;
    w.assertion(
        "the run ends approved, exit 0".into(),
        res.code == 0 && value["verdict"] == "approved" && value["approved"] == true,
    )?;
    for key in [
        "verdict",
        "approved",
        "openFindings",
        "verifiedBy",
        "verification",
        "rounds",
        "models",
        "runId",
        "journal",
    ] {
        w.assertion(format!("the result has `{key}`"), value.get(key).is_some())?;
    }
    w.assertion(
        "the result is the engine's code-package result".into(),
        value["workflow"] == "code-package" && value["mode"] == "expert",
    )?;
    let journal = Path::new(required_str(&value["journal"], "journal")?);
    let saved = read_json(&journal.join("result.json"))?;
    observe(w, observations, "savedResultRunId", saved["runId"].clone());
    w.assertion(
        "result.json in the journal folder is this run's result".into(),
        saved["runId"] == value["runId"],
    )?;
    let mut commits = f.commits()?;
    let files = git(&f.repo, &["show", "--name-only", "--format=", "HEAD"])?;
    observe(w, observations, "approvedCommitFiles", json!(files));
    w.assertion(
        "one commit on top of the base, the claimed file only".into(),
        commits.len() == 1 && files == MATH,
    )?;
    let rounds = value["rounds"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing rounds"))?;
    let reported: Vec<_> = rounds
        .iter()
        .map(|r| r["commit"]["commit"].as_str())
        .collect();
    commits.reverse();
    observe(w, observations, "approvedCommits", json!(commits));
    w.assertion(
        "the commit ids of the result are the commits of this run, in order".into(),
        reported == commits.iter().map(|s| Some(s.as_str())).collect::<Vec<_>>(),
    )?;
    let commit = required_str(&rounds[0]["commit"]["commit"], "recorded commit")?;
    let run_id = required_str(&value["runId"], "runId")?;
    let handoff = invoke(
        w,
        exe,
        &f.repo,
        &["flow", "status", run_id, "--handoff", "--text"],
        &[],
    )?;
    w.assertion(
        "the public handoff reports the applied commit".into(),
        handoff.code == 0
            && handoff
                .out
                .lines()
                .any(|line| line.trim() == format!("applied commit: {commit}")),
    )?;
    let show = git(&f.repo, &["show", "--stat", "--format=%H", commit])?;
    w.assertion(
        "and `git -C <repo> show` of one of them names it".into(),
        show.lines().next() == Some(commit),
    )?;
    let base = git(&f.repo, &["rev-list", "-1", "--skip=1", "HEAD"])?;
    observe(w, observations, "approvedBase", json!(base));
    w.assertion(
        "the base in the result is the commit the run started from".into(),
        value["base"] == base,
    )?;
    observe_math(
        w,
        f,
        observations,
        "approvedMath",
        "the patch is in the work tree",
    )?;
    let claim = f.claim()?.unwrap_or(Value::Null);
    observe(
        w,
        observations,
        "approvedClaimStatus",
        claim["status"].clone(),
    );
    w.assertion(
        "the claim is closed as done".into(),
        claim["status"] == "done",
    )
}

fn observe_math(
    w: &mut World,
    f: &FlowWorld,
    observations: &mut Observations,
    name: &str,
    assertion: &str,
) -> io::Result<()> {
    let text = fs::read_to_string(f.repo.join(MATH))?;
    observe(w, observations, name, json!(text));
    w.assertion(assertion.into(), text == FIXED)
}

#[derive(PartialEq)]
enum Tree {
    File(Vec<u8>),
    Directory(BTreeMap<std::ffi::OsString, Tree>),
}

fn directory_snapshot(path: &Path) -> io::Result<Option<Tree>> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut snapshot = BTreeMap::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let node = if fs::metadata(&path)?.is_dir() {
            directory_snapshot(&path)?
                .ok_or_else(|| io::Error::other("snapshot directory disappeared"))?
        } else {
            Tree::File(fs::read(&path)?)
        };
        snapshot.insert(entry.file_name(), node);
    }
    Ok(Some(Tree::Directory(snapshot)))
}

#[derive(PartialEq)]
struct DryRunState {
    zhome: Option<Tree>,
    packages: Option<Tree>,
    repo: Option<Tree>,
    status: String,
    steps: Vec<String>,
}

impl DryRunState {
    fn read(w: &World, f: &FlowWorld) -> io::Result<Self> {
        Ok(Self {
            zhome: directory_snapshot(&w.zhome)?,
            packages: directory_snapshot(&w.home.join(".zodchi/packages"))?,
            repo: directory_snapshot(&f.repo)?,
            status: git(
                &f.repo,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "-uall",
                ],
            )?,
            steps: f.steps()?,
        })
    }

    // Compare the full byte snapshots locally. Keep path-dependent state and receipt bytes out of the record.
    fn compare(
        &self,
        before: &Self,
        w: &World,
        observations: &mut Observations,
        name: &str,
    ) -> bool {
        observe(
            w,
            observations,
            name,
            json!({
                "zodchiHomeUnchanged": self.zhome == before.zhome,
                "packagesUnchanged": self.packages == before.packages,
                "repoUnchanged": self.repo == before.repo,
                "statusBefore": before.status, "statusAfter": self.status,
                "turnsBefore": before.steps, "turnsAfter": self.steps,
            }),
        );
        self == before
    }
}

pub fn flow_entry_failing_verify(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    const ID: &str = "flow-entry-failing-verify";
    record_flow(bin, out, scratch, ID, ID, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let guide = PackageGuide::read(w, &f, exe)?;
        f.answer("write", &clamp_patch(&f)?)?;
        let file = guide.args(
            w,
            &f,
            &json!({"verify": [
            "node smoke.mjs --fail",
            "node -e 'console.log(JSON.stringify({ok:true,exitCode:0})); process.exit(4)'",
        ], "fixes": 0}),
        )?;
        let res = guide.start(w, exe, &file, &[])?;
        w.assertion(
            "the run waits at the failed verification".into(),
            res.code == 2
                && res.value["status"] == "waiting"
                && res.value["stoppedAt"] == "check fix limit at checks 1",
        )?;
        w.assertion(
            "the waiting result has no final verification stamp".into(),
            res.value.get("verification").is_none() && res.value["verifiedBy"] == "none",
        )?;
        let run_id = required_str(&res.value["runId"], "runId")?;
        let (code, status) = f.status(w, exe, run_id, &[])?;
        let status = status.unwrap_or(Value::Null);
        let form = status["answerForm"]["template"]
            .as_str()
            .unwrap_or_default();
        w.assertion(
            "the owner can grant fixes with optional direction or close the run".into(),
            code == 0
                && status["reason"] == "check fix limit"
                && status["question"].as_str().is_some_and(|question| {
                    question.contains("fix 1")
                        && question.contains("fix 3")
                        && question.contains("close")
                })
                && form.contains("fix <1..3>")
                && form.contains("direction: <one sentence>"),
        )?;
        let handoff = invoke(
            w,
            exe,
            &f.repo,
            &["flow", "status", run_id, "--handoff", "--text"],
            &[],
        )?;
        w.assertion(
            "the public handoff distinguishes failed verification from missing verification".into(),
            handoff.code == 0
                && handoff
                    .out
                    .lines()
                    .any(|line| line.trim() == "verification: failed"),
        )?;
        let events = FlowWorld::journal(&w.zhome.join("flows").join(run_id).join("events.jsonl"))?;
        let checks = events
            .iter()
            .find(|event| event["kind"] == "done" && event["step"] == "checks 1")
            .ok_or_else(|| io::Error::other("missing checks 1 journal record"))?;
        let evidence = checks["result"]["evidence"]
            .as_array()
            .ok_or_else(|| io::Error::other("missing verification evidence"))?;
        let exits: Vec<_> = evidence
            .iter()
            .map(|e| json!([e["source"], e["exitCode"]]))
            .collect();
        w.assertion(
            "checks run first, then both verifies record their real exit codes".into(),
            json!(exits) == json!([["checks", 0], ["args.verify", 1], ["args.verify", 4]]),
        )?;
        let smoke = fs::read_to_string(required_str(&evidence[1]["log"], "smoke log")?)?;
        observe(w, observations, "failedSmokeLog", json!(smoke));
        w.assertion(
            "the verify log holds the program's output".into(),
            smoke.contains("smoke 4"),
        )?;
        let misleading =
            fs::read_to_string(required_str(&evidence[2]["log"], "false success log")?)?;
        observe(w, observations, "misleadingVerifyLog", json!(misleading));
        w.assertion(
            "the misleading output remains available for diagnosis".into(),
            misleading.contains(r#"{"ok":true,"exitCode":0}"#),
        )?;
        let commits = f.commits()?;
        let steps = f.steps()?;
        observe(
            w,
            observations,
            "failedVerifyState",
            json!({"commits": commits, "steps": steps}),
        );
        w.assertion(
            "no commit, no review".into(),
            commits.is_empty() && steps == ["write"],
        )?;
        observe_math(
            w,
            &f,
            observations,
            "failedVerifyMath",
            "the work stays in the work tree",
        )
    })
}

// The server outlives individual CLI commands. Keep its lifecycle separate so
// the command vector follows the foreground invocations of the original case.
struct Server {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Server {
    fn spawn(
        w: &World,
        exe: &Path,
        cwd: &Path,
        data: &Path,
        observations: &mut Observations,
    ) -> io::Result<Self> {
        let stdout = w.dir.join("server.stdout");
        let stderr = w.dir.join("server.stderr");
        let checkout = w.checkout()?;
        let data = data.to_string_lossy();
        let args = ["serve", "--listen", "127.0.0.1:0", "--data", &data];
        observe(
            w,
            observations,
            "serverLaunch",
            json!({"program": exe, "argv": args, "cwd": cwd}),
        );
        let child = Command::new(exe)
            .args(args)
            .current_dir(cwd)
            .env("HOME", &w.home)
            .env("USERPROFILE", &w.home)
            .env("ZODCHI_HOME", &w.zhome)
            .env("CODEX_HOME", &w.codex)
            .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
            .env("ZODCHI_CODEX_BIN", selected_codex_fixture(true)?)
            .env("ZODCHI_ROLES", checkout.join("roles"))
            .env_remove("OPENAI_API_KEY")
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("ZODCHI_FLOW_CUT")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?)
            .spawn()?;
        Ok(Self {
            child,
            stdout,
            stderr,
        })
    }

    fn origin(&mut self) -> io::Result<String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let stdout = fs::read_to_string(&self.stdout)?;
            if let Some((_, line)) = stdout.split_once("http://") {
                if let Some(address) = line
                    .split_once(char::is_whitespace)
                    .map(|(address, _)| address)
                    .and_then(|addr| addr.parse::<SocketAddrV4>().ok())
                    .filter(|addr| addr.ip().is_loopback() && addr.port() != 0)
                {
                    return Ok(format!("http://{address}"));
                }
            }
            if let Some(status) = self.child.try_wait()? {
                let stderr = fs::read_to_string(&self.stderr)?;
                if status.code() == Some(-1073741502) {
                    return Err(io::Error::other(
                        "zodchi-server serve: STATUS_DLL_INIT_FAILED",
                    ));
                }
                return Err(io::Error::other(format!(
                    "the server exited with {status} before it listened: {stderr}"
                )));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "the server announced no address in 30 s",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.child.try_wait()? {
            return Ok(status);
        }
        if let Err(error) = self.child.kill() {
            return self.child.try_wait()?.ok_or(error);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "the server did not exit within 10 s of SIGKILL",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
    }
}

fn server_preview(
    w: &mut World,
    result: &Invocation,
    remote_codex: &Path,
    route: &str,
    observations: &mut Observations,
    checkpoint: &str,
    assertion: &str,
) -> io::Result<()> {
    let steps = steps_at(remote_codex)?;
    observe(w, observations, checkpoint, json!(steps));
    w.assertion(
        assertion.into(),
        result.code == 0
            && result.value["models"]["expertWriter"]["route"] == route
            && result.value["models"]["reviewer"]["route"] == route
            && steps.is_empty(),
    )
}

fn steps_at(codex: &Path) -> io::Result<Vec<Value>> {
    Ok(FlowWorld::journal(&codex.join("fake-turns.jsonl"))?
        .into_iter()
        .map(|row| row["step"].clone())
        .collect())
}

pub fn flow_entry_server(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    const ID: &str = "flow-entry-server";
    record_flow(bin, out, scratch, ID, ID, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let guide = PackageGuide::read(w, &f, exe)?;
        let server_exe = exe.with_file_name(if cfg!(windows) {
            "zodchi-server.exe"
        } else {
            "zodchi-server"
        });
        let cwd = real_path(&env::current_dir()?)?;
        let data = w.dir.join("server-data");
        let added = invoke(
            w,
            &server_exe,
            &cwd,
            &[
                "user",
                "add",
                "Flow user",
                "--data",
                &data.to_string_lossy(),
            ],
            &[],
        )?;
        w.assertion(
            "zodchi-server user add succeeds".into(),
            added.code == 0 && added.value.is_object(),
        )?;
        let user_id = required_str(&added.value["id"], "fixture user id")?;
        let token = required_str(&added.value["token"], "fixture user token")?;
        let remote_codex = data.join("users").join(user_id).join("codex-home");
        fs::write(remote_codex.join("fake-auth.json"), "{}")?;
        let mut server = Server::spawn(w, &server_exe, &cwd, &data, observations)?;
        let result = (|| -> io::Result<()> {
            let origin = server.origin()?;
            observe(w, observations, "serverOrigin", json!(origin));
            let token_file = w.dir.join("flow-token");
            fs::write(&token_file, format!("{token}\n"))?;
            let config = w.zhome.join("flow.json");
            fs::write(
                &config,
                serde_json::to_vec(&json!({"server": origin, "tokenFile": token_file}))?,
            )?;
            fs::remove_file(w.codex.join("fake-auth.json"))?;
            let answers = remote_codex.join("fake-flow");
            fs::create_dir_all(&answers)?;
            fs::write(
                answers.join("write.json"),
                serde_json::to_vec(&clamp_patch(&f)?)?,
            )?;
            fs::write(
                answers.join("review-1.json"),
                serde_json::to_vec(&FlowWorld::review("approved", vec![]))?,
            )?;

            let file = guide.args(w, &f, &json!({}))?;
            let before = DryRunState::read(w, &f)?;
            let dry = flow_args(w, &f, exe, &file, true, &[])?;
            let route = format!("company server {origin}");
            server_preview(
                w,
                &dry,
                &remote_codex,
                &route,
                observations,
                "serverPreviewSteps",
                "the dry run preflights the server route without asking a model",
            )?;
            let unchanged =
                DryRunState::read(w, &f)?.compare(&before, w, observations, "serverPreviewState");
            w.assertion(
                "server preflight leaves the local state unchanged".into(),
                unchanged,
            )?;
            w.assertion(
                "the preview prints the server origin without the token".into(),
                !dry.out.contains(token),
            )?;

            let settings = fs::read(&config)?;
            let mut with_url_parts: Value = serde_json::from_slice(&settings)?;
            let address = origin
                .strip_prefix("http://")
                .ok_or_else(|| io::Error::other("expected loopback HTTP origin"))?;
            let omitted = [
                "preview-user",
                "preview-password",
                "fixture-query",
                "fixture-fragment",
            ];
            let [user, password, query, fragment] = omitted;
            let userinfo = [user, password].join(":");
            let authority = [userinfo.as_str(), address].join("@");
            let fixture_url = format!("http://{authority}/?{query}#{fragment}");
            with_url_parts["server"] = json!(fixture_url);
            fs::write(&config, serde_json::to_vec(&with_url_parts)?)?;
            let preview = (|| -> io::Result<()> {
                let configured = DryRunState::read(w, &f)?;
                let sanitized = flow_args(w, &f, exe, &file, true, &[])?;
                server_preview(
                    w,
                    &sanitized,
                    &remote_codex,
                    &route,
                    observations,
                    "sanitizedPreviewSteps",
                    "the preview with user info, query and fragment shows only the server origin",
                )?;
                w.assertion(
                    "the omitted URL parts reach neither output stream".into(),
                    omitted
                        .into_iter()
                        .chain([token])
                        .all(|part| !sanitized.out.contains(part) && !sanitized.err.contains(part)),
                )?;
                let unchanged = DryRunState::read(w, &f)?.compare(
                    &configured,
                    w,
                    observations,
                    "sanitizedPreviewState",
                );
                w.assertion(
                    "sanitizing the preview leaves the configured server intact".into(),
                    unchanged,
                )
            })();
            let restored = fs::write(&config, settings);
            preview?;
            restored?;

            let res = guide.start(w, exe, &file, &[])?;
            check_approved_result(w, &f, exe, &res, observations)?;
            let remote_steps = steps_at(&remote_codex)?;
            observe(w, observations, "approvedServerSteps", json!(remote_steps));
            w.assertion(
                "the writer and the reviewer ran on the server".into(),
                json!(remote_steps) == json!(["write", "review 1"]),
            )?;
            let local_turns = FlowWorld::journal(&w.codex.join("fake-turns.jsonl"))?;
            observe(
                w,
                observations,
                "approvedLocalTurnCount",
                json!(local_turns.len()),
            );
            w.assertion(
                "no model turn ran on this machine".into(),
                local_turns.is_empty(),
            )?;
            let journal = Path::new(required_str(&res.value["journal"], "journal")?);
            let run = read_json(&journal.join("run.json"))?;
            observe(
                w,
                observations,
                "runExecutors",
                run["policy"]["executors"].clone(),
            );
            w.assertion(
                "the run records that its Codex steps went through the server".into(),
                run["policy"]["executors"] == "codex via server",
            )?;
            let history = git(&f.repo, &["log", "-p", "--all"])?;
            w.assertion(
                "the token is in no result and no commit".into(),
                !serde_json::to_string(&res.value)?.contains(token) && !history.contains(token),
            )
        })();
        let exit = server.stop();
        observe(
            w,
            observations,
            "serverExit",
            match &exit {
                Ok(status) => json!({"code": status.code()}),
                Err(error) => json!({"error": error.to_string()}),
            },
        );
        result?;
        exit.map(|_| ())
    })
}

fn claude_overrides(w: &World, home: &Path) -> io::Result<Vec<(&'static str, String)>> {
    const KEY: &str = "not-a-real-key-for-the-flow-entry-scenarios";
    let fake = w.checkout()?.join("scripts/e2e/fake-claude.mjs");
    let mut envs = vec![
        ("FAKE_CLAUDE_HOME", home.to_string_lossy().into_owned()),
        ("ANTHROPIC_API_KEY", KEY.into()),
    ];
    #[cfg(windows)]
    envs.push(("ZODCHI_CLAUDE_BIN", fake.to_string_lossy().into_owned()));
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = w.dir.join("bin");
        fs::create_dir_all(&bin)?;
        let script = bin.join("claude");
        let quoted = fake.to_string_lossy().replace('\'', "'\\''");
        fs::write(&script, format!("#!/bin/sh\nexec node '{quoted}' \"$@\"\n"))?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let path = env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(bin)
            .chain(env::split_paths(&path).filter(|p| !p.as_os_str().is_empty()));
        let path = env::join_paths(paths).map_err(io::Error::other)?;
        envs.push(("PATH", path.to_string_lossy().into_owned()));
        // The Claude gateway ignores an empty override and finds the fake on PATH.
        envs.push(("ZODCHI_CLAUDE_BIN", String::new()));
    }
    Ok(envs)
}

fn claude_calls(home: &Path) -> io::Result<Vec<Value>> {
    Ok(FlowWorld::journal(&home.join("calls.jsonl"))?
        .into_iter()
        .filter(|row| row["kind"] == "call")
        .collect())
}

fn observe_claude_calls(w: &World, observations: &mut Observations, name: &str, calls: &[Value]) {
    let entries: Vec<_> = calls.iter().map(|row| json!({
        "step": row["step"], "model": row["model"], "effort": row["effort"], "apiKey": row["apiKey"],
    })).collect();
    observe(w, observations, name, json!(entries));
}

fn expect_sign_in(w: &mut World, result: &Invocation) -> io::Result<()> {
    w.assertion(
        "the process returns the envelope's exit code".into(),
        result.code == 3,
    )?;
    let line = result
        .err
        .strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    w.assertion(
        "stderr contains exactly one envelope line".into(),
        line.is_some_and(|line| !line.is_empty() && !line.contains(['\r', '\n'])),
    )?;
    let envelope: Value = serde_json::from_str(&result.err)?;
    let error = &envelope["error"];
    w.assertion(
        "the error kind and exit code are machine-readable".into(),
        error["kind"] == "sign-in" && error["exitCode"] == 3,
    )?;
    w.assertion(
        "the envelope has a message and a hint".into(),
        ["message", "hint"]
            .into_iter()
            .all(|field| error[field].as_str().is_some_and(|s| !s.is_empty())),
    )
}

fn needs_receipt(result: &Invocation, effort: &str) -> bool {
    let prefix = format!("Claude preflight receipt for opus with effort {effort}");
    result.code == 1
        && result.value["refused"].as_str().is_some_and(|refused| {
            refused.lines().any(|line| {
                line.split_once(&prefix)
                    .is_some_and(|(_, rest)| rest.contains("new model call"))
            })
        })
}

pub fn flow_entry_claude(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    const ID: &str = "flow-entry-claude";
    record_flow(bin, out, scratch, ID, ID, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let guide = PackageGuide::read(w, &f, exe)?;
        let home = w.dir.join("claude-home");
        let answers = home.join("answers");
        fs::create_dir_all(&answers)?;
        let auth = home.join("fake-auth.json");
        fs::write(&auth, "{}")?;
        fs::write(w.zhome.join("flow.json"), r#"{"claude":true}"#)?;
        let overrides = claude_overrides(w, &home)?;
        let envs: Vec<_> = overrides
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect();
        let mut agent = envs.clone();
        agent.push(("ZODCHI_AGENT", "1"));
        fs::remove_file(&auth)?;
        let unsigned = (|| -> io::Result<()> {
            let unsigned = invoke(
                w,
                exe,
                &f.repo,
                &[
                    "run",
                    "--provider",
                    "claude",
                    "--model",
                    "opus",
                    "--role",
                    "text",
                    "--key",
                    "unsigned-claude",
                    "--prompt",
                    &f.brief.to_string_lossy(),
                    "--wait-sec",
                    "60",
                ],
                &agent,
            )?;
            expect_sign_in(w, &unsigned)?;
            w.assertion(
                "the unsigned Claude job's stdout is still the job record".into(),
                unsigned.value["job"]["status"] == "auth_required",
            )?;
            let args = w.dir.join("args-unsigned.json");
            f.args(
                &args,
                &json!({"models": {"expertWriter": {"candidates": [
                    {"provider": "claude", "model": "opus", "effort": "high"},
                ]}}}),
            )?;
            let refused = flow_args(w, &f, exe, &args, false, &agent)?;
            expect_sign_in(w, &refused)?;
            w.assertion(
                "the flow refusal still names its cause".into(),
                refused.value["refused"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("Claude Code is not signed in")),
            )?;
            let calls = claude_calls(&home)?;
            let claim = f.claim()?;
            observe_claude_calls(w, observations, "unsignedClaudeCalls", &calls);
            observe(w, observations, "unsignedClaim", json!(claim));
            w.assertion(
                "no model was asked and nothing was claimed without sign-in".into(),
                calls.is_empty() && claim.is_none(),
            )
        })();
        let restored = fs::write(&auth, "{}");
        unsigned?;
        restored?;

        fs::write(
            answers.join("write.json"),
            "Here is the patch: clamp now uses Math.min and Math.max.",
        )?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let file = guide.args(w, &f, &json!({}))?;
        let mut preview = read_json(&file)?;
        extend_args(
            &mut preview,
            &json!({"label": "clamp-preview", "files": ["src/other.mjs"]}),
        )?;
        let preview_args = w.dir.join("args-claude-preview.json");
        f.args(&preview_args, &preview)?;
        let before = DryRunState::read(w, &f)?;
        let dry = flow_args(w, &f, exe, &preview_args, true, &envs)?;
        w.assertion(
            "a missing receipt explains why the exact Claude candidate needs a model call".into(),
            needs_receipt(&dry, "high"),
        )?;
        let unchanged =
            DryRunState::read(w, &f)?.compare(&before, w, observations, "coldClaudePreviewState");
        let calls = claude_calls(&home)?;
        observe_claude_calls(w, observations, "coldClaudePreviewCalls", &calls);
        w.assertion(
            "a cold Claude preview uses no model and creates no local state".into(),
            unchanged && calls.is_empty(),
        )?;
        let codex_only = w.dir.join("args-codex-preview.json");
        f.args(
            &codex_only,
            &json!({"models": {"expertWriter": {"candidates": [
                {"provider": "codex", "model": "fake-writer", "effort": "medium"},
            ]}}}),
        )?;
        let codex_preview = flow_args(w, &f, exe, &codex_only, true, &envs)?;
        w.assertion(
            "enabling Claude leaves a Codex-only pair previewable without a Claude receipt".into(),
            codex_preview.code == 0
                && codex_preview.value["models"]["expertWriter"]["route"] == "local codex gateway",
        )?;
        let unchanged =
            DryRunState::read(w, &f)?.compare(&before, w, observations, "codexPreviewState");
        let calls = claude_calls(&home)?;
        observe_claude_calls(w, observations, "codexPreviewClaudeCalls", &calls);
        w.assertion(
            "previewing the Codex pair also leaves local state unchanged".into(),
            unchanged && calls.is_empty(),
        )?;

        let stop = guide.start(w, exe, &file, &envs)?;
        w.assertion(
            "an answer outside the schema stops the run at the write step: exit 2".into(),
            stop.code == 2 && stop.value["stoppedAt"] == "gateway failed at write",
        )?;
        w.assertion(
            "the stop result carries infra, next and the run id".into(),
            ["infra", "next", "runId"]
                .iter()
                .all(|key| match &stop.value[*key] {
                    Value::Null | Value::Bool(false) => false,
                    Value::String(s) => !s.is_empty(),
                    Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
                    _ => true,
                }),
        )?;
        let commits = f.commits()?;
        let claim = f.claim()?.unwrap_or(Value::Null);
        observe(
            w,
            observations,
            "claudeStoppedState",
            json!({"commits": commits, "claimStatus": claim["status"]}),
        );
        w.assertion(
            "nothing committed, the claim open (a plain resume would stop there again)".into(),
            commits.is_empty() && claim["status"] == "open",
        )?;
        let warm = DryRunState::read(w, &f)?;
        let calls = claude_calls(&home)?;
        observe_claude_calls(w, observations, "claudeCallsBeforeWarmPreview", &calls);
        let cached = flow_args(w, &f, exe, &preview_args, true, &envs)?;
        let models = &cached.value["models"];
        w.assertion("a fresh receipt resolves the Claude writer without exposing its account binding".into(),
            cached.code == 0
                && models["expertWriter"] == json!({"provider": "claude", "model": "opus", "effort": "high", "route": "claude cli"})
                && models["reviewer"] == json!({"provider": "codex", "model": "fake-writer", "effort": "medium", "route": "local codex gateway"}))?;
        let unchanged =
            DryRunState::read(w, &f)?.compare(&warm, w, observations, "warmClaudePreviewState");
        let after = claude_calls(&home)?;
        observe_claude_calls(w, observations, "warmClaudePreviewCalls", &after);
        w.assertion(
            "a warm preview leaves the journal, claim, receipt, checkout and model calls unchanged"
                .into(),
            unchanged && after == calls,
        )?;
        let other_effort = w.dir.join("args-claude-medium-preview.json");
        extend_args(
            &mut preview,
            &json!({"models": {"expertWriter": {"candidates": [
                {"provider": "claude", "model": "opus", "effort": "medium"}, {"provider": "codex", "model": "fake-writer"},
            ]}}}),
        )?;
        f.args(&other_effort, &preview)?;
        let missing = flow_args(w, &f, exe, &other_effort, true, &envs)?;
        w.assertion("the high-effort receipt leaves the medium-effort candidate unresolved even with a Codex fallback".into(),
            needs_receipt(&missing, "medium"))?;
        let unchanged =
            DryRunState::read(w, &f)?.compare(&warm, w, observations, "mediumClaudePreviewState");
        let after = claude_calls(&home)?;
        observe_claude_calls(w, observations, "mediumClaudePreviewCalls", &after);
        w.assertion(
            "the unresolved candidate leaves local state and model calls unchanged".into(),
            unchanged && after == calls,
        )?;

        let stopped_at = required_str(&stop.value["stoppedAt"], "stoppedAt")?;
        let step = stopped_at
            .split_once(" at ")
            .map(|(_, step)| step)
            .unwrap_or_default();
        w.assertion("the step is the one the stop names".into(), step == "write")?;
        let run_id = required_str(&stop.value["runId"], "runId")?;
        fs::write(
            answers.join("write.json"),
            serde_json::to_vec(&clamp_patch(&f)?)?,
        )?;
        let res = guide.rerun(w, exe, run_id, step, &envs)?;
        check_approved_result(w, &f, exe, &res, observations)?;
        w.assertion(
            "the result names Claude as writer and Codex as reviewer".into(),
            res.value["models"]["expertWriter"]["provider"] == "claude"
                && res.value["models"]["expertWriter"]["model"] == "opus"
                && res.value["models"]["reviewer"]["provider"] == "codex",
        )?;
        w.assertion(
            "the rerun is the same run".into(),
            res.value["runId"] == run_id,
        )?;
        let steps = f.steps()?;
        observe(w, observations, "approvedCodexSteps", json!(steps));
        w.assertion("Codex ran the review only".into(), steps == ["review 1"])?;
        let calls = claude_calls(&home)?;
        observe_claude_calls(w, observations, "approvedClaudeCalls", &calls);
        let steps: Vec<_> = calls.iter().map(|call| call["step"].as_str()).collect();
        w.assertion("Claude ran the preflight once and was asked the write step twice: the failed call and the rerun, under a new key".into(),
            steps == [Some("preflight"), Some("write"), Some("write")])?;
        w.assertion(
            "no API key of the caller reached Claude".into(),
            calls.iter().all(|call| call["apiKey"] == false),
        )
    })
}

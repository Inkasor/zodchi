use super::{observe, record_flow, Observations};
use crate::harness::World;
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub fn cli_expert(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "cli-expert",
        "cli-expert",
        |w, exe, observations| {
            w.out = w.root.join("outputs");
            fs::create_dir_all(&w.out)?;
            let repo = w.repo.clone();
            fs::create_dir_all(&repo)?;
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
            check(w, "git init repo", code == 0)?;
            fs::write(repo.join(".gitignore"), ".agent-tmp/\n")?;

            let mut cli = Cli::new(exe, bin)?;
            let question = w.prompt("expert.md", "Step: expert (fixture)\nGive an opinion.")?;
            single_and_pending(w, &cli, observations, &question)?;

            let claude_home = w.dir.join("claude-fixture");
            let answers = claude_home.join("answers");
            let auth = claude_home.join("fake-auth.json");
            let calls = claude_home.join("calls.jsonl");
            fs::create_dir_all(&answers)?;
            fs::write(&auth, "{}")?;
            fs::write(answers.join("expert.json"), "Claude opinion")?;
            cli.claude = Some((
                claude_home,
                w.checkout()?.join("scripts/e2e/fake-claude.mjs"),
            ));
            fs::write(
                w.zhome.join("flow.json"),
                r#"{"claude":true,"claudeExperts":true}"#,
            )?;

            parallel_experts(w, &cli, observations, &calls)?;
            delivery_errors(w, &cli, observations)?;
            agent_sign_in(w, &cli, observations, &auth)?;
            partial_submissions(w, &cli, observations)?;

            let schema = w.dir.join("schema.json");
            fs::write(
                &schema,
                r#"{"type":"object","properties":{"codexHome":{"type":"string"}},"required":["codexHome"]}"#,
            )?;
            fs::write(answers.join("expert.json"), r#"{"codexHome":"claude"}"#)?;
            let (code, stdout, _) = cli.run(
                w,
                &[
                    "expert",
                    "--model",
                    "astra",
                    "--model",
                    "fable",
                    "--key",
                    "expert-json",
                    "--prompt",
                    &question.to_string_lossy(),
                    "--schema",
                    &schema.to_string_lossy(),
                ],
            )?;
            check(w, "multiple structured experts succeed", code == 0)?;
            let structured: Value = serde_json::from_str(&stdout)?;
            check(
                w,
                "stdout is one object of model JSON values",
                structured["astra"]["codexHome"].is_string()
                    && structured["fable"]["codexHome"] == "claude",
            )?;

            fs::write(answers.join("expert.exit"), "1")?;
            let prompt = w.prompt("mixed.md", "Step: expert (fixture)\nHOLD:expert-mixed")?;
            with_release(w, "expert-mixed", |w| {
                let (code, _, stderr) = cli.run(
                    w,
                    &[
                        "expert",
                        "--model",
                        "astra",
                        "--model",
                        "fable",
                        "--key",
                        "expert-mixed",
                        "--prompt",
                        &prompt.to_string_lossy(),
                        "--wait-sec",
                        "5",
                    ],
                )?;
                check(
                    w,
                    "pending takes precedence over a later failed model",
                    code == 3,
                )?;
                check(
                    w,
                    "mixed outcome reports the pending key",
                    stderr.contains("expert-mixed-astra"),
                )?;
                let (_, stdout, _) = cli.run(w, &["job", "--key", "expert-mixed-fable"])?;
                let failed: Value = serde_json::from_str(&stdout)?;
                check(
                    w,
                    "the later model actually failed",
                    failed["job"]["status"] == "failed",
                )
            })
        },
    )
}

struct Cli<'a> {
    exe: &'a Path,
    native_codex: Option<PathBuf>,
    claude: Option<(PathBuf, PathBuf)>,
}

impl<'a> Cli<'a> {
    fn new(exe: &'a Path, bin: &Path) -> io::Result<Self> {
        let name = if cfg!(windows) {
            "zodchi-e2e-fake-codex.exe"
        } else {
            "zodchi-e2e-fake-codex"
        };
        // Some runners distribute only the harness and product executables.
        // In that layout World supplies its existing JSON-RPC fixture.
        let native_codex = [bin.join(name), env::current_exe()?.with_file_name(name)]
            .into_iter()
            .find(|path| path.is_file());
        Ok(Self {
            exe,
            native_codex,
            claude: None,
        })
    }

    fn run(&self, w: &mut World, args: &[&str]) -> io::Result<(i32, String, String)> {
        self.command(w, args, "")
    }

    fn agent(&self, w: &mut World, args: &[&str]) -> io::Result<(i32, String, String)> {
        self.command(w, args, "1")
    }

    fn command(
        &self,
        w: &mut World,
        args: &[&str],
        agent: &str,
    ) -> io::Result<(i32, String, String)> {
        let mut vars = vec![("ZODCHI_AGENT", agent.into())];
        if let Some(codex) = &self.native_codex {
            vars.push(("ZODCHI_CODEX_BIN", codex.to_string_lossy()));
        }
        if let Some((home, program)) = &self.claude {
            vars.push(("FAKE_CLAUDE_HOME", home.to_string_lossy()));
            vars.push(("ZODCHI_CLAUDE_BIN", program.to_string_lossy()));
        }
        let overrides: Vec<_> = vars
            .iter()
            .map(|(name, value)| (*name, value.as_ref()))
            .collect();
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let cwd = w.repo.clone();
        w.command_with_env(self.exe, &args, &cwd, &overrides)
    }

    fn wait(&self, w: &mut World, key: &str, out: Option<&Path>) -> io::Result<i32> {
        let mut args = vec!["wait", "--key", key];
        let output = out.map(Path::to_string_lossy);
        if let Some(output) = output.as_deref() {
            args.extend(["--out", output]);
        }
        args.extend(["--wait-sec", "60"]);
        Ok(self.run(w, &args)?.0)
    }
}

fn single_and_pending(
    w: &mut World,
    cli: &Cli<'_>,
    observations: &mut Observations,
    question: &Path,
) -> io::Result<()> {
    let question = question.to_string_lossy();
    let answer = w.dir.join("opinion.md");
    let output = answer.to_string_lossy();
    let single = [
        "expert",
        "--model",
        "astra",
        "--key",
        "expert-one",
        "--prompt",
        &question,
        "--out",
        &output,
    ];
    let code = cli.run(w, &single)?.0;
    check(w, "single expert succeeds", code == 0)?;
    delivered(
        w,
        observations,
        &answer,
        "singleAnswer",
        "single answer is delivered",
    )?;
    let code = cli.run(w, &single)?.0;
    check(w, "same key resumes the answer", code == 0)?;
    let turns = read_jsonl(&w.codex.join("fake-turns.jsonl"))?;
    observe(w, observations, "turnsAfterExpertResume", json!(turns));
    check(
        w,
        "reusing the key starts no second model turn",
        turns.len() == 1,
    )?;

    let (_, stdout, _) = cli.run(w, &["--usage"])?;
    let usage: Value = serde_json::from_str(&stdout)?;
    let flags = usage["commands"]
        .as_array()
        .and_then(|commands| commands.iter().find(|command| command["name"] == "expert"))
        .and_then(|expert| expert["flags"].as_array());
    check(
        w,
        "usage describes expert flags",
        flags.is_some_and(|flags| {
            flags
                .iter()
                .any(|flag| flag["name"] == "--model" && flag["repeatable"] == true)
                && flags.iter().any(|flag| flag["name"] == "--detach")
        }),
    )?;
    let (code, _, stderr) = cli.run(w, &["expert", "--model", "unknown", "--prompt", &question])?;
    check(w, "unknown model is refused", code == 1)?;
    check(
        w,
        "diagnostic lists allowed models",
        stderr.contains("astra"),
    )?;
    let (_, _, stderr) = cli.agent(
        w,
        &[
            "expert",
            "--model",
            "private-unknown",
            "--prompt",
            &question,
        ],
    )?;
    let envelope: Value = serde_json::from_str(&stderr)?;
    check(
        w,
        "agent unknown model is a wrong call",
        envelope["error"]["kind"] == "wrong-call",
    )?;
    check(
        w,
        "agent diagnostic lists choices without the rejected name",
        stderr.contains("astra") && !stderr.contains("private-unknown"),
    )?;

    let pending = w.prompt("pending.md", "HOLD:expert-pending")?;
    with_release(w, "expert-pending", |w| {
        let (code, _, stderr) = cli.run(
            w,
            &[
                "expert",
                "--model",
                "sol",
                "--prompt",
                &pending.to_string_lossy(),
                "--wait-sec",
                "0",
            ],
        )?;
        check(w, "unkeyed pending expert exits 3", code == 3)?;
        let key = diagnostic_key(
            w,
            observations,
            &stderr,
            "Pending job: ",
            "unkeyedPendingJob",
            "",
            "pending diagnostic supplies the generated key",
        )?;
        w.release("expert-pending")?;
        let code = cli.wait(w, key, None)?;
        check(w, "generated key collects the pending job", code == 0)
    })?;

    let (code, _, _) = cli.run(
        w,
        &[
            "expert",
            "--model",
            "sol",
            "--key",
            "expert-detached",
            "--prompt",
            &question,
            "--detach",
        ],
    )?;
    check(w, "detached expert is submitted", code == 0)?;
    let code = cli.wait(w, "expert-detached", None)?;
    check(w, "wait resumes the detached job", code == 0)
}

fn parallel_experts(
    w: &mut World,
    cli: &Cli<'_>,
    observations: &mut Observations,
    calls: &Path,
) -> io::Result<()> {
    let dir = w.dir.join("opinions");
    let prompt = w.prompt(
        "parallel.md",
        "Step: expert (fixture)\nHOLD:expert-parallel",
    )?;
    let tag = "expert-parallel";
    let entered = w.codex.join(format!("fake-entered-{tag}"));
    let release = w.codex.join(format!("fake-release-{tag}"));
    let fixture = w
        .dir
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned);
    let after_commands = w.commands.len();
    let code = thread::scope(|scope| {
        let pending = scope.spawn(|| {
            cli.run(
                w,
                &[
                    "expert",
                    "--model",
                    "astra",
                    "--model",
                    "fable",
                    "--key",
                    "experts",
                    "--prompt",
                    &prompt.to_string_lossy(),
                    "--out",
                    &dir.to_string_lossy(),
                ],
            )
        });
        let mut checkpoint = |name, value| {
            observations.push(json!({
                "fixture": fixture,
                "afterCommands": after_commands,
                "name": name,
                "value": value,
            }))
        };
        let observed = (|| {
            let ready = poll(|| entered.try_exists())?;
            checkpoint("codexEnteredParallelTurn", ready);
            if !ready {
                return Err(io::Error::other(
                    "timed out waiting for Codex entered the held expert turn",
                ));
            }
            let started = poll(|| {
                if !calls.try_exists()? {
                    return Ok(false);
                }
                Ok(fs::read_to_string(calls)?.contains(r#""kind":"call""#))
            })?;
            checkpoint("claudeStartedBeforeCodexRelease", started);
            if !started {
                return Err(io::Error::other(
                    "timed out waiting for Claude started before Codex completes",
                ));
            }
            Ok(())
        })();
        let released = fs::write(release, "");
        let (code, _, _) = pending
            .join()
            .map_err(|_| io::Error::other("expert command thread panicked"))??;
        observed?;
        released?;
        Ok::<_, io::Error>(code)
    })?;
    check(w, "both experts succeed", code == 0)?;
    let astra = dir.join("astra.md").try_exists()?;
    let fable = dir.join("fable.md").try_exists()?;
    observe(
        w,
        observations,
        "parallelAnswers",
        json!({"astra.md": astra, "fable.md": fable}),
    );
    check(w, "one answer per model", astra && fable)?;
    let calls = read_jsonl(calls)?;
    observe(w, observations, "parallelClaudeCalls", json!(calls));
    check(
        w,
        "Claude receives the selected model",
        calls
            .iter()
            .any(|call| call["kind"] == "call" && call["model"] == "fable"),
    )
}

fn delivery_errors(
    w: &mut World,
    cli: &Cli<'_>,
    observations: &mut Observations,
) -> io::Result<()> {
    let bad_out = w.dir.join("not-a-directory");
    fs::write(&bad_out, "file")?;
    let prompt = w.prompt(
        "delivery-pending.md",
        "Step: expert (fixture)\nHOLD:expert-delivery",
    )?;
    with_release(w, "expert-delivery", |w| {
        let (code, _, stderr) = cli.run(
            w,
            &[
                "expert",
                "--model",
                "fable",
                "--model",
                "astra",
                "--prompt",
                &prompt.to_string_lossy(),
                "--out",
                &bad_out.to_string_lossy(),
                "--wait-sec",
                "5",
            ],
        )?;
        check(
            w,
            "delivery error precedes the pending result",
            code != 0 && code != 3,
        )?;
        let pending = diagnostic_key(
            w,
            observations,
            &stderr,
            "Pending job: ",
            "deliveryPendingJob",
            "-astra",
            "delivery error still reports the generated pending key",
        )?;
        let completed = diagnostic_key(
            w,
            observations,
            &stderr,
            "Undelivered job: ",
            "deliveryUndeliveredJob",
            "-fable",
            "delivery error reports the completed key",
        )?;
        let recovered = w.dir.join("recovered-opinion.md");
        let code = cli.wait(w, completed, Some(&recovered))?;
        check(
            w,
            "wait delivers the completed answer after delivery error",
            code == 0,
        )?;
        delivered(
            w,
            observations,
            &recovered,
            "recoveredAnswer",
            "recovered answer is written",
        )?;
        w.release("expert-delivery")?;
        let code = cli.wait(w, pending, None)?;
        check(
            w,
            "wait recovers the pending job after delivery error",
            code == 0,
        )
    })?;

    let prompt = w.prompt(
        "agent-delivery.md",
        "Step: expert (fixture)\nHOLD:agent-delivery",
    )?;
    with_release(w, "agent-delivery", |w| {
        let (code, _, stderr) = cli.agent(
            w,
            &[
                "expert",
                "--model",
                "fable",
                "--model",
                "astra",
                "--prompt",
                &prompt.to_string_lossy(),
                "--out",
                &bad_out.to_string_lossy(),
                "--wait-sec",
                "5",
            ],
        )?;
        let envelope: Value = serde_json::from_str(&stderr)?;
        let error = &envelope["error"];
        check(
            w,
            "agent delivery error is one JSON envelope",
            code != 0 && error["kind"] == "infra",
        )?;
        let pending = agent_key(
            w,
            observations,
            &error["pendingJobs"],
            "agentDeliveryPendingJob",
            "-astra",
            "agent delivery error carries the pending key",
        )?;
        let completed = agent_key(
            w,
            observations,
            &error["undeliveredJobs"],
            "agentDeliveryUndeliveredJob",
            "-fable",
            "agent delivery error carries the completed key",
        )?;
        let recovered = w.dir.join("agent-recovered-opinion.md");
        let code = cli.wait(w, completed, Some(&recovered))?;
        check(w, "agent delivery key recovers the answer", code == 0)?;
        delivered(
            w,
            observations,
            &recovered,
            "agentRecoveredAnswer",
            "agent recovered answer is written",
        )?;
        w.release("agent-delivery")?;
        let code = cli.wait(w, pending, None)?;
        check(w, "agent pending key recovers the job", code == 0)
    })
}

fn agent_sign_in(
    w: &mut World,
    cli: &Cli<'_>,
    observations: &mut Observations,
    auth: &Path,
) -> io::Result<()> {
    let tag = "agent-sign-in";
    let prompt = w.prompt(
        "agent-sign-in.md",
        "Step: expert (fixture)\nHOLD:agent-sign-in",
    )?;
    with_release(w, tag, |w| {
        let result = (|| {
            fs::remove_file(auth)?;
            let (code, _, stderr) = cli.agent(
                w,
                &[
                    "expert",
                    "--model",
                    "fable",
                    "--model",
                    "astra",
                    "--prompt",
                    &prompt.to_string_lossy(),
                    "--wait-sec",
                    "5",
                ],
            )?;
            let envelope: Value = serde_json::from_str(&stderr)?;
            let error = &envelope["error"];
            check(
                w,
                "agent sign-in error is one JSON envelope with the existing exit code",
                code == 3 && error["kind"] == "sign-in" && error["exitCode"] == 3,
            )?;
            let key = agent_key(
                w,
                observations,
                &error["pendingJobs"],
                "agentSignInPendingJob",
                "-astra",
                "agent sign-in error carries the pending key",
            )?;
            w.release(tag)?;
            let code = cli.wait(w, key, None)?;
            check(w, "agent sign-in pending key recovers the job", code == 0)
        })();
        result.and(fs::write(auth, "{}"))
    })
}

fn partial_submissions(
    w: &mut World,
    cli: &Cli<'_>,
    observations: &mut Observations,
) -> io::Result<()> {
    for (tag, detach) in [("partial-attached", false), ("partial-detach", true)] {
        let prompt = w.prompt(&format!("{tag}.md"), &format!("HOLD:{tag}"))?;
        with_release(w, tag, |w| {
            let prompt = prompt.to_string_lossy();
            let mut args = vec![
                "expert", "--model", "astra", "--model", "fable", "--effort", "ultra", "--prompt",
                &prompt,
            ];
            if detach {
                args.push("--detach");
            }
            let (code, stdout, stderr) = cli.run(w, &args)?;
            check(
                w,
                &format!("{tag}: second submission is rejected"),
                code != 0,
            )?;
            check(
                w,
                &format!("{tag}: stdout contains no receipt or answer"),
                stdout.is_empty(),
            )?;
            let key = diagnostic_key(
                w,
                observations,
                &stderr,
                "Accepted job: ",
                &format!("{tag}-acceptedJob"),
                "-astra",
                &format!("{tag}: accepted generated key is reported"),
            )?;
            w.release(tag)?;
            let code = cli.wait(w, key, None)?;
            check(
                w,
                &format!("{tag}: wait recovers the accepted job"),
                code == 0,
            )
        })?;
    }

    let tag = "partial-agent";
    let prompt = w.prompt("partial-agent.md", "HOLD:partial-agent")?;
    with_release(w, tag, |w| {
        let (code, stdout, stderr) = cli.agent(
            w,
            &[
                "expert",
                "--model",
                "astra",
                "--model",
                "fable",
                "--effort",
                "ultra",
                "--prompt",
                &prompt.to_string_lossy(),
            ],
        )?;
        let envelope: Value = serde_json::from_str(&stderr)?;
        let error = &envelope["error"];
        check(
            w,
            "agent partial submission is one JSON error",
            code != 0 && error["kind"] == "wrong-call",
        )?;
        check(
            w,
            "agent partial submission has no stdout receipt",
            stdout.is_empty(),
        )?;
        let key = agent_key(
            w,
            observations,
            &error["acceptedJobs"],
            "agentPartialAcceptedJob",
            "-astra",
            "agent error carries the accepted key",
        )?;
        w.release(tag)?;
        let code = cli.wait(w, key, None)?;
        check(w, "agent accepted key recovers the job", code == 0)
    })
}

fn diagnostic_key<'a>(
    w: &mut World,
    observations: &mut Observations,
    stderr: &'a str,
    prefix: &str,
    observation: &str,
    suffix: &str,
    assertion: &str,
) -> io::Result<&'a str> {
    let key = stderr.match_indices(prefix).find_map(|(offset, marker)| {
        let rest = &stderr[offset + marker.len()..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        (end != 0).then(|| &rest[..end])
    });
    observe(w, observations, observation, json!(key));
    check(w, assertion, key.is_some_and(|key| key.ends_with(suffix)))?;
    key.ok_or_else(|| io::Error::other(assertion))
}

fn agent_key<'a>(
    w: &mut World,
    observations: &mut Observations,
    jobs: &'a Value,
    observation: &str,
    suffix: &str,
    assertion: &str,
) -> io::Result<&'a str> {
    let key = jobs.as_array().and_then(|jobs| match jobs.as_slice() {
        [job] => job.as_str(),
        _ => None,
    });
    observe(w, observations, observation, json!(jobs));
    check(w, assertion, key.is_some_and(|key| key.ends_with(suffix)))?;
    key.ok_or_else(|| io::Error::other(assertion))
}

fn delivered(
    w: &mut World,
    observations: &mut Observations,
    path: &Path,
    observation: &str,
    assertion: &str,
) -> io::Result<()> {
    let bytes = fs::read(path)?;
    observe(w, observations, observation, json!(bytes));
    check(w, assertion, !bytes.is_empty())
}

fn read_jsonl(path: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(path)?
        .trim()
        .lines()
        .map(|line| serde_json::from_str(line).map_err(io::Error::from))
        .collect()
}

fn poll(mut probe: impl FnMut() -> io::Result<bool>) -> io::Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if probe()? {
            return Ok(true);
        }
        if Instant::now() > deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn with_release(
    w: &mut World,
    tag: &str,
    run: impl FnOnce(&mut World) -> io::Result<()>,
) -> io::Result<()> {
    let result = run(w);
    result.and(w.release(tag))
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    let result = w.assertion(name.to_owned(), passed);
    // The oracle records the case tag alone for "tag: assertion" messages.
    if let Some((tag, _)) = name.split_once(": ") {
        if let Some(assertion) = w.assertions.last_mut() {
            assertion["name"] = json!(tag);
        }
    }
    result
}

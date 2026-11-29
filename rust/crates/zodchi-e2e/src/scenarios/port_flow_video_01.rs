use super::{observe, record_flow, Observations};
use crate::{
    flow_world::FlowWorld,
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

const MP4: &str = "fixture MP4";
const FRAME: &[u8] = b"\x89PNG\r\n\x1a\n\
    \x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\
    \x00\x00\x00\x0dIDAT\x78\x9c\x63\xe8\xa9\x08\xf8\x0f\x00\x05\x3c\x02\x54\x5f\x6c\x61\xf2\
    \x00\x00\x00\x00IEND\xae\x42\x60\x82";

struct Video<'a> {
    world: &'a mut World,
    exe: &'a Path,
    observations: &'a mut Observations,
    dir: PathBuf,
    source: PathBuf,
    frame: PathBuf,
    trace: PathBuf,
    tool: PathBuf,
    claude: Option<(PathBuf, PathBuf)>,
}

impl<'a> Video<'a> {
    fn create(
        world: &'a mut World,
        exe: &'a Path,
        observations: &'a mut Observations,
    ) -> io::Result<Self> {
        let dir = world.dir.join("Video with spaces");
        fs::create_dir(&dir)?;
        let tool = world
            .root
            .join(format!("video-fixture{}", env::consts::EXE_SUFFIX));
        let tool_source = world.checkout()?.join("scripts/e2e/fixtures/video-tool.rs");
        // Resolve rustup's compiler before the scenario replaces HOME with its fixture.
        let sysroot = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--print", "sysroot"])
            .output()?;
        if !sysroot.status.success() {
            return Err(io::Error::other(format!(
                "resolve fixture compiler: {}",
                String::from_utf8_lossy(&sysroot.stderr).trim()
            )));
        }
        let sysroot = std::str::from_utf8(&sysroot.stdout).map_err(io::Error::other)?;
        let compiler = Path::new(sysroot.trim_end())
            .join("bin")
            .join(format!("rustc{}", env::consts::EXE_SUFFIX));
        let (code, _, stderr) = world.command(
            &compiler,
            &[
                "--edition=2021".into(),
                path_arg(&tool_source)?.into(),
                "-o".into(),
                path_arg(&tool)?.into(),
            ],
            &env::current_dir()?,
        )?;
        world.assertion(
            "build the media fixture".into(),
            code == 0 && stderr.is_empty(),
        )?;

        let frame = dir.join("frame.png");
        fs::write(&frame, FRAME)?;
        let source = dir.join("source.mp4");
        fs::write(&source, MP4)?;
        for file in ["brief.md", "scenario.md"] {
            fs::write(dir.join(file), "Show how the field is filled.")?;
        }
        let trace = world.dir.join("video.log");
        Ok(Self {
            world,
            exe,
            observations,
            dir,
            source,
            frame,
            trace,
            tool,
            claude: None,
        })
    }

    fn edit(&self) -> Value {
        json!({
            "proposed": {"title": "An opening", "description": "", "prompt": "Make a short.", "voiceText": ""},
            "sources": [{"id": "screen", "kind": "screen", "path": self.source, "sha256": null, "note": ""}],
            "segments": [{"id": "take", "source": "screen", "in": 0, "out": 1, "speed": 1, "speedMarked": false,
                "reason": "Show the result.", "evidence": "A saved receipt.", "model": "", "effort": ""}],
            "audio": [], "costs": [], "claims": [],
        })
    }

    fn adopt(&self) -> Value {
        json!({"file": self.source, "edit": self.edit()})
    }

    fn args(&self, extra: Value) -> io::Result<PathBuf> {
        let mut args = json!({
            "dir": self.dir, "id": "short", "format": "short", "title": "An opening",
            "ffmpeg": self.tool, "ffprobe": self.tool,
        });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        write_json(self.world.dir.join("args.json"), &args)
    }

    fn owner_file(&self, payload: &Value) -> io::Result<PathBuf> {
        write_json(self.world.dir.join("owner.json"), payload)
    }

    fn record(&mut self, name: &str, value: Value) {
        observe(self.world, self.observations, name, value);
    }

    fn check(&mut self, message: &str, passed: bool) -> io::Result<()> {
        self.world.assertion(message.into(), passed)
    }

    fn invoke(&mut self, args: Vec<String>, extra: &[(&str, &str)]) -> io::Result<(i32, Value)> {
        let mut overrides = vec![
            ("ZODCHI_FIXTURE_VIDEO_TRACE", path_arg(&self.trace)?),
            ("ZODCHI_FIXTURE_VIDEO_FRAME", path_arg(&self.frame)?),
        ];
        if let Some((home, program)) = &self.claude {
            overrides.extend([
                ("FAKE_CLAUDE_HOME", path_arg(home)?),
                ("ZODCHI_CLAUDE_BIN", path_arg(program)?),
                ("ANTHROPIC_API_KEY", "fixture-only"),
            ]);
        }
        overrides.extend_from_slice(extra);
        let cwd = self.world.home.clone();
        let (code, stdout, _) = self
            .world
            .command_with_env(self.exe, &args, &cwd, &overrides)?;
        Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
    }

    fn flow(&mut self, args: &[&str]) -> io::Result<(i32, Value)> {
        self.flow_with_env(args, &[])
    }

    fn flow_with_env(&mut self, args: &[&str], extra: &[(&str, &str)]) -> io::Result<(i32, Value)> {
        self.invoke(
            std::iter::once("flow")
                .chain(args.iter().copied())
                .map(str::to_owned)
                .collect(),
            extra,
        )
    }

    fn file_command(&mut self, args: &[&str], flag: &str, file: &Path) -> io::Result<(i32, Value)> {
        let input = read_json(file)?;
        self.record("flowInput", json!({"path": file, "value": input}));
        let mut argv = args.to_vec();
        argv.extend([flag, path_arg(file)?]);
        self.flow(&argv)
    }

    fn start(&mut self, extra: Value) -> io::Result<(i32, Value)> {
        let file = self.args(extra)?;
        self.file_command(&["video"], "--args", &file)
    }

    fn reply(&mut self, id: &str, payload: &Value) -> io::Result<i32> {
        let file = self.owner_file(payload)?;
        Ok(self.file_command(&["reply", id], "--file", &file)?.0)
    }

    fn restart(&mut self, id: &str) -> io::Result<(i32, Value)> {
        self.flow(&["video", "--resume", id])
    }

    fn video_file(&mut self, command: &str, id: &str, payload: &Value) -> io::Result<(i32, Value)> {
        let file = self.owner_file(payload)?;
        self.file_command(&["video", command, id], "--file", &file)
    }

    fn media_calls(&mut self, checkpoint: &str) -> io::Result<Vec<String>> {
        let calls = match fs::read_to_string(&self.trace) {
            Ok(text) => text.trim().lines().map(str::to_owned).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        self.record(checkpoint, json!(calls));
        Ok(calls)
    }

    fn claude_calls(&mut self, file: &Path, checkpoint: &str) -> io::Result<Vec<Value>> {
        let calls: Vec<_> = FlowWorld::journal(file)?
            .into_iter()
            .filter(|row| row["kind"] == "call")
            .collect();
        // The fake log supplies the ordered calls. Omit process IDs and timestamps.
        let receipts: Vec<_> = calls
            .iter()
            .map(|row| {
                json!({
                    "model": row["model"], "effort": row["effort"], "step": row["step"],
                    "apiKey": row["apiKey"], "cwd": row["cwd"], "images": row["images"],
                    "ephemeral": has_arg(row, "--no-session-persistence"),
                })
            })
            .collect();
        self.record(checkpoint, json!(receipts));
        Ok(calls)
    }

    fn gateway(&mut self, args: &[&str]) -> io::Result<(i32, Value)> {
        let mut argv: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        argv.extend(["--context".into(), path_arg(&self.dir)?.into()]);
        self.invoke(argv, &[])
    }

    fn output_file(&self, field: &Value) -> io::Result<PathBuf> {
        let path = real_path(Path::new(required_str(field, "output file")?))?;
        if !path.starts_with(&self.world.dir) {
            return Err(io::Error::other(format!(
                "output outside fixture: {}",
                path.display()
            )));
        }
        Ok(path)
    }
}

fn write_json(path: PathBuf, value: &Value) -> io::Result<PathBuf> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    fs::write(&path, bytes)?;
    Ok(path)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn path_arg(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other(format!("non-UTF-8 path: {}", path.display())))
}

fn required_str<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing {name}")))
}

fn decide(result: &Value) -> &Value {
    &result["video"]["decision"]
}

fn accept(artifact: &Value, owner_words: &str) -> Value {
    json!({"decision": "accept", "render": artifact["render"], "sha256": artifact["sha256"], "ownerWords": owner_words})
}

fn has_arg(call: &Value, flag: &str) -> bool {
    call["args"]
        .as_array()
        .is_some_and(|args| args.iter().any(|arg| arg == flag))
}

fn render_count(calls: &[String]) -> usize {
    calls.iter().filter(|call| *call == "render").count()
}

pub fn flow_video_resume(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-video-resume";
    record_flow(bin, out, scratch, id, id, |world, exe, observations| {
        let mut v = Video::create(world, exe, observations)?;
        let (_, listed) = v.flow(&["list"])?;
        v.check(
            "catalog discovers the native workflow",
            listed["workflows"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["name"] == "video" && row["version"] == "1")
            }),
        )?;

        let render = json!({"program": v.tool, "args": ["render", "{out}"]});
        let (code, started) = v.start(json!({"brief": "brief.md", "variants": [{
            "id": "one", "scenario": "scenario.md", "edit": v.edit(), "probe": render, "final": render,
        }]}))?;
        v.check(
            "wait for the scenario",
            code == 2 && started["status"] == "waiting" && decide(&started)["stage"] == "script",
        )?;
        let id = required_str(&started["runId"], "video runId")?;
        let (_, status) = v.flow(&["status", id])?;
        v.check(
            "a new CLI sees the scenario",
            decide(&status)["variants"][0]["id"] == "one",
        )?;

        let code = v.reply(
            id,
            &json!({"decision": "choose", "variant": "missing", "ownerWords": "Use that one."}),
        )?;
        v.check("refuse unknown variant", code == 1)?;
        let code = v.reply(
            id,
            &json!({"decision": "choose", "variant": "one", "ownerWords": "Use the first."}),
        )?;
        v.check("record scenario", code == 0)?;
        let (code, _) = v.flow_with_env(
            &["video", "--resume", id],
            &[("ZODCHI_FLOW_CUT", "video probe exited")],
        )?;
        v.check("interrupt after a durable renderer exit", code == 75)?;
        v.media_calls("mediaCallsAfterProbeCut")?;

        let (code, probed) = v.restart(id)?;
        let probe = &decide(&probed)["artifact"];
        let calls = v.media_calls("mediaCallsAfterProbeResume")?;
        v.check(
            "reuse the exact probe",
            code == 2
                && probe["render"] == "r1"
                && probe["decodeExit"] == 0
                && render_count(&calls) == 1,
        )?;
        let mut wrong_probe = accept(probe, "Use it.");
        wrong_probe["sha256"] = json!("wrong");
        let code = v.reply(id, &wrong_probe)?;
        v.check("refuse a different probe digest", code == 1)?;
        let code = v.reply(id, &accept(probe, "The probe works."))?;
        v.check("accept exact probe", code == 0)?;

        let (code, done) = v.restart(id)?;
        let artifact = &decide(&done)["artifact"];
        let calls = v.media_calls("mediaCallsAfterFinal")?;
        v.check(
            "render and verify one final",
            code == 2
                && artifact["render"] == "r2"
                && artifact["ffprobeExit"] == 0
                && render_count(&calls) == 2,
        )?;
        let (_, same) = v.restart(id)?;
        v.check(
            "resume identifies the same artifact",
            &decide(&same)["artifact"] == artifact,
        )?;
        let resumed_calls = v.media_calls("mediaCallsAfterFinalResume")?;
        v.check(
            "completed tool steps were not repeated",
            resumed_calls.len() == calls.len(),
        )?;

        let publication = json!({"render": artifact["render"], "sha256": artifact["sha256"], "publicationId": "clip-one",
            "publishedAt": "2026-02-01T00:00:00Z", "ownerWords": "I published this export."});
        let (code, _) = v.video_file("publish", id, &publication)?;
        v.check("publication requires the final decision", code == 1)?;
        let final_path = v.output_file(&artifact["path"])?;
        fs::OpenOptions::new()
            .append(true)
            .open(&final_path)?
            .write_all(b"tampered")?;
        v.record("tamperedFinalBytes", json!(fs::read(&final_path)?));
        let code = v.reply(id, &accept(artifact, "The final is ready."))?;
        v.check("an altered MP4 cannot be accepted", code == 1)?;
        fs::write(&final_path, MP4)?;
        v.record("restoredFinalBytes", json!(fs::read(&final_path)?));
        let code = v.reply(id, &accept(artifact, "The final is ready."))?;
        v.check("record exact final approval", code == 0)?;
        let (_, approved) = v.restart(id)?;
        v.check(
            "finish after the decision",
            approved["verdict"] == "approved",
        )?;
        let (_, published) = v.video_file("publish", id, &publication)?;
        v.check(
            "record a separate publication receipt",
            published["publication"]["id"] == "clip-one",
        )?;

        let snapshot = json!({"publicationId": "clip-one", "capturedAt": "2026-02-02T00:00:00Z",
            "views": 10000, "stayedToWatchPercent": 67, "retention": [{"second": 0, "percent": 115}, {"second": 0.5, "percent": 81}]});
        let (_, stats) = v.video_file("stats", id, &snapshot)?;
        v.check(
            "record actual age and target",
            stats["sample"]["elapsedSeconds"] == 86400 && stats["sample"]["targetReached"] == true,
        )?;
        let (_, status) = v.flow(&["status", id])?;
        v.check(
            "another chat sees the last snapshot",
            status["video"]["latestStats"]["views"] == 10000,
        )?;

        let legacy = v
            .world
            .checkout()?
            .join("scripts/e2e/fixtures/video-manifest-v1.mjs");
        let (code, stdout, _) = v.world.command(
            Path::new("node"),
            &[
                path_arg(&legacy)?.into(),
                "video-check".into(),
                serde_json::to_string(&json!({"api": 1, "dir": v.dir, "verifyFiles": true}))?,
            ],
            &env::current_dir()?,
        )?;
        let old: Value = serde_json::from_str(&stdout)?;
        v.check(
            "the manifest remains readable by the version-one helper",
            code == 0
                && old["status"] == "published"
                && old["chosen"] == "r2"
                && old["errors"] == json!([]),
        )?;

        let second = v.world.dir.join("Second video");
        fs::create_dir(&second)?;
        let (_, second_start) =
            v.start(json!({"dir": second, "id": "second", "priorRuns": [id], "adopt": v.adopt()}))?;
        let second_id = required_str(&second_start["runId"], "adopted runId")?;
        let copied = &decide(&second_start)["artifact"];
        v.check(
            "adopt the existing file's bytes",
            artifact["sha256"].is_string() && copied["sha256"] == artifact["sha256"],
        )?;
        v.reply(second_id, &accept(copied, "Use this cut."))?;
        let (_, second_result) = v.restart(second_id)?;
        let prior = read_json(&v.output_file(&second_result["priorStats"])?)?;
        let prior_views = prior[0]["samples"][0]["views"].clone();
        v.record("adoptedPriorStats", prior);
        v.check(
            "freeze earlier evidence for the next brief",
            prior_views == 10000,
        )?;
        let mut second_publication = publication;
        second_publication["render"] = copied["render"].clone();
        second_publication["publicationId"] = json!("clip-two");
        v.video_file("publish", second_id, &second_publication)?;
        let mut second_snapshot = snapshot;
        second_snapshot["views"] = json!(4000);
        second_snapshot["publicationId"] = json!("clip-two");
        let (_, second_stats) = v.video_file("stats", second_id, &second_snapshot)?;
        v.check(
            "compare with the earlier video at the same elapsed age",
            second_stats["comparisons"][0]["sample"]["views"] == 10000,
        )?;
        let calls = v.media_calls("mediaCallsAfterAdoption")?;
        v.check("adoption performs no render", render_count(&calls) == 2)
    })
}

pub fn flow_youtube_publish_entry(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-youtube-publish-entry";
    record_flow(bin, out, scratch, id, id, |world, exe, observations| {
        let mut v = Video::create(world, exe, observations)?;
        let (_, entries) = v.flow(&["list"])?;
        v.check(
            "the CLI exposes the publication workflow",
            entries["workflows"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["name"] == "youtube-publish" && row["domain"] == "video")
            }),
        )?;

        let (_, video) = v.start(json!({"adopt": v.adopt()}))?;
        let video_id = required_str(&video["runId"], "video runId")?;
        let artifact = &decide(&video)["artifact"];
        let params = json!({"videoRun": video_id, "profile": "personal", "channelId": "UC0000000000000000000000",
            "title": "Private fixture", "description": "A short description.", "categoryId": "22", "selfDeclaredMadeForKids": false});
        let start = |v: &mut Video<'_>, params: &Value| {
            let file = v.owner_file(params)?;
            v.file_command(&["youtube-publish"], "--args", &file)
        };
        let (code, _) = start(&mut v, &params)?;
        v.check(
            "a video awaiting owner acceptance cannot enter publication",
            code == 2,
        )?;
        let code = v.reply(
            video_id,
            &accept(artifact, "Accept the MP4 for the fixture."),
        )?;
        v.check("accept the exact source", code == 0)?;
        let (_, approved) = v.restart(video_id)?;
        v.check(
            "use the accepted video result",
            approved["verdict"] == "approved",
        )?;

        let mut public = params.clone();
        public["privacyStatus"] = json!("public");
        let (code, _) = start(&mut v, &public)?;
        v.check("reject a public visibility argument", code == 2)?;
        let (code, pending) = start(&mut v, &params)?;
        let id = required_str(&pending["runId"], "youtube-publish runId")?;
        let shown = &pending["youtube"];
        v.check(
            "pin the accepted bytes and show private visibility before connecting",
            code == 2
                && pending["status"] == "waiting"
                && artifact["sha256"].is_string()
                && shown["plan"]["artifact"]["sha256"] == artifact["sha256"]
                && shown["plan"]["metadata"]["status"]["privacyStatus"] == "private",
        )?;
        let digest = required_str(&shown["planSha256"], "publication plan digest")?;
        let (_, handoff) = v.flow(&["status", id, "--handoff"])?;
        v.check(
            "another chat receives the same plan",
            handoff["youtube"]["planSha256"] == digest,
        )?;
        let answer =
            json!({"decision": "reject", "planSha256": digest, "ownerWords": "Skip this fixture."});
        let mut wrong_answer = answer.clone();
        wrong_answer["planSha256"] = json!("wrong");
        let code = v.reply(id, &wrong_answer)?;
        v.check("refuse a reply for a different plan", code == 1)?;
        let code = v.reply(id, &answer)?;
        v.check("record the decision in the shared journal", code == 0)?;
        let (code, finished) = v.flow(&["youtube-publish", "--resume", id])?;
        v.check(
            "resume the same run without contacting YouTube",
            code == 2 && finished["runId"] == id && finished["verdict"] == "cancelled",
        )
    })
}

pub fn flow_video_fable(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-video-fable";
    record_flow(bin, out, scratch, id, id, |world, exe, observations| {
        let mut v = Video::create(world, exe, observations)?;
        let fake = v.world.dir.join("claude-fixture");
        let log = fake.join("calls.jsonl");
        fs::create_dir_all(fake.join("answers"))?;
        fs::write(fake.join("fake-auth.json"), "{}")?;
        fs::write(fake.join("answers/look.json"), "Shown in the frame.")?;
        let program = v.world.checkout()?.join("scripts/e2e/fake-claude.mjs");
        v.claude = Some((fake, program));
        let prompt = v.dir.join("look.md");
        fs::write(&prompt, "Step: look (video)\nDescribe the frame.")?;

        let (_, unavailable) = v.start(json!({"adopt": v.adopt(), "experts": [{
            "stage": "final", "role": "ask", "provider": "claude", "model": "claude-fable-5-2",
            "effort": "high", "prompt": "look.md", "frames": [0.25],
        }]}))?;
        let id = required_str(&unavailable["runId"], "video runId")?;
        let decision = decide(&unavailable);
        v.check(
            "wait on disabled provider",
            decision["stage"] == "expert" && decision["model"] == "claude-fable-5-2",
        )?;
        let exists = log.try_exists()?;
        v.record("claudeLogWhileDisabled", json!(exists));
        v.check("disabled Claude sends no request", !exists)?;
        fs::write(v.world.zhome.join("flow.json"), r#"{"claudeExperts":true}"#)?;
        v.reply(
            id,
            &json!({"decision": "replace", "provider": "claude", "model": "claude-fable-5-2",
            "effort": "high", "ownerWords": "Retry Fable."}),
        )?;
        let (_, staged) = v.restart(id)?;
        let detail = decide(&staged);
        let expert = &detail["experts"][0];
        let answer = read_json(&v.output_file(&expert["answer"])?)?;
        let answer_text = answer["text"].clone();
        v.record("fableAnswer", answer);
        v.check(
            "journal records the model and its answer",
            detail["stage"] == "final"
                && expert["actualModels"] == json!(["claude-fable-5-2"])
                && answer_text == "Shown in the frame.",
        )?;

        let calls = v.claude_calls(&log, "claudeCallsAfterFable")?;
        v.check(
            "one subscription call receives the actual frame",
            calls.len() == 1
                && calls[0]["apiKey"] == false
                && calls[0]["images"][0][0] == "image/png",
        )?;
        v.check(
            "Claude invocation is ephemeral",
            has_arg(&calls[0], "--no-session-persistence"),
        )?;
        let (_, same) = v.restart(id)?;
        v.check(
            "reattach while the final decision is pending",
            detail["artifact"].is_object() && decide(&same)["artifact"] == detail["artifact"],
        )?;
        let calls = v.claude_calls(&log, "claudeCallsAfterVideoResume")?;
        v.check("resume spent no second model call", calls.len() == 1)?;

        let frame = v.frame.clone();
        let submit = [
            "submit",
            "--provider",
            "claude",
            "--model",
            "haiku",
            "--role",
            "ask",
            "--prompt",
            path_arg(&prompt)?,
            "--image",
            path_arg(&frame)?,
            "--key",
            "oneoff-haiku",
        ];
        let (code, _) = v.gateway(&submit)?;
        v.check("plain submit works outside Git", code == 0)?;
        let (_, waited) = v.gateway(&["wait", "--key", "oneoff-haiku", "--wait-sec", "30"])?;
        let job = &waited["job"];
        v.check(
            "ordinary wait holds an ephemeral Claude receipt",
            job["status"] == "succeeded"
                && job["provider"] == "claude"
                && job["keepThread"] == false
                && job.get("threadId") == Some(&Value::Null),
        )?;
        let (_, again) = v.gateway(&submit)?;
        v.check("same key reattaches", again["created"] == false)?;
        let calls = v.claude_calls(&log, "claudeCallsAfterHaiku")?;
        v.check(
            "two distinct expert jobs called the model once each",
            calls.len() == 2,
        )?;
        let haiku = &calls[1];
        v.check(
            "the direct job uses its requested model",
            haiku["model"] == "haiku",
        )?;
        let settings = haiku["args"]
            .as_array()
            .and_then(|args| {
                args.windows(2)
                    .find(|pair| pair[0] == "--settings")
                    .map(|pair| &pair[1])
            })
            .unwrap_or(&Value::Null);
        let settings = read_json(&v.output_file(settings)?)?;
        v.record("haikuSettings", settings.clone());
        v.check(
            "the gateway expert leaves the Haiku auto-compaction window to Claude Code",
            settings == json!({"disableAllHooks": true}),
        )
    })
}

pub fn flow_video_research(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-video-research";
    record_flow(bin, out, scratch, id, id, |world, exe, observations| {
        let mut v = Video::create(world, exe, observations)?;
        let [a, b, c] = ["A1234567890", "B1234567890", "C1234567890"];
        let query = |name: &str, ids: &[&str]| {
            let cards: Vec<_> = ids.iter().map(|id| json!({"id": id})).collect();
            json!({"query": name, "url": "https://www.youtube.com/results", "cards": cards})
        };
        let detail = |id: &str, views: &str| json!({"id": id, "title": "Fixture", "views": views, "error": null});
        let mut failed = query("second", &[]);
        failed["error"] = json!("collector temporarily unavailable");
        write_json(
            v.dir.join("youtube-search.json"),
            &json!({"captured": "2026-02-01T01:00:00+01:00",
            "searches": [query("first", &[a, a, c]), failed]}),
        )?;
        write_json(
            v.dir.join("youtube-watch.json"),
            &json!([detail(a, "10000")]),
        )?;
        write_json(
            v.dir.join("follow-up.json"),
            &json!({"queries": [query("third", &[a, b])],
            "watch": [detail(b, "15000")]}),
        )?;
        let input = v.owner_file(&json!({"dir": v.dir, "supplements": ["follow-up.json"],
            "reviews": [{"id": a, "basis": "storyboard", "evidence": "brief.md"}]}))?;
        let (_, first) = v.file_command(&["video", "research"], "--args", &input)?;
        v.check("preserve scope and distinguish failed query", first["coverage"] == json!({
            "queries": 3, "failedQueries": 1, "candidates": 3, "verified": 2, "reviewed": 1, "viewsUnconfirmed": 1, "pending": 1,
        }))?;
        v.check(
            "resume knows the exact pending card",
            first["pending"] == json!([b]),
        )?;
        let report = read_json(&v.output_file(&first["file"])?)?;
        v.record("researchReportBeforeAdoption", report);

        let (_, adopted) = v.start(json!({"research": first["file"], "adopt": v.adopt()}))?;
        v.owner_file(&json!({"dir": v.dir, "supplements": ["follow-up.json"],
            "reviews": [{"id": b, "basis": "video-and-audio", "evidence": "scenario.md"}]}))?;
        let (_, next) = v.file_command(&["video", "research"], "--args", &input)?;
        v.check(
            "merge new evidence with the earlier review",
            next["coverage"]["reviewed"] == 2 && next["pending"] == json!([]),
        )?;
        let report = read_json(&v.output_file(&next["file"])?)?;
        v.record("researchReportAfterFollowUp", report);
        let run_id = required_str(&adopted["runId"], "adopted runId")?;
        let (_, resumed) = v.restart(run_id)?;
        v.check(
            "an active video retains its report even as the next researcher records more coverage",
            resumed["video"]["research"]["coverage"]["reviewed"] == 1
                && decide(&resumed)["stage"] == "final",
        )
    })
}

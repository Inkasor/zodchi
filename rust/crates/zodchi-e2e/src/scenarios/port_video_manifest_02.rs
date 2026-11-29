use super::{
    port_video_manifest_01::{base64, observe_snapshot},
    Observations,
};
use crate::harness::World;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::SystemTime,
};
use zodchi_flow_engine::video_media::stamp;

const MEDIA: &[u8] = b"synthetic frames";
const LINK_PREREQUISITE: &str = "Fixture link creation was denied";

pub fn video_manifest_renders(_bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record(out, scratch, "video-manifest-renders", renders)
}

pub fn video_manifest_status(_bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record(out, scratch, "video-manifest-status", status)
}

pub fn video_manifest_paths(_bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record(out, scratch, "video-manifest-paths", paths)
}

fn record(
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    run: impl FnOnce(&mut Fixture<'_>) -> io::Result<()>,
) -> io::Result<()> {
    let mut observations = Vec::new();
    let (result, root, commands, assertions) = match World::for_scenario(out, scratch, id) {
        Ok(mut world) => {
            let result = Fixture::new(&mut world, &mut observations).and_then(|mut w| {
                let result = run(&mut w);
                let cleanup = fs::remove_dir_all(&w.root);
                result.and(cleanup)
            });
            (result, Some(world.root), world.commands, world.assertions)
        }
        Err(error) => (Err(error), scratch.map(Path::to_path_buf), vec![], vec![]),
    };
    let verdict = match &result {
        Ok(()) => "pass",
        Err(error)
            if crate::startup_blocked(error)
                || error.to_string().starts_with(LINK_PREREQUISITE) =>
        {
            "blocked"
        }
        Err(_) => "fail",
    };
    fs::create_dir_all(out)?;
    fs::write(
        out.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&json!({
            "scenario": id, "root": root, "commands": commands, "assertions": assertions,
            "observations": observations, "verdict": verdict,
            "error": result.as_ref().err().map(ToString::to_string),
        }))?,
    )?;
    result
}

struct Fixture<'a> {
    world: &'a mut World,
    observations: &'a mut Observations,
    root: PathBuf,
    dir: PathBuf,
    helper: PathBuf,
    cwd: PathBuf,
}

impl<'a> Fixture<'a> {
    fn new(world: &'a mut World, observations: &'a mut Observations) -> io::Result<Self> {
        let root = world.dir.join("video-manifest");
        let dir = root.join("video");
        let helper = world
            .checkout()?
            .join("scripts")
            .join("e2e")
            .join("fixtures")
            .join("video-manifest-v1.mjs");
        let cwd = env::current_dir()?;
        fs::create_dir_all(&dir)?;
        Ok(Self {
            world,
            observations,
            root,
            dir,
            helper,
            cwd,
        })
    }

    fn require(&mut self, name: &str, passed: bool) -> io::Result<()> {
        self.world.assertion(name.into(), passed)
    }

    fn manifest(&self) -> PathBuf {
        self.dir.join("manifest.json")
    }

    fn read(&self) -> io::Result<Value> {
        Ok(serde_json::from_slice(&fs::read(self.manifest())?)?)
    }

    fn edit(&self, change: impl FnOnce(&mut Value) -> io::Result<()>) -> io::Result<()> {
        let mut value = self.read()?;
        change(&mut value)?;
        let mut bytes = serde_json::to_vec_pretty(&value)?;
        bytes.push(b'\n');
        fs::write(self.manifest(), bytes)
    }

    // Use the existing byte stamp for compact JSON and literal media. Keep the
    // hash input outside the video tree whose rollback and mtimes are checked.
    fn digest(&self, bytes: &[u8]) -> io::Result<Value> {
        let input = self.world.dir.join("digest-input");
        fs::write(&input, bytes)?;
        let result = file_digest(&input);
        fs::remove_file(&input)?;
        result
    }

    fn init(&mut self) -> io::Result<Value> {
        self.call("video-init", init_fields())
    }

    fn allocate(&mut self) -> io::Result<Value> {
        self.call("video-render-new", build_fields())
    }

    fn add_editorial(&self) -> io::Result<()> {
        let footage = self.dir.join("footage");
        fs::create_dir(&footage)?;
        fs::write(footage.join("demo.mp4"), "source frames")?;
        self.edit(|draft| {
            for (key, row) in [
                ("sources", json!({"id":"demo","kind":"screen","path":"footage/demo.mp4","sha256":null,"note":""})),
                ("segments", json!({"id":"s3","source":"demo","in":0,"out":405,"speed":1,"speedMarked":false,
                    "reason":"Show the saved order","evidence":"A new order number appears","model":"","effort":""})),
                ("audio", json!({"id":"theme","role":"music","origin":"own","source":null,
                    "license":"Original composition","attribution":"Demo ensemble","licenseChecked":true})),
                ("claims", json!({"id":"visible","text":"A new order exists","kind":"confirmed",
                    "segment":"s3","confirmation":"New number at 6:41 of s3","note":""})),
            ] {
                draft[key].as_array_mut().ok_or_else(|| io::Error::other(format!("expected manifest {key} array")))?.push(row);
            }
            Ok(())
        })
    }

    fn finish(&mut self, render: &Value) -> io::Result<Value> {
        fs::File::create_new(self.render_path(render)?)?.write_all(MEDIA)?;
        self.call("video-render-done", done_fields(render, true))
    }

    fn render_path(&self, render: &Value) -> io::Result<PathBuf> {
        let path = render["absolutePath"]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("expected render absolutePath"))?;
        let parent = render_folder(&path)?;
        let renders = self.dir.join("renders");
        if parent.parent() != Some(renders.as_path())
            || crate::harness::real_path(parent)? != parent
        {
            return Err(io::Error::other(
                "render path is outside the fixture renders tree",
            ));
        }
        match fs::symlink_metadata(&path) {
            Ok(info) if !info.is_file() || is_link(&info) => {
                return Err(io::Error::other("expected a regular fixture render file"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(path)
    }

    fn call(&mut self, command: &str, fields: Value) -> io::Result<Value> {
        self.invoke(command, fields, true, "")
    }

    fn refuse(&mut self, command: &str, fields: Value) -> io::Result<Value> {
        self.invoke(command, fields, false, "")
    }

    fn invoke(&mut self, command: &str, fields: Value, ok: bool, fail: &str) -> io::Result<Value> {
        let before = snapshot(&self.root)?;
        observe_snapshot(
            self.world,
            self.observations,
            "snapshot-before",
            &self.root,
            json!(&before.entries),
        );
        let mut spec = json!({"api": 1, "dir": self.dir});
        for (key, value) in fields
            .as_object()
            .ok_or_else(|| io::Error::other("expected spec fields"))?
        {
            spec[key] = value.clone();
        }
        let argv = [
            self.helper.to_string_lossy().into_owned(),
            command.to_owned(),
            serde_json::to_string(&spec)?,
        ];
        let command_result = run_helper(self.world, &self.cwd, &argv, fail);
        let after = snapshot(&self.root)?;
        observe_snapshot(
            self.world,
            self.observations,
            "snapshot-after",
            &self.root,
            json!(&after.entries),
        );
        let (code, stdout, stderr) = command_result?;
        if let Err(error) = self.require(&format!("{command} exits zero"), code == Some(0)) {
            let diagnostic = if stderr.is_empty() { &stdout } else { &stderr };
            return Err(io::Error::other(format!(
                "{error} (got {code:?}): {diagnostic}"
            )));
        }
        let line = stdout
            .strip_suffix('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line));
        self.require(
            "helper prints exactly one JSON object line",
            line.is_some_and(|line| {
                line.starts_with('{') && line.ends_with('}') && !line.contains(['\r', '\n'])
            }),
        )?;
        let answer: Value = serde_json::from_str(&stdout)?;
        self.require("answer api is 1", answer["api"] == 1)?;
        self.require("answer omits plugin", answer.get("plugin").is_none())?;
        let mut body = answer
            .as_object()
            .ok_or_else(|| io::Error::other("expected helper answer object"))?
            .clone();
        let last = body.keys().next_back().map(String::as_str) == Some("lineSha256");
        let line_digest = body.shift_remove("lineSha256");
        let computed = self.digest(&serde_json::to_vec(&Value::Object(body))?)?;
        self.require(
            "lineSha256 matches the ordered compact JSON body",
            line_digest.as_ref() == Some(&computed),
        )?;
        self.require("lineSha256 is the last answer field", last)?;
        self.require("answer ok matches the expected outcome", answer["ok"] == ok)?;
        if !ok {
            self.require(
                "refusal has a nonempty error string",
                answer["error"]
                    .as_str()
                    .is_some_and(|error| !error.is_empty()),
            )?;
        }
        if let Some(hash) = answer.get("manifestSha256") {
            let computed = file_digest(&self.manifest())?;
            self.require(
                "manifestSha256 matches the manifest bytes",
                *hash == computed,
            )?;
        }
        if !ok || command == "video-check" {
            self.require(
                "refusal or check leaves entries, file bytes and mtimes intact",
                before == after,
            )?;
        }
        if ok && command == "video-render-new" {
            let absolute = self.render_path(&answer)?;
            let relative = answer["path"].as_str().unwrap_or("");
            self.require(
                "allocation reports the contained path and leaves media absent",
                absolute == self.dir.join(relative)
                    && fs::symlink_metadata(&absolute)
                        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
            )?;
        }
        self.world.commands.last_mut().expect("helper recorded")["json"] = answer.clone();
        Ok(answer)
    }
}

fn file_digest(path: &Path) -> io::Result<Value> {
    let measured = stamp(path).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(measured["sha256"].clone())
}

#[derive(Default, PartialEq)]
struct Snapshot {
    entries: Vec<Value>,
    modified: Vec<SystemTime>,
}

fn snapshot(root: &Path) -> io::Result<Snapshot> {
    fn visit(root: &Path, path: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
        let name = path.strip_prefix(root).map_err(io::Error::other)?;
        let info = fs::symlink_metadata(path)?;
        if is_link(&info) {
            snapshot
                .entries
                .push(json!([name, "link", fs::read_link(path)?]));
        } else if info.is_dir() {
            snapshot.entries.push(json!([name, "directory"]));
            let mut children = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            children.sort_by_key(|entry| entry.file_name());
            for child in children {
                visit(root, &child.path(), snapshot)?;
            }
        } else {
            snapshot.modified.push(info.modified()?);
            snapshot
                .entries
                .push(json!([name, "file", base64(&fs::read(path)?)]));
        }
        Ok(())
    }
    let mut result = Snapshot::default();
    visit(root, root, &mut result)?;
    Ok(result)
}

fn is_link(info: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // NTFS junctions are reparse points and must never be traversed here.
        info.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        info.file_type().is_symlink()
    }
}

fn run_helper(
    world: &mut World,
    cwd: &Path,
    argv: &[String],
    fail: &str,
) -> io::Result<(Option<i32>, String, String)> {
    let mut entry = json!({
        "program": "node", "argv": argv, "cwd": cwd, "code": null,
        "stdout": "", "stderr": "", "stdoutBytes": [], "stderrBytes": [], "timedOut": false,
        "env": {"ZODCHI_VIDEO_FAIL": fail},
    });
    let result = (|| {
        let mut command = Command::new("node");
        command
            .args(argv)
            .current_dir(cwd)
            .env("ZODCHI_VIDEO_FAIL", fail)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        // Like the original spawnSync call, wait without a deadline but kill the
        // child if its combined buffered output crosses Node's default limit.
        let total = AtomicUsize::new(0);
        let (stdout, stderr, capture_error) = thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let stderr_tx = tx.clone();
            let total = &total;
            let stdout = scope.spawn(move || capture(stdout, total, tx));
            let stderr = scope.spawn(move || capture(stderr, total, stderr_tx));
            let mut error = None;
            for outcome in rx {
                if let Err(failure) = outcome {
                    if error.is_none() {
                        error = Some(failure);
                        let _ = child.kill();
                    }
                }
            }
            (
                stdout.join().expect("stdout reader"),
                stderr.join().expect("stderr reader"),
                error,
            )
        });
        let exit = child.wait();
        let out = String::from_utf8_lossy(&stdout).into_owned();
        let err = String::from_utf8_lossy(&stderr).into_owned();
        entry["stdoutBytes"] = json!(stdout);
        entry["stderrBytes"] = json!(stderr);
        entry["stdout"] = json!(out);
        entry["stderr"] = json!(err);
        let code = exit?.code();
        entry["code"] = json!(code);
        if code == Some(-1073741502) {
            return Err(io::Error::other(
                "node exited with STATUS_DLL_INIT_FAILED (0xC0000142)",
            ));
        }
        if let Some(error) = capture_error {
            return Err(error);
        }
        Ok((code, out, err))
    })();
    if let Err(error) = &result {
        entry["error"] = json!(error.to_string());
    }
    world.commands.push(entry);
    result
}

fn capture(
    mut pipe: impl Read,
    total: &AtomicUsize,
    done: mpsc::Sender<io::Result<()>>,
) -> Vec<u8> {
    const LIMIT: usize = 1024 * 1024;
    let mut bytes = Vec::new();
    let mut buf = [0; 8192];
    let result = loop {
        match pipe.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                let previous = total.fetch_add(n, Ordering::Relaxed);
                bytes.extend_from_slice(&buf[..n]);
                if previous + n > LIMIT {
                    break Err(io::Error::other(
                        "node exceeded spawnSync's 1 MiB output buffer",
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => break Err(error),
        }
    };
    let _ = done.send(result);
    bytes
}

fn init_fields() -> Value {
    json!({"id": "demo", "format": "short"})
}

fn build_fields() -> Value {
    json!({"purpose": "build", "ext": "mp4"})
}

fn done_fields(render: &Value, ok: bool) -> Value {
    json!({"render": render["render"], "ok": ok})
}

fn render_folder(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::other("expected a render directory"))
}

fn in_order(text: &Value, first: &str, second: &str) -> bool {
    text.as_str().is_some_and(|text| {
        text.split(['\n', '\r', '\u{2028}', '\u{2029}'])
            .any(|line| {
                line.split_once(first)
                    .is_some_and(|(_, tail)| tail.contains(second))
            })
    })
}

fn iso_millis(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let format = b"0000-00-00T00:00:00.000Z";
    text.len() == format.len()
        && text.bytes().zip(format).all(|(byte, expected)| {
            if *expected == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == *expected
            }
        })
}

fn renders(w: &mut Fixture<'_>) -> io::Result<()> {
    w.init()?;
    let first = w.allocate()?;
    let second = w.allocate()?;
    w.require(
        "first render has the canonical relative path",
        first["path"] == "renders/r1/r1.mp4",
    )?;
    let first_expected = w.dir.join("renders").join("r1").join("r1.mp4");
    w.require(
        "first absolutePath is under the video directory",
        first["absolutePath"] == json!(first_expected),
    )?;
    w.require(
        "allocated render paths are distinct",
        first["absolutePath"] != second["absolutePath"],
    )?;
    w.require(
        "allocation has not created first render media",
        !first_expected.exists(),
    )?;
    let first_path = w.render_path(&first)?;
    let second_path = w.render_path(&second)?;
    fs::remove_dir(render_folder(&second_path)?)?;
    let third = w.allocate()?;
    w.require(
        "allocation counts the removed directory's manifest row",
        third["render"] == "r3",
    )?;
    fs::create_dir(w.dir.join("renders").join("r7"))?;
    w.refuse("video-render-new", json!({"purpose":"build","ext":"wav"}))?;
    for fail in ["write", "rename"] {
        w.invoke("video-render-new", build_fields(), false, fail)?;
    }
    let next = w.allocate()?;
    w.require(
        "next allocation counts the orphan without consuming rolled-back IDs",
        next["render"] == "r8",
    )?;

    let done = done_fields(&first, true);
    w.refuse("video-render-done", done.clone())?;
    fs::write(&first_path, b"")?;
    w.refuse("video-render-done", done.clone())?;
    fs::write(&first_path, MEDIA)?;
    let built = w.call("video-render-done", done.clone())?;
    let media_digest = w.digest(MEDIA)?;
    w.require(
        "successful completion records media bytes and digest within the delivery limit",
        built["state"] == "built"
            && built["bytes"] == MEDIA.len()
            && built["sha256"] == media_digest
            && built["overDeliveryLimit"] == false,
    )?;
    let repeat = w.refuse("video-render-done", done)?;
    w.require(
        "completion is final and points to video-render-new",
        in_order(&repeat["error"], "final", "video-render-new"),
    )?;
    w.edit(|m| {
        m["deliveryLimitBytes"] = json!(1);
        Ok(())
    })?;
    let next_done = w.finish(&next)?;
    w.require(
        "completion reports media above the lowered delivery limit",
        next_done["overDeliveryLimit"] == true,
    )?;
    let failed = w.call(
        "video-render-done",
        json!({"render":second["render"],"ok":false,"note":"encoder stopped"}),
    )?;
    w.require(
        "unsuccessful render is recorded as failed",
        failed["state"] == "failed",
    )?;
    let manifest = w.read()?;
    let row = &manifest["renders"][1];
    w.require(
        "failed render stores its note and null media measurements",
        row["state"] == "failed"
            && row["note"] == "encoder stopped"
            && row.get("bytes") == Some(&Value::Null)
            && row.get("sha256") == Some(&Value::Null),
    )?;
    w.require(
        "failed render has a UTC completion timestamp with milliseconds",
        iso_millis(&row["doneAt"]),
    )?;
    let history = manifest["history"]
        .as_array()
        .ok_or_else(|| io::Error::other("expected history array"))?;
    w.require(
        "failed render has exactly one completion event",
        history
            .iter()
            .filter(|row| row["event"] == "render-done" && row["render"] == second["render"])
            .count()
            == 1,
    )?;
    w.refuse("video-render-done", done_fields(&second, false))?;
    Ok(())
}

fn replace(fields: &Value, key: &str, value: Value) -> Value {
    let mut copy = fields.clone();
    copy[key] = value;
    copy
}

fn omit(fields: &Value, key: &str) -> Value {
    let mut copy = fields.clone();
    copy.as_object_mut()
        .expect("status spec is an object")
        .shift_remove(key);
    copy
}

fn change_cut(m: &mut Value) -> io::Result<()> {
    m["segments"][0]["out"] = json!(300);
    m["audio"][0]["attribution"] = json!("Second ensemble");
    Ok(())
}

fn owner_entry(w: &mut Fixture<'_>, event: &str, render: &Value, spec: &Value) -> io::Result<()> {
    let manifest = w.read()?;
    let entry = manifest["history"].as_array().and_then(|rows| rows.last());
    w.require(
        "last history event records the owner decision verbatim",
        entry.is_some_and(|entry| {
            entry["event"] == event
                && entry["render"] == render["render"]
                && entry["by"] == "owner"
                && entry["words"] == spec["ownerWords"]
        }),
    )
}

fn status(w: &mut Fixture<'_>) -> io::Result<()> {
    const SET: &str = "video-set-status";
    const CHECK: &str = "video-check";
    let different = vec![42; MEDIA.len()];
    w.init()?;
    w.add_editorial()?;
    let first = w.allocate()?;
    let accept = json!({"status":"accepted","render":first["render"],"ownerConfirmed":true,"ownerWords":"I approve the first cut."});
    let mut publish = accept.clone();
    publish["status"] = json!("published");
    publish["ownerWords"] = json!("I published the first cut.");
    publish["publicationId"] = json!("demo-release");
    publish["snapshotAt"] = json!("2026-01-02T12:00:00Z");
    w.refuse(SET, accept.clone())?;
    w.finish(&first)?;
    for invalid in [
        omit(&accept, "ownerConfirmed"),
        replace(&accept, "ownerConfirmed", json!("true")),
        omit(&accept, "ownerWords"),
        replace(&accept, "ownerWords", json!(" ")),
        replace(&accept, "ownerWords", json!("a".repeat(2001))),
        publish.clone(),
    ] {
        w.refuse(SET, invalid)?;
    }
    let original = w.read()?["renders"][0].clone();
    let edit_digest = w.digest(&serde_json::to_vec(&original["edit"])?)?;
    w.require(
        "first allocation digest binds its saved editorial cut",
        first["editSha256"] == edit_digest,
    )?;

    w.edit(change_cut)?;
    let second = w.allocate()?;
    w.finish(&second)?;
    w.require(
        "changing the cut changes its allocation digest",
        second["editSha256"] != first["editSha256"],
    )?;
    let stale = w.refuse(SET, accept.clone())?;
    w.require(
        "stale approval explains that the new draft needs a new render",
        in_order(&stale["error"], "draft changed", "new render"),
    )?;
    let probe = w.call("video-render-new", json!({"purpose":"probe","ext":"wav"}))?;
    w.finish(&probe)?;
    w.refuse(SET, replace(&accept, "render", probe["render"].clone()))?;
    w.edit(|m| {
        m["audio"][0]["attribution"] = json!("");
        Ok(())
    })?;
    let unready = w.allocate()?;
    w.finish(&unready)?;
    w.refuse(SET, replace(&accept, "render", unready["render"].clone()))?;

    w.edit(|m| {
        let edit = original["edit"]
            .as_object()
            .ok_or_else(|| io::Error::other("expected the original frozen edit"))?;
        for (key, value) in edit {
            m[key] = value.clone();
        }
        Ok(())
    })?;
    let first_path = w.render_path(&first)?;
    fs::write(&first_path, &different)?;
    w.refuse(SET, accept.clone())?;
    let unchecked = w.call(CHECK, json!({}))?;
    w.require(
        "default check has no readiness findings for changed media",
        unchecked["notReady"] == json!([]),
    )?;
    let unchecked = w.call(CHECK, json!({"verifyFiles":false}))?;
    w.require(
        "disabling media verification leaves readiness clear",
        unchecked["notReady"] == json!([]),
    )?;
    let checked = w.call(CHECK, json!({"verifyFiles":true}))?;
    w.require(
        "file verification identifies the changed first render",
        checked["notReady"][0]
            .as_str()
            .is_some_and(|line| line.contains("renders[0]")),
    )?;
    fs::write(&first_path, MEDIA)?;
    let accepted = w.call(SET, accept.clone())?;
    w.require(
        "acceptance chooses the original render and editorial digest",
        accepted["status"] == "accepted"
            && accepted["chosen"] == first["render"]
            && accepted["editSha256"] == first["editSha256"],
    )?;
    owner_entry(w, "accepted", &first, &accept)?;
    w.refuse(SET, replace(&accept, "render", second["render"].clone()))?;
    w.refuse(SET, replace(&accept, "status", json!("draft")))?;
    w.edit(change_cut)?;
    let later = w.allocate()?;
    w.finish(&later)?;
    let manifest = w.read()?;
    w.require(
        "later cut preserves the accepted render record",
        manifest["renders"][0] == original,
    )?;
    w.require(
        "later cut preserves the approved media bytes",
        fs::read(&first_path)? == MEDIA,
    )?;
    w.require(
        "later cut preserves the chosen render",
        w.read()?["chosen"] == first["render"],
    )?;

    w.refuse(SET, replace(&publish, "render", second["render"].clone()))?;
    w.refuse(SET, omit(&publish, "publicationId"))?;
    w.refuse(
        SET,
        replace(&publish, "snapshotAt", json!("2026-02-30T12:00:00Z")),
    )?;
    fs::write(&first_path, &different)?;
    w.refuse(SET, publish.clone())?;
    fs::write(&first_path, MEDIA)?;
    let published = w.call(SET, publish.clone())?;
    w.require(
        "publication chooses the approved render and editorial digest",
        published["status"] == "published"
            && published["chosen"] == first["render"]
            && published["editSha256"] == first["editSha256"],
    )?;
    owner_entry(w, "published", &first, &publish)?;
    w.require(
        "publication stores the release ID and snapshot time",
        w.read()?["publication"]
            == json!({
                "id":publish["publicationId"], "snapshotAt":publish["snapshotAt"],
            }),
    )?;
    let later = w.allocate()?;
    w.finish(&later)?;
    w.require(
        "another build preserves the published render record",
        w.read()?["renders"][0] == original,
    )?;
    let checked = w.call(CHECK, json!({"verifyFiles":true}))?;
    w.require(
        "published manifest has no verification errors",
        checked["errors"] == json!([]),
    )
}

fn paths(w: &mut Fixture<'_>) -> io::Result<()> {
    for dir in [
        "relative".to_owned(),
        format!("{}/../video", w.dir.display()),
        format!("{}\\..\\video", w.dir.display()),
        w.dir.join("missing").to_string_lossy().into_owned(),
    ] {
        w.refuse("video-init", replace(&init_fields(), "dir", json!(dir)))?;
    }
    let outside = w.root.join("outside");
    fs::create_dir(&outside)?;
    let target = outside.join("frames");
    fs::write(&target, MEDIA)?;
    let renders = w.dir.join("renders");
    link_dir(&outside, &renders).map_err(link_error)?;
    w.refuse("video-init", init_fields())?;
    unlink_dir(&renders)?;
    w.init()?;
    fs::remove_dir(&renders)?;
    link_dir(&outside, &renders).map_err(link_error)?;
    w.refuse("video-render-new", build_fields())?;
    unlink_dir(&renders)?;
    fs::create_dir(&renders)?;
    w.add_editorial()?;
    w.edit(|m| {
        m["sources"][0]["path"] = json!(outside);
        Ok(())
    })?;
    let checked = w.call("video-check", json!({}))?;
    w.require(
        "an existing source directory counts as a present path",
        checked["warnings"] == json!([]),
    )?;
    w.edit(|m| {
        m["sources"][0]["path"] = json!(outside.join("missing"));
        Ok(())
    })?;
    let checked = w.call("video-check", json!({}))?;
    w.require(
        "a missing source produces a path warning",
        in_order(&checked["warnings"][0], "source", "path"),
    )?;
    let render = w.allocate()?;
    let absolute = w.render_path(&render)?;
    let folder = render_folder(&absolute)?;
    fs::remove_dir(folder)?;
    link_dir(&outside, folder).map_err(link_error)?;
    w.refuse("video-render-done", done_fields(&render, true))?;
    unlink_dir(folder)?;
    fs::create_dir(folder)?;
    link_file(&target, &absolute).map_err(link_error)?;
    w.refuse("video-render-done", done_fields(&render, true))?;
    Ok(())
}

fn link_error(error: io::Error) -> io::Error {
    // Node's Windows symlink EPERM corresponds to access or privilege errors.
    if (cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 1314)))
        || (cfg!(unix) && error.raw_os_error() == Some(1))
    {
        return io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{LINK_PREREQUISITE}: {error}"),
        );
    }
    error
}

#[cfg(unix)]
use std::os::unix::fs::{symlink as link_dir, symlink as link_file};
#[cfg(windows)]
use std::os::windows::fs::symlink_file as link_file;

#[cfg(unix)]
fn unlink_dir(link: &Path) -> io::Result<()> {
    fs::remove_file(link)
}

#[cfg(windows)]
fn unlink_dir(link: &Path) -> io::Result<()> {
    fs::remove_dir(link)
}

// Fixture junctions use the same native reparse point as Node's junction mode.
#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) -> io::Result<()> {
    use std::{
        ffi::c_void,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        ptr,
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            handle: *mut c_void,
            code: u32,
            input: *const c_void,
            input_size: u32,
            output: *mut c_void,
            output_size: u32,
            bytes_returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    // A mount-point reparse buffer stores the NT substitute name and display
    // name as NUL-terminated UTF-16, with offsets and lengths counted in bytes.
    let target = target
        .to_str()
        .ok_or_else(|| io::Error::other("expected a Unicode junction target"))?;
    let display = if let Some(unc) = target.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        target.strip_prefix(r"\\?\").unwrap_or(target).to_owned()
    };
    let substitute = if let Some(unc) = display.strip_prefix(r"\\") {
        format!(r"\??\UNC\{unc}")
    } else {
        format!(r"\??\{display}")
    };
    let substitute: Vec<_> = substitute.encode_utf16().collect();
    let display: Vec<_> = display.encode_utf16().collect();
    let substitute_bytes = substitute.len() * 2;
    let display_bytes = display.len() * 2;
    let display_offset = substitute_bytes + 2;
    let data_bytes = 8 + display_offset + display_bytes + 2;
    if data_bytes + 8 > 16 * 1024 {
        return Err(io::Error::other(
            "fixture junction path exceeds the reparse buffer",
        ));
    }
    let mut buffer = Vec::new();
    buffer.extend_from_slice(&0xA000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
    for field in [
        data_bytes,
        0,
        0,
        substitute_bytes,
        display_offset,
        display_bytes,
    ] {
        buffer.extend_from_slice(&(field as u16).to_le_bytes());
    }
    for unit in substitute.into_iter().chain([0]).chain(display).chain([0]) {
        buffer.extend_from_slice(&unit.to_le_bytes());
    }

    fs::create_dir(link)?;
    let dir = fs::OpenOptions::new()
        .write(true)
        .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        .open(link)?;
    let mut bytes_returned = 0;
    // The handle is open and the input buffer lives through this synchronous call.
    let result = unsafe {
        DeviceIoControl(
            dir.as_raw_handle(),
            0x0009_00A4, // FSCTL_SET_REPARSE_POINT
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            ptr::null_mut(),
            0,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

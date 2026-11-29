use super::{record_flow, Observations};
use crate::harness::{real_path, World};
use serde_json::{json, Map, Value};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};
use zodchi_flow_engine::video_media::stamp;

const INIT: &str = "video-init";
const CHECK: &str = "video-check";
const ALLOCATE: &str = "video-render-new";
const COMPLETE: &str = "video-render-done";
const LEVELS: [&str; 3] = ["errors", "notReady", "warnings"];

pub fn video_manifest_init(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "video-manifest-init";
    record_flow(bin, out, scratch, id, id, |world, _, observations| {
        with_fixture(world, observations, run_init)
    })
}

pub fn video_manifest_check(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "video-manifest-check";
    record_flow(bin, out, scratch, id, id, |world, _, observations| {
        with_fixture(world, observations, run_check)
    })
}

fn init() -> Value {
    json!({"id": "demo", "format": "short"})
}

fn build() -> Value {
    json!({"purpose": "build", "ext": "mp4"})
}

fn run_init(f: &mut Fixture<'_>) -> io::Result<()> {
    f.refuse(INIT, json!({"id": "bad id", "format": "short"}))?;
    f.refuse(INIT, json!({"id": "demo", "format": "square"}))?;
    f.call(INIT, json!({"format": "long"}), Call::refusal(2))?;
    f.call(INIT, json!({"api": 2, "extra": true}), Call::refusal(3))?;
    f.call("", json!({}), Call::refusal(2))?;
    f.call(
        INIT,
        json!({"id": "demo", "format": "short", "extra": false}),
        Call::refusal(2),
    )?;
    for raw in ["{", "[]", "b64:***"] {
        f.call(
            INIT,
            json!({}),
            Call {
                spec: Spec::Raw(raw),
                ..Call::refusal(2)
            },
        )?;
    }
    f.call(INIT, init(), Call::fault("rename"))?;
    let answer = f.call(
        INIT,
        json!({"id": "demo", "format": "short", "title": "Demo cut"}),
        Call {
            spec: Spec::Base64,
            ..Call::default()
        },
    )?;
    f.assert(
        "init reports manifest.json",
        answer["manifest"] == "manifest.json",
    )?;
    let entries = directory_entries(&f.dir)?;
    f.assert(
        "init creates only manifest.json and renders",
        entries == [PathBuf::from("manifest.json"), PathBuf::from("renders")],
    )?;
    let manifest = f.read()?;
    let header = json!([
        manifest["status"],
        manifest["deliveryLimitBytes"],
        manifest["proposed"]["title"],
        manifest["history"][0]["event"]
    ]);
    f.assert(
        "manifest starts as a draft with the default delivery limit, title and init event",
        header == json!(["draft", 20971520, "Demo cut", "init"]),
    )?;
    f.refuse(INIT, init())?;

    *f.world = f.world.next_fixture("video-manifest-init-fresh")?;
    with_fixture(f.world, f.observations, |fresh| {
        fs::create_dir(fresh.dir.join("renders"))?;
        fresh.call(INIT, init(), Call::fault("write"))?;
        fresh.invoke(INIT, init())?;
        Ok(())
    })
}

fn run_check(f: &mut Fixture<'_>) -> io::Result<()> {
    f.refuse(CHECK, json!({}))?;
    fs::write(&f.manifest, "{")?;
    f.refuse(CHECK, json!({}))?;
    fs::remove_file(&f.manifest)?;
    f.invoke(INIT, init())?;
    let draft = f.invoke(CHECK, json!({}))?;
    f.assert(
        "a new draft first reports missing segments",
        draft["notReady"][0]
            .as_str()
            .is_some_and(|line| line.contains("segments")),
    )?;
    f.add_editorial()?;
    let render = f.invoke(ALLOCATE, build())?;
    f.finish(&render)?;
    let base = f.read()?;
    let checked = f.invoke(CHECK, json!({"verifyFiles": true}))?;
    for level in LEVELS {
        f.assert(
            format!("verified manifest has no {level}"),
            checked[level] == json!([]),
        )?;
    }

    f.problem(&base, "errors", "extra", |m| {
        object(m, "/proposed")?.insert("extra".into(), json!(1));
        Ok(())
    })?;
    f.problem(&base, "errors", ".id", |m| duplicate_first(m, "/sources"))?;
    for (path, value, field) in [
        ("/segments/0/source", json!("gone"), ".source"),
        ("/segments/0/in", json!(405), ".out"),
        (
            "/renders/0/editSha256",
            json!("0".repeat(64)),
            ".editSha256",
        ),
        ("/claims/0/confirmation", json!(""), ".confirmation"),
        ("/renders/0/bytes", Value::Null, ".bytes"),
        ("/status", json!("accepted"), ".chosen"),
    ] {
        f.problem(&base, "errors", field, |m| replace(m, path, value))?;
    }
    f.problem(&base, "errors", ".history", |m| {
        duplicate_first(m, "/history")
    })?;
    f.problem(&base, "errors", ".path", |m| {
        replace(m, "/renders/0/path", json!("other.mp4"))
    })?;
    let digest_file = f.digest_file.clone();
    f.problem(&base, "errors", ".edit.segments[0].source", |m| {
        replace(m, "/renders/0/edit/segments/0/source", json!("gone"))?;
        let edit = &m["renders"][0]["edit"];
        let digest = digest_json(&digest_file, edit)?;
        replace(m, "/renders/0/editSha256", digest)
    })?;
    f.problem(&base, "errors", ".history", |m| {
        array(m, "/history")?.reverse();
        Ok(())
    })?;
    f.problem(&base, "errors", ".by", |m| {
        replace(m, "/history/0/by", json!("owner"))
    })?;
    f.problem(&base, "errors", ".segments", |m| {
        replace(m, "/segments", json!({}))
    })?;
    f.refuse(ALLOCATE, build())?;

    for (level, path, value, field) in [
        ("notReady", "/segments/0/speed", json!(2), "speedMarked"),
        ("notReady", "/segments/0/reason", json!(""), ".reason"),
        (
            "notReady",
            "/audio/0/attribution",
            json!(""),
            ".attribution",
        ),
        ("notReady", "/audio/0/license", json!(""), ".license"),
        ("warnings", "/sources/0/path", json!("missing"), ".path"),
        ("warnings", "/segments/0/evidence", json!(""), ".evidence"),
    ] {
        f.problem(&base, level, field, |m| replace(m, path, value))?;
    }
    f.problem(&base, "warnings", ".licenseChecked", |m| {
        replace(m, "/audio/0/role", json!("voice"))?;
        replace(m, "/audio/0/origin", json!("synthetic"))?;
        replace(m, "/audio/0/licenseChecked", json!(false))
    })?;
    f.problem(&base, "warnings", ".kind", |m| {
        replace(m, "/claims/0/kind", json!("reported"))?;
        replace(m, "/claims/0/confirmation", json!(""))
    })?;
    fs::create_dir(f.dir.join("renders").join("r12"))?;
    f.problem(&base, "warnings", "renders/r12", |_| Ok(()))?;

    f.write(&json!([]))?;
    let malformed = f.invoke(CHECK, json!({}))?;
    f.assert(
        "a non-object manifest has structural errors",
        malformed["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty()),
    )?;
    f.assert(
        "a non-object manifest has null status and chosen and no renders",
        malformed.get("status") == Some(&Value::Null)
            && malformed.get("chosen") == Some(&Value::Null)
            && malformed["renders"] == json!([]),
    )?;
    let mut mixed = base;
    replace(
        &mut mixed,
        "/renders",
        json!([null, [], 42, {}, {"id": "r2"}]),
    )?;
    f.write(&mixed)?;
    let checked = f.invoke(CHECK, json!({}))?;
    let ids = checked["renders"]
        .as_array()
        .map(|renders| renders.iter().map(|row| &row["id"]).collect::<Vec<_>>());
    f.assert(
        "the mixed render list reports only r2",
        ids.is_some_and(|rows| rows.len() == 1 && rows[0] == "r2"),
    )
}

#[derive(Default)]
enum Spec<'a> {
    #[default]
    Json,
    Base64,
    Raw(&'a str),
}

#[derive(Default)]
struct Call<'a> {
    code: i32,
    refused: bool,
    fault: &'a str,
    spec: Spec<'a>,
}

impl<'a> Call<'a> {
    fn refusal(code: i32) -> Self {
        Self {
            code,
            refused: true,
            ..Self::default()
        }
    }

    fn fault(fault: &'a str) -> Self {
        Self {
            fault,
            ..Self::refusal(0)
        }
    }
}

struct Fixture<'a> {
    world: &'a mut World,
    observations: &'a mut Observations,
    root: PathBuf,
    dir: PathBuf,
    manifest: PathBuf,
    digest_file: PathBuf,
    helper: PathBuf,
    cwd: PathBuf,
}

fn with_fixture(
    world: &mut World,
    observations: &mut Observations,
    run: impl FnOnce(&mut Fixture<'_>) -> io::Result<()>,
) -> io::Result<()> {
    let root = world.dir.join("fixture");
    let dir = root.join("video");
    let helper = world
        .checkout()?
        .join("scripts")
        .join("e2e")
        .join("fixtures")
        .join("video-manifest-v1.mjs");
    let cwd = env::current_dir()?;
    let digest_file = world.dir.join("digest-input.json");
    fs::create_dir(&root)?;
    let mut fixture = Fixture {
        world,
        observations,
        root,
        manifest: dir.join("manifest.json"),
        dir,
        digest_file,
        helper,
        cwd,
    };
    let result = fs::create_dir(&fixture.dir).and_then(|()| run(&mut fixture));
    let cleanup = fs::remove_dir_all(&fixture.root);
    result.and(cleanup)
}

impl Fixture<'_> {
    fn read(&self) -> io::Result<Value> {
        Ok(serde_json::from_slice(&fs::read(&self.manifest)?)?)
    }

    fn write(&self, manifest: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(manifest)?;
        bytes.push(b'\n');
        fs::write(&self.manifest, bytes)
    }

    fn assert(&mut self, name: impl Into<String>, passed: bool) -> io::Result<()> {
        self.world.assertion(name.into(), passed)
    }

    fn invoke(&mut self, command: &str, fields: Value) -> io::Result<Value> {
        self.call(command, fields, Call::default())
    }

    fn refuse(&mut self, command: &str, fields: Value) -> io::Result<Value> {
        self.call(command, fields, Call::refusal(0))
    }

    fn call(&mut self, command: &str, fields: Value, options: Call<'_>) -> io::Result<Value> {
        let before = snapshot(&self.root)?;
        observe_snapshot(
            self.world,
            self.observations,
            "snapshot-before",
            &self.root,
            snapshot_value(&before),
        );
        let mut argv = vec![self.helper.to_string_lossy().into_owned()];
        if !command.is_empty() {
            let mut spec = json!({"api": 1, "dir": &self.dir});
            object(&mut spec, "")?.extend(
                fields
                    .as_object()
                    .ok_or_else(|| io::Error::other("invalid fixture arguments"))?
                    .clone(),
            );
            let argument = match options.spec {
                Spec::Json => serde_json::to_string(&spec)?,
                Spec::Base64 => format!("b64:{}", base64(&serde_json::to_vec(&spec)?)),
                Spec::Raw(raw) => raw.to_owned(),
            };
            argv.extend([command.to_owned(), argument]);
        }
        let (code, stdout, stderr) = self.run_node(&argv, options.fault)?;
        let after = snapshot(&self.root)?;
        observe_snapshot(
            self.world,
            self.observations,
            "snapshot-after",
            &self.root,
            snapshot_value(&after),
        );
        let name = if command.is_empty() {
            "(missing command)"
        } else {
            command
        };
        self.assert(
            format!("{name} exits {}", options.code),
            code == Some(options.code),
        )
        .map_err(|error| {
            let output = if stderr.is_empty() { &stdout } else { &stderr };
            io::Error::other(format!("{error} (got {code:?}): {output}"))
        })?;
        let line = stdout
            .strip_suffix("\r\n")
            .or_else(|| stdout.strip_suffix('\n'));
        self.assert(
            format!("{name} prints one JSON object line"),
            line.is_some_and(|line| {
                line.starts_with('{') && line.ends_with('}') && !line.contains(['\r', '\n'])
            }),
        )?;
        let answer: Value = serde_json::from_str(&stdout)?;
        self.assert(format!("{name} reports API 1"), answer["api"] == 1)?;
        self.assert(
            format!("{name} omits plugin"),
            answer.get("plugin").is_none(),
        )?;
        if options.code == 0 {
            let mut body = answer.clone();
            let fields = object(&mut body, "")?;
            let actual = fields.shift_remove("lineSha256");
            let expected = digest_json(&self.digest_file, &body)?;
            self.assert(
                format!("{name} line SHA-256 matches its body"),
                actual == Some(expected),
            )?;
            self.assert(
                format!("{name} puts lineSha256 last"),
                answer
                    .as_object()
                    .and_then(|fields| fields.keys().next_back())
                    .map(String::as_str)
                    == Some("lineSha256"),
            )?;
        } else {
            self.assert(
                format!("{name} omits lineSha256 on usage failure"),
                answer.get("lineSha256").is_none(),
            )?;
        }
        self.assert(
            format!("{name} reports ok={}", !options.refused),
            answer["ok"] == !options.refused,
        )?;
        if options.refused {
            self.assert(
                format!("{name} reports a nonempty error"),
                answer["error"]
                    .as_str()
                    .is_some_and(|error| !error.is_empty()),
            )?;
        }
        if let Some(actual) = answer.get("manifestSha256") {
            let expected = stamp(&self.manifest).map_err(io::Error::other)?;
            self.assert(
                format!("{name} manifest SHA-256 matches the file"),
                actual == &expected["sha256"],
            )?;
        }
        if options.refused || command == CHECK {
            self.assert(
                format!("{name} leaves the fixture untouched"),
                after == before,
            )?;
        }
        if !options.refused && command == ALLOCATE {
            let absolute = answer["absolutePath"].as_str().map(Path::new);
            let relative = answer["path"].as_str().unwrap_or("");
            let parent = absolute.and_then(Path::parent);
            self.assert(
                "allocation is contained by the fixture renders directory",
                absolute == Some(self.dir.join(relative).as_path())
                    && parent.and_then(Path::parent) == Some(self.dir.join("renders").as_path())
                    && parent.is_some_and(|dir| real_path(dir).is_ok_and(|real| real == dir))
                    && absolute.is_some_and(|file| {
                        fs::symlink_metadata(file)
                            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
                    }),
            )?;
        }
        self.world.commands.last_mut().expect("helper recorded")["json"] = answer.clone();
        Ok(answer)
    }

    fn run_node(
        &mut self,
        argv: &[String],
        fault: &str,
    ) -> io::Result<(Option<i32>, String, String)> {
        // The original callback uses spawnSync with the inherited cwd and environment
        // and has no per-invocation timeout. Keep that contract for this helper.
        let program = if cfg!(windows) { "node.exe" } else { "node" };
        let mut command = Command::new(program);
        command
            .args(argv)
            .current_dir(&self.cwd)
            .env("ZODCHI_VIDEO_FAIL", fault);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut record = json!({
            "program": program, "argv": argv, "cwd": &self.cwd,
            "env": {"ZODCHI_VIDEO_FAIL": fault},
            "code": null, "stdout": "", "stderr": "", "stdoutBytes": [], "stderrBytes": [],
            "timedOut": false,
        });
        let result = match command.output() {
            Ok(output) => {
                let code = output.status.code();
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                record["code"] = json!(code);
                record["stdout"] = json!(stdout);
                record["stderr"] = json!(stderr);
                record["stdoutBytes"] = json!(output.stdout);
                record["stderrBytes"] = json!(output.stderr);
                if cfg!(windows) && code == Some(-1073741502) {
                    Err(io::Error::other(
                        "node.exe exited with STATUS_DLL_INIT_FAILED",
                    ))
                } else {
                    Ok((code, stdout, stderr))
                }
            }
            Err(error) => Err(error),
        };
        if let Err(error) = &result {
            record["error"] = json!(error.to_string());
        }
        self.world.commands.push(record);
        result
    }

    fn add_editorial(&self) -> io::Result<()> {
        let footage = self.dir.join("footage");
        fs::create_dir(&footage)?;
        fs::write(footage.join("demo.mp4"), "source frames")?;
        let mut draft = self.read()?;
        array(&mut draft, "/sources")?.push(json!({
            "id": "demo", "kind": "screen", "path": "footage/demo.mp4", "sha256": null, "note": ""
        }));
        array(&mut draft, "/segments")?.push(json!({
            "id": "s3", "source": "demo", "in": 0, "out": 405, "speed": 1, "speedMarked": false,
            "reason": "Show the saved order", "evidence": "A new order number appears", "model": "", "effort": ""
        }));
        array(&mut draft, "/audio")?.push(json!({
            "id": "theme", "role": "music", "origin": "own", "source": null,
            "license": "Original composition", "attribution": "Demo ensemble", "licenseChecked": true
        }));
        array(&mut draft, "/claims")?.push(json!({
            "id": "visible", "text": "A new order exists", "kind": "confirmed",
            "segment": "s3", "confirmation": "New number at 6:41 of s3", "note": ""
        }));
        self.write(&draft)
    }

    fn finish(&mut self, render: &Value) -> io::Result<()> {
        let path = render["absolutePath"]
            .as_str()
            .map(Path::new)
            .ok_or_else(|| io::Error::other("render did not report an absolutePath"))?;
        let parent = path
            .parent()
            .filter(|_| path.is_absolute())
            .ok_or_else(|| io::Error::other("render path is not absolute"))?;
        if !real_path(parent)?.starts_with(&self.dir) {
            return Err(io::Error::other("render path is outside the fixture"));
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(b"synthetic frames")?;
        self.invoke(COMPLETE, json!({"render": render["render"], "ok": true}))?;
        Ok(())
    }

    fn problem(
        &mut self,
        base: &Value,
        level: &str,
        field: &str,
        change: impl FnOnce(&mut Value) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut draft = base.clone();
        change(&mut draft)?;
        self.write(&draft)?;
        let checked = self.invoke(CHECK, json!({}))?;
        for key in LEVELS {
            if key == level {
                let found = checked[key].as_array().is_some_and(|lines| {
                    lines
                        .iter()
                        .any(|line| line.as_str().is_some_and(|line| line.contains(field)))
                });
                self.assert(format!("{level} includes {field}"), found)?;
            } else {
                self.assert(
                    format!("{field} does not produce {key}"),
                    checked[key] == json!([]),
                )?;
            }
        }
        Ok(())
    }
}

fn array<'a>(value: &'a mut Value, pointer: &str) -> io::Result<&'a mut Vec<Value>> {
    value
        .pointer_mut(pointer)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| io::Error::other(format!("expected an array at {pointer}")))
}

fn object<'a>(value: &'a mut Value, pointer: &str) -> io::Result<&'a mut Map<String, Value>> {
    value
        .pointer_mut(pointer)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| io::Error::other(format!("expected an object at {pointer}")))
}

fn replace(value: &mut Value, pointer: &str, replacement: Value) -> io::Result<()> {
    *value
        .pointer_mut(pointer)
        .ok_or_else(|| io::Error::other(format!("missing fixture field {pointer}")))? = replacement;
    Ok(())
}

fn duplicate_first(value: &mut Value, pointer: &str) -> io::Result<()> {
    let rows = array(value, pointer)?;
    let first = rows
        .first()
        .cloned()
        .ok_or_else(|| io::Error::other(format!("missing fixture entry at {pointer}")))?;
    rows.push(first);
    Ok(())
}

fn digest_json(path: &Path, value: &Value) -> io::Result<Value> {
    fs::write(path, serde_json::to_vec(value)?)?;
    let digest = stamp(path).map_err(io::Error::other);
    let cleanup = fs::remove_file(path);
    let value = digest?;
    cleanup?;
    Ok(value["sha256"].clone())
}

#[derive(PartialEq, Eq)]
enum Entry {
    Link(PathBuf),
    Directory,
    File {
        modified: SystemTime,
        bytes: Vec<u8>,
    },
}

fn directory_entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| PathBuf::from(entry.file_name())))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

fn snapshot(dir: &Path) -> io::Result<Vec<(PathBuf, Entry)>> {
    fn visit(root: &Path, relative: &Path, entries: &mut Vec<(PathBuf, Entry)>) -> io::Result<()> {
        let full = root.join(relative);
        let metadata = fs::symlink_metadata(&full)?;
        let entry = if metadata.is_symlink() {
            Entry::Link(fs::read_link(&full)?)
        } else if metadata.is_dir() {
            Entry::Directory
        } else if metadata.is_file() {
            Entry::File {
                modified: metadata.modified()?,
                bytes: fs::read(&full)?,
            }
        } else {
            return Err(io::Error::other(format!(
                "unexpected file type at {}",
                full.display()
            )));
        };
        entries.push((relative.to_owned(), entry));
        if metadata.is_dir() {
            for child in directory_entries(&full)? {
                visit(root, &relative.join(child), entries)?;
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    visit(dir, Path::new(""), &mut entries)?;
    Ok(entries)
}

fn snapshot_value(entries: &[(PathBuf, Entry)]) -> Value {
    // Modification times are checked within each run. File bytes and entry types
    // remain available for comparison across separate runs.
    Value::Array(
        entries
            .iter()
            .map(|(path, entry)| match entry {
                Entry::Link(target) => json!([path, "link", target]),
                Entry::Directory => json!([path, "directory"]),
                Entry::File { bytes, .. } => json!([path, "file", base64(bytes)]),
            })
            .collect(),
    )
}

pub(super) fn observe_snapshot(
    world: &World,
    observations: &mut Observations,
    name: &str,
    root: &Path,
    entries: Value,
) {
    observations.push(json!({
        "afterCommands": world.commands.len(),
        "name": name,
        "value": {"root": root, "entries": entries},
    }));
}

pub(super) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(char::from(ALPHABET[usize::from(first >> 2)]));
        encoded.push(char::from(
            ALPHABET[usize::from((first & 3) << 4 | second >> 4)],
        ));
        if chunk.len() > 1 {
            encoded.push(char::from(
                ALPHABET[usize::from((second & 15) << 2 | third >> 6)],
            ));
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(char::from(ALPHABET[usize::from(third & 63)]));
        } else {
            encoded.push('=');
        }
    }
    encoded
}

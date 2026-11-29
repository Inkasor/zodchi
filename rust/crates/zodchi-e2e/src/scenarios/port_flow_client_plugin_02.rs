use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{copy_flow_files, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsString,
    fs::{self, File, FileTimes},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

const CATALOG: &str = "workflows/catalog.json";
const HOOKS: &str = "install/session-start-hooks.json";
const PLUGIN: &str = "marketplace/plugins/zodchi";
const BUILD_INFO: &str = "marketplace/plugins/zodchi/zodchi-build.json";
const CANONICAL_FLOW_SKILL: &str = "skills/zodchi-flow/SKILL.md";
const FLOW_SKILL: &str = "marketplace/plugins/zodchi/skills/zodchi-flow/SKILL.md";
const RUN_LIMIT: Option<Duration> = Some(Duration::from_secs(120));

fn path_arg(path: &Path) -> &str {
    path.to_str().expect("fixture paths are UTF-8")
}

fn text(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .ok_or_else(|| io::Error::other(format!("expected a string, got {value}")))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn owned_path(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let path = real_path(path)?;
    if !path.starts_with(root) {
        return Err(io::Error::other(format!(
            "fixture path is outside scratch: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn check(w: &mut World, label: impl Into<String>, passed: bool) -> io::Result<()> {
    w.assertion(label.into(), passed)
}

struct Reply {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Reply {
    fn json(&self) -> io::Result<Value> {
        Ok(serde_json::from_str(&self.out)?)
    }

    fn exit(&self, w: &mut World, code: i32, label: impl Into<String>) -> io::Result<()> {
        check(w, label, self.code == Some(code))
    }

    fn require_success(&self, operation: &str) -> io::Result<()> {
        if self.code == Some(0) {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "{operation} exited {:?}: {}",
                self.code,
                self.err.trim()
            )))
        }
    }
}

// Release commands need one-shot stdin, an absent roles override, or a replacement PATH.
// Those are separate from the standard FlowWorld environment.
struct ReleaseCall<'a> {
    cwd: &'a Path,
    home: &'a Path,
    path: Option<&'a std::ffi::OsStr>,
    remove_roles: bool,
    env: Vec<(&'a str, OsString)>,
}

impl<'a> ReleaseCall<'a> {
    fn new(cwd: &'a Path, home: &'a Path) -> Self {
        Self {
            cwd,
            home,
            path: None,
            remove_roles: false,
            env: Vec::new(),
        }
    }

    fn run(
        &self,
        w: &mut World,
        program: &Path,
        args: &[&str],
        input: Option<&[u8]>,
        limit: Option<Duration>,
    ) -> io::Result<Reply> {
        let index = w.commands.len();
        let mut record = json!({
            "program": program, "argv": args, "cwd": self.cwd,
            "code": null, "stdout": null, "stderr": null, "timedOut": false,
        });
        let result = (|| {
            let stdout = w.out.join(format!("{index}.stdout"));
            let stderr = w.out.join(format!("{index}.stderr"));
            let mut command = Command::new(program);
            command
                .args(args)
                .current_dir(self.cwd)
                .env("ZODCHI_HOME", self.home)
                .env("HOME", &w.home)
                .env("USERPROFILE", &w.home)
                .env_remove("OPENAI_API_KEY")
                .stdout(File::create(&stdout)?)
                .stderr(File::create(&stderr)?);
            if self.remove_roles {
                command.env_remove("ZODCHI_ROLES");
            }
            if let Some(path) = self.path {
                command.env("PATH", path);
            }
            command.envs(self.env.iter().map(|(key, value)| (*key, value)));
            if let Some(bytes) = input {
                record["inputBytes"] = json!(bytes);
                let file = w.dir.join(format!("{index}.stdin"));
                fs::write(&file, bytes)?;
                command.stdin(File::open(file)?);
            } else {
                command.stdin(Stdio::null());
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            let mut child = command.spawn()?;
            let status = if let Some(limit) = limit {
                let deadline = Instant::now() + limit;
                loop {
                    if let Some(status) = child.try_wait()? {
                        break status;
                    }
                    if Instant::now() >= deadline {
                        record["timedOut"] = json!(true);
                        child.kill()?;
                        break child.wait()?;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            } else {
                child.wait()?
            };
            let code = status.code();
            let stdout = fs::read(stdout)?;
            let stderr = fs::read(stderr)?;
            let out = String::from_utf8_lossy(&stdout).into_owned();
            let err = String::from_utf8_lossy(&stderr).into_owned();
            record["code"] = json!(code);
            record["stdout"] = json!(out);
            record["stderr"] = json!(err);
            record["stdoutBytes"] = json!(stdout);
            record["stderrBytes"] = json!(stderr);
            if code == Some(-1073741502) {
                return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
            }
            if record["timedOut"] == true {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
            }
            Ok(Reply { code, out, err })
        })();
        if let Err(error) = &result {
            record["error"] = json!(error.to_string());
        }
        w.commands.push(record);
        result
    }

    fn release(
        &self,
        w: &mut World,
        program: &Path,
        args: &[&str],
        limit: Option<Duration>,
    ) -> io::Result<Reply> {
        let mut argv = vec!["release"];
        argv.extend_from_slice(args);
        self.run(w, program, &argv, None, limit)
    }
}

struct Bundle {
    root: PathBuf,
    cli: String,
    version: String,
    archive: PathBuf,
    digest: String,
}

fn bundle(w: &mut World, exe: &Path, checkout: &Path) -> io::Result<Bundle> {
    let output = w.root.join("flow-release");
    let home = w.zhome.clone();
    let result = ReleaseCall::new(checkout, &home).release(
        w,
        exe,
        &["build", "--out", path_arg(&output), "--archive"],
        None,
    )?;
    result.require_success("build the release archive")?;
    let data = result.json()?;
    Ok(Bundle {
        root: text(&data["root"])?.into(),
        cli: text(&data["cli"])?.into(),
        version: text(&data["version"])?.into(),
        archive: text(&data["archive"])?.into(),
        digest: text(&data["sha256"])?.into(),
    })
}

pub fn flow_startup_release_note(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-startup-release-note",
        "flow-startup-release-note",
        |w, exe, obs| {
            let checkout = w.checkout()?;
            let home = w.root.join("notes-empty-home");
            let input =
                br#"{"hook_event_name":"SessionStart","source":"startup","cwd":"private-marker"}"#;
            let invoke = ReleaseCall::new(&checkout, &home);
            let direct = invoke.run(w, exe, &["release", "notes"], Some(input), None)?;
            direct.exit(w, 0, "notes command succeeds")?;
            let facts = direct.json()?;
            check(
                w,
                "unmanaged binary reports direct",
                facts["channel"] == "direct",
            )?;
            check(
                w,
                "public highlights are present",
                facts["highlights"]
                    .as_array()
                    .is_some_and(|highlights| !highlights.is_empty()),
            )?;
            let hook = invoke.run(w, exe, &["release", "notes", "--hook"], Some(input), None)?;
            hook.exit(w, 0, "hook command succeeds")?;
            let data = hook.json()?;
            let output = &data["hookSpecificOutput"];
            check(
                w,
                "hook event shape",
                output["hookEventName"] == "SessionStart",
            )?;
            let context = text(&output["additionalContext"])?;
            let cli_version = invoke.run(w, exe, &["--version"], None, None)?;
            cli_version.exit(w, 0, "the CLI reports its version")?;
            let version = text(&facts["version"])?;
            check(
                w,
                "startup identifies the running CLI version",
                cli_version.out.trim() == format!("zodchi {version}")
                    && (context.starts_with(&format!("Zodchi direct {version}."))
                        || context.starts_with(&format!("Zodchi direct {version} ("))),
            )?;
            for hint in [
                "Delegate work through Zodchi Flow",
                r#"zodchi flow guide --repo "<directory>""#,
                "As soon as you receive a run ID, run zodchi flow wait <run-id>",
                "zodchi flow list",
                "zodchi flow <workflow> --help",
                "candidate-acceptance",
                "candidate build",
                "release-acceptance",
                "deployed release",
            ] {
                check(
                    w,
                    format!("startup note includes {hint}"),
                    context.contains(hint),
                )?;
            }
            check(
                w,
                "context is short and private input stays private",
                context.encode_utf16().count() < 500
                    && !hook.out.contains("private-marker")
                    && !hook.out.contains(path_arg(&home)),
            )?;
            let exists = home.try_exists()?;
            observe(
                w,
                obs,
                "notes home",
                json!({"path": home, "exists": exists}),
            );
            check(w, "notes do not create a home", !exists)
        },
    )
}

// release install invokes these stand-ins as native Codex and Claude executables.
// Node loads the fixture before trying to interpret the plugin subcommand as a script.
const CLIENT_FIXTURE: &str = r#"
const fs = require('node:fs');
const path = require('node:path');
const client = path.basename(process.execPath).toLowerCase().startsWith('codex') ? 'codex' : 'claude';
const [plugin, operation, argument, source] = process.argv.slice(1);
if (path.basename(plugin) !== 'plugin') process.exit(2);
const dir = path.join(process.env.FAKE_CLIENT_HOME, client);
fs.mkdirSync(dir, { recursive: true });
const registration = path.join(dir, 'market');
if (operation === 'marketplace' && argument === 'add') {
    fs.writeFileSync(registration, source);
} else if (operation === 'marketplace' && argument === 'remove') {
    // The fixture starts with no registration.
} else if (operation === (client === 'codex' ? 'add' : 'install')) {
    if (argument !== 'zodchi@zodchi-local') process.exit(3);
    const market = fs.readFileSync(registration, 'utf8');
    const file = client === 'codex' ? '.agents/plugins/marketplace.json' : '.claude-plugin/marketplace.json';
    const entry = JSON.parse(fs.readFileSync(path.join(market, file), 'utf8')).plugins.find(item => item.name === 'zodchi');
    const payload = client === 'codex' ? entry.source.path : entry.source;
    fs.cpSync(path.resolve(market, payload), path.join(dir, 'installed'), { recursive: true });
} else {
    process.exit(4);
}
process.exit(0);
"#;

fn plugin_copy_matches(source: &Path, installed: &Path) -> io::Result<bool> {
    let source_entries = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
    let installed_entries = fs::read_dir(installed)?.collect::<io::Result<Vec<_>>>()?;
    if source_entries.len() != installed_entries.len() {
        return Ok(false);
    }
    for entry in source_entries {
        let target = installed.join(entry.file_name());
        let target_type = fs::symlink_metadata(&target)?.file_type();
        let matches = if entry.file_type()?.is_dir() {
            target_type.is_dir() && plugin_copy_matches(&entry.path(), &target)?
        } else {
            target_type.is_file() && fs::read(entry.path())? == fs::read(target)?
        };
        if !matches {
            return Ok(false);
        }
    }
    Ok(true)
}

fn client_install(
    w: &mut World,
    exe: &Path,
    checkout: &Path,
    obs: &mut Observations,
    hooks: &[u8],
    catalog: &Value,
) -> io::Result<()> {
    let fixture = w.root.join("plugin-client-fixture");
    let bin = fixture.join("bin");
    let home = fixture.join("home");
    fs::create_dir_all(&bin)?;
    let script = fixture.join("client.cjs");
    fs::write(&script, CLIENT_FIXTURE)?;
    let mut invoke = ReleaseCall::new(&fixture, &home);
    let node = Command::new("node")
        .args(["-p", "process.execPath"])
        .env_remove("NODE_OPTIONS")
        .current_dir(&fixture)
        .output()?;
    if node.status.code() == Some(-1073741502) {
        return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
    }
    if !node.status.success() {
        return Err(io::Error::other(format!(
            "cannot locate the Node executable for the fake clients: {}",
            String::from_utf8_lossy(&node.stderr)
        )));
    }
    let node_path = String::from_utf8(node.stdout).map_err(io::Error::other)?;
    let ext = env::consts::EXE_SUFFIX;
    for client in ["codex", "claude"] {
        fs::copy(node_path.trim(), bin.join(format!("{client}{ext}")))?;
    }
    let packed = bundle(w, exe, checkout)?;
    let inherited_path = env::var_os("PATH").unwrap_or_default();
    let search_path =
        env::join_paths(std::iter::once(bin.clone()).chain(env::split_paths(&inherited_path)))
            .map_err(io::Error::other)?;
    invoke.path = Some(&search_path);
    invoke.env = vec![
        ("FAKE_CLIENT_HOME", fixture.as_os_str().to_owned()),
        ("CODEX_HOME", fixture.join("codex-config").into_os_string()),
        (
            "CLAUDE_CONFIG_DIR",
            fixture.join("claude-config").into_os_string(),
        ),
        (
            "ZODCHI_CODEX_BIN",
            bin.join(format!("codex{ext}")).into_os_string(),
        ),
        (
            "NODE_OPTIONS",
            format!("--require \"{}\"", path_arg(&script).replace('\\', "/")).into(),
        ),
    ];
    let installed = invoke.release(
        w,
        exe,
        &[
            "install",
            "--archive",
            path_arg(&packed.archive),
            "--sha256",
            &packed.digest,
            "--clients",
            "codex,claude",
        ],
        None,
    )?;
    installed.exit(w, 0, "installation registers both isolated clients")?;
    let skill = fs::read(checkout.join(CANONICAL_FLOW_SKILL))?;
    let payload = packed.root.join(PLUGIN);
    for client in ["codex", "claude"] {
        let root = fixture.join(client).join("installed");
        check(
            w,
            format!("{client} installs the complete canonical Flow skill"),
            fs::read(root.join(CANONICAL_FLOW_SKILL))? == skill,
        )?;
        let installed_hooks = fs::read(root.join("hooks/hooks.json"))?;
        check(
            w,
            format!("{client} installs the source hook bytes"),
            installed_hooks == hooks,
        )?;
        let installed_catalog = read_json(&root.join("assets").join(CATALOG))?;
        observe(
            w,
            obs,
            "installed client payload",
            json!({
                "client": client, "hooks": installed_hooks, "catalog": installed_catalog,
            }),
        );
        check(
            w,
            format!("{client} installs the full public catalog from the release bundle"),
            &installed_catalog == catalog,
        )?;
        check(
            w,
            format!("{client} installs exactly the files and bytes from the bundled plugin"),
            plugin_copy_matches(&payload, &root)?,
        )?;
    }
    Ok(())
}

pub fn flow_client_plugin(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-client-plugin",
        "flow-client-plugin",
        |w, exe, obs| {
            let checkout = w.checkout()?;
            let home = w.zhome.clone();
            let output = w.root.join("shared-client-plugin");
            let invoke = ReleaseCall::new(&checkout, &home);
            let built =
                invoke.release(w, exe, &["marketplace", "--out", path_arg(&output)], None)?;
            built.require_success("build the marketplace")?;
            let built = built.json()?;
            let root = Path::new(text(&built["root"])?);
            let hooks = fs::read(checkout.join(HOOKS))?;
            let installed_hooks = fs::read(root.join("hooks/hooks.json"))?;
            check(
                w,
                "both registrations share the source hook bytes",
                installed_hooks == hooks,
            )?;
            let registered_hooks: Value = serde_json::from_slice(&installed_hooks)?;
            let hook = &registered_hooks["hooks"]["SessionStart"][0];
            check(
                w,
                "startup hook invokes the installed CLI",
                json!([
                    hook["matcher"],
                    hook["hooks"][0]["command"],
                    hook["hooks"][0]["timeout"]
                ]) == json!(["startup", "zodchi release notes --hook", 5]),
            )?;
            let portable = read_json(&root.join("plugin.json"))?;
            let codex = read_json(&root.join(".codex-plugin/plugin.json"))?;
            let claude = read_json(&root.join(".claude-plugin/plugin.json"))?;
            check(
                w,
                "the package has one identity",
                [&portable["name"], &codex["name"], &claude["name"]]
                    .iter()
                    .all(|name| **name == "zodchi"),
            )?;
            check(
                w,
                "claims the same version",
                [&portable["version"], &codex["version"], &claude["version"]]
                    .iter()
                    .all(|version| *version == &built["version"]),
            )?;
            check(
                w,
                "Codex reads the bundled skills",
                codex["skills"] == "./skills/",
            )?;
            observe(
                w,
                obs,
                "marketplace manifests",
                json!({
                    "portable": portable, "codex": codex, "claude": claude, "hooks": installed_hooks,
                }),
            );
            let catalog = read_json(&root.join("assets").join(CATALOG))?;
            let list = invoke.run(w, exe, &["flow", "list"], None, RUN_LIMIT)?;
            list.exit(w, 0, "the CLI lists the public catalog")?;
            check(
                w,
                "the marketplace publishes the full public catalog",
                catalog == list.json()?,
            )?;
            let entries = catalog["workflows"]
                .as_array()
                .ok_or_else(|| io::Error::other("catalog has no workflows array"))?;
            for entry in entries {
                let docs = text(&entry["docs"])?;
                let doc = docs.split('#').next().unwrap_or(docs);
                check(
                    w,
                    format!("{doc} is installed"),
                    fs::read(root.join(doc))? == fs::read(checkout.join(doc))?,
                )?;
            }
            check(
                w,
                "the shared plugin includes the public Flow guide verbatim",
                fs::read(root.join("docs/flow.md"))? == fs::read(checkout.join("docs/flow.md"))?,
            )?;
            let mut assets = fs::read_dir(root.join("assets/workflows"))?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            assets.sort();
            let workflow_source = root.join("workflows").try_exists()?;
            observe(
                w,
                obs,
                "marketplace workflow data",
                json!({
                    "assets": assets.iter().map(|name| name.to_string_lossy()).collect::<Vec<_>>(),
                    "workflowSourceExists": workflow_source,
                    "catalog": catalog,
                }),
            );
            check(
                w,
                "the catalog is data for the native workflows",
                assets == [OsString::from("catalog.json")],
            )?;
            check(
                w,
                "the clients use the engine instead of auto-loading its workflow source",
                !workflow_source,
            )?;

            let mut git = ReleaseCall::new(&checkout, &home);
            git.env.push(("GIT_OPTIONAL_LOCKS", "0".into()));
            let status = git.run(
                w,
                Path::new("git"),
                &["status", "--porcelain", "--untracked-files=normal"],
                None,
                None,
            )?;
            status.require_success("read source checkout status")?;
            let commit = if status.out.trim().is_empty() {
                let revision = git.run(w, Path::new("git"), &["rev-parse", "HEAD"], None, None)?;
                revision.require_success("read clean source checkout revision")?;
                Some(revision.out.trim().to_owned())
            } else {
                None
            };
            let metadata = read_json(&root.join("zodchi-build.json"))?;
            observe(w, obs, "marketplace build metadata", metadata.clone());
            check(
                w,
                "both clients receive the checked source revision when the tree is clean",
                metadata["sourceCommit"] == json!(commit),
            )?;
            let codex_market = read_json(&output.join(".agents/plugins/marketplace.json"))?;
            let claude_market = read_json(&output.join(".claude-plugin/marketplace.json"))?;
            check(
                w,
                "both local marketplaces point to the same installation payload",
                text(&codex_market["plugins"][0]["source"]["path"])?
                    == text(&claude_market["plugins"][0]["source"])?,
            )?;
            observe(
                w,
                obs,
                "local marketplace registrations",
                json!([codex_market, claude_market]),
            );

            let drift_source = w.root.join("catalog-drift-source");
            fs::create_dir_all(drift_source.join("workflows"))?;
            for file in ["package.json", "LICENSE", "models.json", "roles"] {
                copy_flow_files(&checkout.join(file), &drift_source.join(file))?;
            }
            let mut drift = read_json(&checkout.join(CATALOG))?;
            let purpose = format!(
                "{} Fixture source drift.",
                text(&drift["workflows"][0]["purpose"])?
            );
            drift["workflows"][0]["purpose"] = json!(purpose);
            fs::write(drift_source.join(CATALOG), serde_json::to_vec(&drift)?)?;
            let drift_call = ReleaseCall::new(&drift_source, &home);
            for command in ["marketplace", "build"] {
                let drift_output = w.root.join(format!("catalog-drift-{command}"));
                let refused = drift_call.release(
                    w,
                    exe,
                    &[command, "--out", path_arg(&drift_output)],
                    RUN_LIMIT,
                )?;
                let exists = drift_output.try_exists()?;
                observe(
                    w,
                    obs,
                    "catalog drift output",
                    json!({"operation": command, "path": drift_output, "exists": exists}),
                );
                check(
                    w,
                    format!("release {command} leaves no output after source drift"),
                    refused.code == Some(1) && !exists,
                )?;
                check(
                    w,
                    format!("release {command} identifies the catalog mismatch"),
                    refused
                        .err
                        .contains("The CLI and marketplace contain different workflow catalogs."),
                )?;
            }
            client_install(w, exe, &checkout, obs, &hooks, &catalog)?;
            for skill in built["skills"]
                .as_array()
                .ok_or_else(|| io::Error::other("marketplace has no skills array"))?
            {
                let name = text(skill)?;
                let file = format!("skills/{name}/SKILL.md");
                check(
                    w,
                    format!("{name} is packaged from the common source"),
                    fs::read(root.join(&file))? == fs::read(checkout.join(&file))?,
                )?;
            }
            Ok(())
        },
    )
}

// The harness crate has no direct compression or cryptography dependency.
// Use independent standard-library byte operations, with Rust owning the fixture files and assertions.
const BYTE_TOOL: &str = r#"
import base64
import gzip
import hashlib
import pathlib
import shutil
import sys

op, *paths = sys.argv[1:]
if op == 'sha256':
    for path in paths:
        print(hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest())
elif op == 'base64':
    sys.stdout.buffer.write(base64.b64encode(pathlib.Path(paths[0]).read_bytes()))
elif op == 'gunzip':
    with gzip.open(paths[0], 'rb') as source, open(paths[1], 'wb') as destination:
        shutil.copyfileobj(source, destination)
elif op == 'gzip':
    with open(paths[0], 'rb') as source, open(paths[1], 'wb') as archive:
        with gzip.GzipFile(fileobj=archive, filename='', mode='wb', compresslevel=6, mtime=0) as destination:
            shutil.copyfileobj(source, destination)
else:
    raise ValueError(op)
"#;

fn byte_tool(cwd: &Path, operation: &str, paths: &[PathBuf]) -> io::Result<String> {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = Command::new(python)
        .args(["-I", "-B", "-c", BYTE_TOOL, operation])
        .args(paths)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("start {python} for {operation}: {error}"),
            )
        })?;
    if output.status.code() == Some(-1073741502) {
        return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
    }
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{python} {operation} exited {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

fn digest(cwd: &Path, file: &Path) -> io::Result<String> {
    Ok(byte_tool(cwd, "sha256", &[file.to_owned()])?
        .trim()
        .to_owned())
}

fn expected_skill_print(version: &str, contents: &[u8]) -> io::Result<String> {
    let skill = std::str::from_utf8(contents)
        .map_err(io::Error::other)?
        .replace("\r\n", "\n");
    let body = skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(skill.as_str(), |(_, body)| body)
        .trim();
    let hints = "`zodchi flow list` and `zodchi flow <workflow> --help` are the source of truth.";
    Ok(format!("# Zodchi {version}\n\n{body}\n\n{hints}\n"))
}

pub fn flow_release_bundle(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-release-bundle",
        "flow-release-bundle",
        |w, exe, obs| {
            let checkout = w.checkout()?;
            let packed = bundle(w, exe, &checkout)?;
            let scratch = w.root.clone();
            let root = scratch.as_path();
            let portable = packed.root.join(&packed.cli);
            let plugin = packed.root.join(PLUGIN);
            let mut receipt = read_json(&packed.root.join("release.json"))?;
            let codex = read_json(&plugin.join(".codex-plugin/plugin.json"))?;
            let claude = read_json(&plugin.join(".claude-plugin/plugin.json"))?;
            check(
                w,
                "the CLI builder required the same version used by both client manifests",
                [&codex["version"], &claude["version"], &receipt["version"]]
                    .iter()
                    .all(|version| version.as_str() == Some(packed.version.as_str())),
            )?;
            let hashes = receipt["sha256"]
                .as_object()
                .ok_or_else(|| io::Error::other("bundle has no file digests"))?;
            let mut paths: Vec<_> = hashes.keys().map(|file| packed.root.join(file)).collect();
            paths.push(exe.to_owned());
            let actual = byte_tool(root, "sha256", &paths)?;
            let actual: Vec<_> = actual.lines().collect();
            let (&source_digest, file_digests) = actual
                .split_last()
                .ok_or_else(|| io::Error::other("missing computed SHA-256 digests"))?;
            let cli_digest = text(&receipt["sha256"][packed.cli.as_str()])?;
            observe(
                w,
                obs,
                "bundle manifest and file digests",
                json!({
                    "manifest": receipt, "fileDigests": hashes.keys().zip(file_digests.iter()).collect::<std::collections::BTreeMap<_, _>>(),
                    "executableDigest": source_digest,
                }),
            );
            check(
                w,
                "the bundle records the digest of its CLI and each bundled file",
                !cli_digest.is_empty()
                    && file_digests.len() == hashes.len()
                    && hashes
                        .values()
                        .zip(file_digests)
                        .all(|(expected, &actual)| expected.as_str() == Some(actual)),
            )?;
            check(
                w,
                "the bundle contains the running executable",
                cli_digest == source_digest,
            )?;

            let home = root.join("empty-bundle-home");
            let mut invoke = ReleaseCall::new(root, &home);
            invoke.remove_roles = true;
            let explicit_output = root.join("explicit-source-bundle");
            let explicit = invoke.release(
                w,
                exe,
                &[
                    "build",
                    "--source",
                    path_arg(&checkout),
                    "--out",
                    path_arg(&explicit_output),
                ],
                RUN_LIMIT,
            )?;
            explicit.exit(
                w,
                0,
                "the executable from the source checkout can build with --source",
            )?;
            check(
                w,
                "the explicit-source bundle also contains the running executable",
                fs::read(explicit_output.join(&packed.cli))? == fs::read(exe)?,
            )?;
            let roles = invoke.run(w, &portable, &["roles"], None, None)?;
            roles.require_success("list bundled roles")?;
            check(
                w,
                "the bundled executable finds its own roles using an empty home",
                roles.out.contains("flow-work") && roles.out.contains("code-review"),
            )?;

            let bad_digest = "0".repeat(64);
            let mut install_args = [
                "install",
                "--archive",
                path_arg(&packed.archive),
                "--sha256",
                &bad_digest,
            ];
            let rejected = invoke.release(w, exe, &install_args, None)?;
            rejected.exit(w, 1, "a rejected archive returns an error")?;
            let home_exists = home.try_exists()?;
            observe(
                w,
                obs,
                "home after rejected digest",
                json!({"path": home, "exists": home_exists}),
            );
            check(
                w,
                "a bad digest leaves the install home untouched",
                rejected.err.contains("digest") && !home_exists,
            )?;
            invoke.path = Some(root.as_os_str());
            install_args[4] = &packed.digest;
            let installed = invoke.release(w, exe, &install_args, None)?;
            installed.exit(w, 0, "the archive installs without Node or Cargo on PATH")?;
            let installed = installed.json()?;
            let launcher = Path::new(text(&installed["launcher"])?);
            let version = text(&installed["version"])?;
            let installed_root = Path::new(text(&installed["root"])?);
            check(
                w,
                "the installed release has an immutable version directory",
                version == packed.version
                    && installed_root.file_name() == Some(std::ffi::OsStr::new(&packed.version)),
            )?;
            let other_notes = invoke.release(w, exe, &["notes"], None)?;
            other_notes.require_success("read direct release notes")?;
            check(
                w,
                "another executable does not claim the selected stable build",
                other_notes.json()?["channel"] == "direct",
            )?;
            let stable_notes = invoke.release(w, launcher, &["notes"], None)?;
            stable_notes.require_success("read stable release notes")?;
            let stable_notes = stable_notes.json()?;
            check(
                w,
                "selected stable child identifies itself",
                stable_notes["channel"] == "stable" && stable_notes["version"] == version,
            )?;
            let launched_version = invoke.run(w, launcher, &["--version"], None, None)?;
            launched_version.require_success("read installed version")?;
            check(
                w,
                "the launcher starts the verified native binary",
                launched_version.out.trim() == format!("zodchi {version}"),
            )?;
            let listed = invoke.run(w, launcher, &["flow", "list"], None, None)?;
            listed.require_success("list installed workflow catalog")?;
            let mut catalog = listed.json()?;
            let packaged_catalog = read_json(&plugin.join("assets").join(CATALOG))?;
            observe(w, obs, "bundled workflow catalog", packaged_catalog.clone());
            check(
                w,
                "the installed CLI lists the full packaged catalog",
                catalog == packaged_catalog,
            )?;
            let workflows = catalog["workflows"]
                .as_array_mut()
                .ok_or_else(|| io::Error::other("catalog has no workflows array"))?;
            let package = workflows
                .iter()
                .find(|entry| entry["name"] == "code-package")
                .ok_or_else(|| io::Error::other("bundle has no code-package catalog entry"))?;
            let help = invoke.run(
                w,
                launcher,
                &["flow", "code-package", "--help"],
                None,
                RUN_LIMIT,
            )?;
            help.exit(w, 0, "the installed CLI serves the public package help")?;
            check(
                w,
                "the installed package help matches the packaged workflow entry",
                &help.json()? == package,
            )?;
            for workflow in workflows {
                workflow
                    .as_object_mut()
                    .ok_or_else(|| io::Error::other("workflow entry is not an object"))?
                    .remove("stages");
            }
            check(
                w,
                "the installed catalog matches the source after removing workflow stages",
                catalog == read_json(&checkout.join(CATALOG))?,
            )?;
            let installed_roles = invoke.run(w, launcher, &["roles"], None, None)?;
            installed_roles.require_success("list installed roles")?;
            check(
                w,
                "installed roles travel with the executable",
                installed_roles.out.contains("code-review"),
            )?;

            let installed_skill = owned_path(root, &installed_root.join(FLOW_SKILL))?;
            check(
                w,
                "the archive installs the complete canonical Flow skill",
                fs::read(&installed_skill)? == fs::read(checkout.join(CANONICAL_FLOW_SKILL))?,
            )?;
            let installed_receipt = owned_path(root, &installed_root.join("release.json"))?;
            let modified_skill = format!(
                "{}\nInstalled fixture instructions.\n",
                fs::read_to_string(&installed_skill)?
            )
            .replace("\r\n", "\n")
            .replace('\n', "\r\n");
            let bytes = modified_skill.as_bytes();
            fs::write(&installed_skill, bytes)?;
            receipt["sha256"][FLOW_SKILL] = json!(digest(root, &installed_skill)?);
            fs::write(installed_receipt, serde_json::to_vec(&receipt)?)?;

            let printed = invoke.release(w, launcher, &["skill", "--print"], RUN_LIMIT)?;
            printed.exit(w, 0, "the installed release prints its fixture skill")?;
            let print_label = "print includes the heading, that release's skill body without front matter, and the CLI hints";
            check(
                w,
                print_label,
                printed.out.replace("\r\n", "\n") == expected_skill_print(version, bytes)?,
            )?;
            let printed = invoke.release(w, &portable, &["skill", "--print"], RUN_LIMIT)?;
            printed.exit(w, 0, "the portable executable prints its own skill even with an installed release in ZODCHI_HOME")?;
            check(
                w,
                print_label,
                printed.out.replace("\r\n", "\n")
                    == expected_skill_print(version, &fs::read(packed.root.join(FLOW_SKILL))?)?,
            )?;

            let skills_dir = "other agent skills";
            fs::create_dir(root.join(skills_dir))?;
            let exported_file = root.join(skills_dir).join("zodchi-flow/SKILL.md");
            let exported =
                invoke.release(w, launcher, &["skill", "--into", skills_dir], RUN_LIMIT)?;
            let exported_data = exported.json()?;
            check(
                w,
                "export reports the installed version",
                exported.code == Some(0) && exported_data["version"] == version,
            )?;
            let exported = exported_data;
            let reported = real_path(&root.join(text(&exported["skill"])?))?;
            let expected = real_path(&exported_file)?;
            let same_destination = if cfg!(windows) {
                path_arg(&reported).to_lowercase() == path_arg(&expected).to_lowercase()
            } else {
                reported == expected
            };
            check(w, "export reports the destination file", same_destination)?;
            let exported_bytes = fs::read(&exported_file)?;
            observe(
                w,
                obs,
                "exported skill",
                json!({"path": exported_file, "bytes": exported_bytes}),
            );
            check(
                w,
                "export copies the installed bytes including front matter",
                exported_bytes == bytes,
            )?;
            let time = UNIX_EPOCH + Duration::from_secs(946_684_800);
            File::options()
                .write(true)
                .open(&exported_file)?
                .set_times(FileTimes::new().set_accessed(time).set_modified(time))?;
            let mtime = fs::metadata(&exported_file)?.modified()?;
            let repeated =
                invoke.release(w, launcher, &["skill", "--into", skills_dir], RUN_LIMIT)?;
            let unchanged = fs::metadata(&exported_file)?.modified()? == mtime;
            observe(w, obs, "repeated export preserves mtime", json!(unchanged));
            check(
                w,
                "an identical skill returns the same receipt without rewriting the file",
                repeated.code == Some(0) && repeated.json()? == exported && unchanged,
            )?;

            fs::write(&exported_file, "Custom instructions.\n")?;
            let refused =
                invoke.release(w, launcher, &["skill", "--into", skills_dir], RUN_LIMIT)?;
            let edited = fs::read_to_string(&exported_file)?;
            observe(w, obs, "skill after refusal", json!(edited));
            check(
                w,
                "an edited skill is left intact",
                refused.code == Some(1) && edited == "Custom instructions.\n",
            )?;
            check(
                w,
                "the refusal names the conflicting file",
                refused.err.contains(text(&exported["skill"])?),
            )?;
            let forced = invoke.release(
                w,
                launcher,
                &["skill", "--into", skills_dir, "--force"],
                RUN_LIMIT,
            )?;
            check(
                w,
                "force exports to the same destination",
                forced.code == Some(0) && forced.json()? == exported,
            )?;
            let forced_bytes = fs::read(&exported_file)?;
            observe(w, obs, "skill after forced export", json!(forced_bytes));
            check(
                w,
                "force replaces the edited skill with the installed bytes",
                forced_bytes == bytes,
            )?;
            let missing_dir = root.join("missing skills directory");
            let missing = invoke.release(
                w,
                launcher,
                &["skill", "--into", path_arg(&missing_dir)],
                RUN_LIMIT,
            )?;
            let exists = missing_dir.try_exists()?;
            observe(
                w,
                obs,
                "missing skills directory",
                json!({"path": missing_dir, "exists": exists}),
            );
            check(
                w,
                "export requires an existing skills directory",
                missing.code == Some(1) && !exists,
            )?;
            let usage = "zodchi release skill --print | --into <skills-dir> [--force]";
            for args in [
                &["--print", "--into", skills_dir][..],
                &["--print", "--force"][..],
                &["--into"][..],
            ] {
                let mut argv = vec!["skill"];
                argv.extend_from_slice(args);
                let invalid = invoke.release(w, launcher, &argv, RUN_LIMIT)?;
                check(
                    w,
                    format!("wrong call lists the skill usage ({})", args.join(" ")),
                    invalid.code == Some(1) && invalid.err.contains(usage),
                )?;
            }
            let help = invoke.release(w, launcher, &["--help"], RUN_LIMIT)?;
            check(
                w,
                "release help lists both skill export modes",
                format!("{}{}", help.out, help.err).contains(usage),
            )
        },
    )
}

struct DevFixture<'a> {
    flow: &'a FlowWorld,
    packed: &'a Bundle,
    location: &'a Path,
}

impl DevFixture<'_> {
    fn invoke(&self, w: &mut World, program: &Path, args: &[&str]) -> io::Result<Reply> {
        let argv: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let (code, out, err) =
            w.command_with_env(program, &argv, &self.flow.repo, &[("ZODCHI_AGENT", "0")])?;
        Ok(Reply {
            code: Some(code),
            out,
            err,
        })
    }

    fn release_dev(
        &self,
        w: &mut World,
        exe: &Path,
        archive: &Path,
        sha256: &str,
    ) -> io::Result<Reply> {
        self.invoke(
            w,
            exe,
            &[
                "release",
                "dev",
                "--archive",
                path_arg(archive),
                "--sha256",
                sha256,
            ],
        )
    }

    fn activate(
        &self,
        w: &mut World,
        exe: &Path,
        commit: &str,
        archive: &Path,
        sha256: &str,
    ) -> io::Result<Value> {
        let result = self.release_dev(w, exe, archive, sha256)?;
        let short: String = commit.chars().take(7).collect();
        result.exit(w, 0, format!("activate DEV build {short}"))?;
        result.json()
    }

    fn archive_for(&self, commit: &str, cli: &[u8]) -> io::Result<(PathBuf, String)> {
        let decoded = self.location.join("packed.json");
        byte_tool(
            self.location,
            "gunzip",
            &[self.packed.archive.clone(), decoded.clone()],
        )?;
        let mut payload = read_json(&decoded)?;
        let metadata_file = self.location.join("zodchi-build.json");
        fs::write(
            &metadata_file,
            serde_json::to_vec(&json!({"sourceCommit": commit}))?,
        )?;
        let binary_file = self.location.join("fixture-cli.bin");
        fs::write(&binary_file, cli)?;
        for (entry, file) in [
            (BUILD_INFO, metadata_file),
            (self.packed.cli.as_str(), binary_file),
        ] {
            payload["manifest"]["sha256"][entry] = json!(digest(self.location, &file)?);
            payload["files"][entry] = json!(byte_tool(self.location, "base64", &[file])?);
        }
        let edited = self.location.join("edited.json");
        serde_json::to_writer(File::create(&edited)?, &payload)?;
        let archive = self.location.join(format!("{commit}.json.gz"));
        byte_tool(self.location, "gzip", &[edited, archive.clone()])?;
        let sha256 = digest(self.location, &archive)?;
        Ok((archive, sha256))
    }

    fn fixture_cli(&self, w: &mut World, revision: &str) -> io::Result<Vec<u8>> {
        let mut cli = fs::read(self.packed.root.join(&self.packed.cli))?;
        let prefix = b"\0ZODCHI_BUILD_COMMIT=";
        let record = cli
            .windows(prefix.len())
            .position(|window| window == prefix)
            .and_then(|start| {
                let end = cli[start + prefix.len()..]
                    .iter()
                    .position(|&byte| byte == 0)?;
                (end > 0).then_some(start..start + prefix.len() + end + 1)
            });
        check(w, "the CLI contains its build record", record.is_some())?;
        let record = record.expect("asserted a build record exists");
        let old_stamp = cli[record.clone()].to_vec();
        let mut stamp = prefix.to_vec();
        stamp.extend_from_slice(revision.as_bytes());
        stamp.push(0);
        let dirty = revision.ends_with("-dirty");
        if !dirty {
            check(
                w,
                "the fixture revision fits the embedded build record",
                stamp.len() <= old_stamp.len(),
            )?;
        }
        let mut start = record.start;
        loop {
            let end = start + old_stamp.len();
            cli[start..end].fill(0);
            if !dirty {
                cli[start..start + stamp.len()].copy_from_slice(&stamp);
            }
            let Some(offset) = cli[end..]
                .windows(old_stamp.len())
                .position(|window| window == old_stamp.as_slice())
            else {
                break;
            };
            start = end + offset;
        }
        if dirty {
            // The validator reads this binary without launching it. Its longer stamp goes at EOF.
            cli.extend_from_slice(&stamp);
        }
        #[cfg(target_os = "macos")]
        if !dirty {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let file = self.location.join(format!("fixture-{revision}"));
            let output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o755)
                .open(&file)?;
            output.set_permissions(fs::Permissions::from_mode(0o755))?;
            drop(output);
            fs::write(&file, cli)?;
            let home = w.zhome.clone();
            let signed = ReleaseCall::new(self.location, &home).run(
                w,
                Path::new("codesign"),
                &["--force", "--sign", "-", path_arg(&file)],
                None,
                None,
            )?;
            signed.require_success("ad hoc sign the modified fixture executable")?;
            return fs::read(file);
        }
        Ok(cli)
    }
}

pub fn flow_dev_revision(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-dev-revision",
        "dev-revision",
        |w, exe, obs| {
            let flow = FlowWorld::create(w)?;
            let checkout = w.checkout()?;
            let location = w.root.join("dev-package");
            fs::create_dir(&location)?;
            let packed = bundle(w, exe, &checkout)?;
            let fixture = DevFixture {
                flow: &flow,
                packed: &packed,
                location: &location,
            };
            let metadata = read_json(&packed.root.join(BUILD_INFO))?;
            let source_commit = metadata["sourceCommit"].as_str();
            let first_commit = source_commit.map_or_else(|| "a".repeat(40), str::to_owned);
            let second_commit = if first_commit.starts_with('b') {
                "c"
            } else {
                "b"
            }
            .repeat(first_commit.len());
            let bin = w.zhome.join("bin");
            let ext = env::consts::EXE_SUFFIX;
            let launcher_name = format!("zodchi{ext}");
            let backup_name = format!("zodchi-before-dev{ext}");
            fs::create_dir(&bin)?;
            fs::write(bin.join(&launcher_name), "previous local executable")?;

            let (archive, sha256) = if source_commit.is_some() {
                (packed.archive.clone(), packed.digest.clone())
            } else {
                let cli = fixture.fixture_cli(w, &first_commit)?;
                fixture.archive_for(&first_commit, &cli)?
            };
            let first = fixture.activate(w, exe, &first_commit, &archive, &sha256)?;
            let launcher = Path::new(text(&first["launcher"])?);
            let first_cli = owned_path(&w.root, Path::new(text(&first["cli"])?))?;
            let backup = fs::read_to_string(bin.join(&backup_name))?;
            observe(
                w,
                obs,
                "saved launcher",
                json!({"name": backup_name, "contents": backup}),
            );
            check(
                w,
                "the previous launcher is saved",
                backup == "previous local executable",
            )?;

            let wrong_output = location.join("wrong-source-bundle");
            let wrong_build = fixture.invoke(
                w,
                launcher,
                &[
                    "release",
                    "build",
                    "--source",
                    path_arg(&flow.repo),
                    "--out",
                    path_arg(&wrong_output),
                    "--archive",
                ],
            )?;
            let exists = wrong_output.try_exists()?;
            observe(
                w,
                obs,
                "wrong source build output",
                json!({"path": wrong_output, "exists": exists}),
            );
            check(
                w,
                "a launcher from a different revision cannot package the source checkout",
                wrong_build.code == Some(1) && !exists,
            )?;
            check(
                w,
                "the refusal names the executable and checkout commits",
                wrong_build.err.contains(&first_commit) && wrong_build.err.contains(&flow.base),
            )?;
            let fresh_cli = flow
                .repo
                .join("rust")
                .join("target")
                .join("release")
                .join(&launcher_name);
            check(
                w,
                "the refusal gives the command to run with the source checkout's executable",
                wrong_build.err.contains(path_arg(&fresh_cli))
                    && wrong_build.err.contains("release build"),
            )?;

            let (archive, sha256) = fixture.archive_for(&flow.base, &fs::read(&first_cli)?)?;
            let mislabeled = fixture.release_dev(w, exe, &archive, &sha256)?;
            mislabeled.exit(
                w,
                1,
                "a correct digest cannot make a mislabeled DEV executable installable",
            )?;
            check(
                w,
                "the refusal names the executable and archive commits",
                mislabeled.err.contains(&first_commit) && mislabeled.err.contains(&flow.base),
            )?;
            let mislabeled_build = w.zhome.join("dev-builds").join(&flow.base);
            let exists = mislabeled_build.try_exists()?;
            observe(
                w,
                obs,
                "mislabeled DEV build",
                json!({"path": mislabeled_build, "exists": exists}),
            );
            check(w, "a mislabeled archive leaves no build directory", !exists)?;
            let dirty_revision = format!("{}-dirty", flow.base);
            let dirty_cli = fixture.fixture_cli(w, &dirty_revision)?;
            let (archive, sha256) = fixture.archive_for(&flow.base, &dirty_cli)?;
            let dirty = fixture.release_dev(w, exe, &archive, &sha256)?;
            let exists = mislabeled_build.try_exists()?;
            observe(
                w,
                obs,
                "dirty DEV build",
                json!({"path": mislabeled_build, "exists": exists}),
            );
            check(
                w,
                "a dirty CLI cannot install under its clean commit",
                dirty.code == Some(1) && !exists,
            )?;
            check(
                w,
                "the refusal names the clean archive commit and the dirty executable revision",
                dirty
                    .err
                    .contains(&format!("sourceCommit is {}.", flow.base))
                    && dirty.err.contains(&dirty_revision),
            )?;
            let current = fixture.invoke(w, launcher, &["release", "current"])?;
            check(
                w,
                "a mislabeled archive leaves the selected build in place",
                current.code == Some(0) && current.json()?["sourceCommit"] == first_commit,
            )?;

            flow.answer(
                "write",
                &FlowWorld::patch(
                    vec![flow.modify_from("src/math.mjs", STUB, FIXED)?],
                    "clamp keeps x in range",
                ),
            )?;
            flow.answer("review 1", &FlowWorld::review("approved", vec![]))?;
            let args = w.dir.join("args.json");
            flow.args(&args, &json!({}))?;
            let run_start = fixture.invoke(
                w,
                launcher,
                &["flow", "code-package", "--args", path_arg(&args)],
            )?;
            run_start.exit(w, 0, "a new run starts through the local DEV launcher")?;
            let run_data = run_start.json()?;
            let id = text(&run_data["runId"])?;
            let journal = read_json(&w.zhome.join("flows").join(id).join("run.json"))?;
            observe(
                w,
                obs,
                "run's pinned build",
                json!({"runId": id, "buildCommit": journal["buildCommit"]}),
            );
            check(
                w,
                "the run records the source revision of its own binary",
                journal["buildCommit"] == first_commit,
            )?;

            let cli = fixture.fixture_cli(w, &second_commit)?;
            let (archive, sha256) = fixture.archive_for(&second_commit, &cli)?;
            let second = fixture.activate(w, exe, &second_commit, &archive, &sha256)?;
            check(
                w,
                "switching the DEV selection keeps the same launcher",
                second["launcher"] == first["launcher"],
            )?;
            let selected = Path::new(text(&second["launcher"])?);
            let notes = fixture.invoke(w, selected, &["release", "notes"])?;
            let notes = notes.json()?;
            check(
                w,
                "notes identify the selected DEV child",
                notes["channel"] == "dev" && notes["sourceCommit"] == second_commit,
            )?;
            let version = text(&notes["version"])?;
            let hook = fixture.invoke(w, selected, &["release", "notes", "--hook"])?;
            hook.exit(w, 0, "the selected DEV build returns a startup note")?;
            let hook = hook.json()?;
            check(
                w,
                "the startup note identifies the selected DEV version and build",
                text(&hook["hookSpecificOutput"]["additionalContext"])?
                    .starts_with(&format!("Zodchi dev {version} ({}).", &second_commit[..7])),
            )?;
            let current = fixture.invoke(w, selected, &["release", "current"])?;
            let current = current.json()?;
            check(
                w,
                "new calls select the second build",
                current["channel"] == "dev" && current["sourceCommit"] == second_commit,
            )?;

            let unavailable = PathBuf::from(format!("{}.unavailable", path_arg(&first_cli)));
            fs::rename(&first_cli, &unavailable)?;
            let resume_args = ["flow", "code-package", "--resume", id];
            let missing = (|| {
                let missing = fixture.invoke(w, selected, &resume_args)?;
                missing.exit(w, 1, "resume requires the original binary")?;
                check(
                    w,
                    "the error identifies the missing pinned build",
                    missing.err.contains(&first_commit),
                )
            })();
            let restored = fs::rename(&unavailable, &first_cli);
            if let (Err(failure), Err(restore_error)) = (&missing, &restored) {
                return Err(io::Error::other(format!(
                    "{failure}; cannot restore the pinned executable: {restore_error}"
                )));
            }
            missing?;
            restored?;
            let resumed = fixture.invoke(w, selected, &resume_args)?;
            let data = resumed.json()?;
            check(
                w,
                "resume uses the original run after switching",
                resumed.code == Some(0) && data["runId"] == id && data["verdict"] == "approved",
            )?;
            let steps = flow.steps()?;
            observe(w, obs, "model steps after resume", json!(steps));
            check(
                w,
                "resume submitted no new model calls",
                steps == ["write", "review 1"],
            )
        },
    )
}

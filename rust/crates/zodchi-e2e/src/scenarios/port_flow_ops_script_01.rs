use super::{observe, record_flow, Observations};
use crate::harness::World;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

const READY: &str = "flow-ops-script";
const REFUSAL: &str = "flow-ops-script-refusal";
const RESUME: &str = "flow-ops-script-resume";
const SKIP_ELEVATED: &str =
    "Windows test process is elevated; the dry run requires an unprivileged token";

pub fn flow_ops_script(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_case(bin, out, scratch, READY, check_snapshots)
}

pub fn flow_ops_script_refusal(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_case(bin, out, scratch, REFUSAL, check_refusals)
}

pub fn flow_ops_script_resume(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_case(bin, out, scratch, RESUME, check_resume)
}

fn run_case(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    run: impl FnOnce(&mut World, &Path, &mut Observations, &Fixture) -> io::Result<()>,
) -> io::Result<()> {
    let elevation = if id == REFUSAL {
        Ok(false)
    } else {
        elevated_windows()
    };
    if matches!(&elevation, Ok(true)) {
        let root = scratch.map(crate::harness::real_path).transpose()?;
        fs::create_dir_all(out)?;
        return write_json(
            &out.join(format!("{id}.json")),
            &json!({
                "scenario": id, "root": root,
                "commands": [], "assertions": [], "observations": [],
                "verdict": "skip", "skip": SKIP_ELEVATED,
            }),
        );
    }
    let fixture_name = if cfg!(target_os = "macos") {
        format!("{id}-unsupported")
    } else {
        id.to_owned()
    };
    record_flow(
        bin,
        out,
        scratch,
        id,
        &fixture_name,
        |w, exe, observations| {
            elevation?;
            if cfg!(target_os = "macos") {
                return check_macos(w, exe, observations);
            }
            let fixture = Fixture::create(w)?;
            run(w, exe, observations, &fixture)
        },
    )
}

struct Fixture {
    script: PathBuf,
    companion: PathBuf,
    tmp: PathBuf,
    args: PathBuf,
    python: &'static str,
    bash: PathBuf,
    path: String,
    #[cfg(target_os = "linux")]
    host_path: String,
}

impl Fixture {
    fn create(w: &World) -> io::Result<Self> {
        let python = find_python()?;
        let bash = fake_bash(&w.root)?;
        let host_path = env::var("PATH").map_err(io::Error::other)?;
        let path = prepend_path(&[&w.root], &host_path);
        let tmp = w.dir.join("snapshots with spaces");
        fs::create_dir(&tmp)?;
        let companion = w.dir.join("payload with spaces.txt");
        fs::write(&companion, "expected payload\n")?;
        let fixture = Self {
            script: w.dir.join("script with spaces.py"),
            companion,
            tmp,
            args: w.dir.join("args.json"),
            python,
            bash,
            path,
            #[cfg(target_os = "linux")]
            host_path,
        };
        write_json(&fixture.args, &fixture.args_value())?;
        Ok(fixture)
    }

    fn args_value(&self) -> Value {
        json!({
            "script": self.script, "tmp": self.tmp, "files": [&self.companion],
            "check": [self.python, "{copy}", "--check"],
            "sudo": ["sudo", self.python, "{script}", "--apply"], "fixes": 0,
        })
    }

    fn invoke(
        &self,
        w: &mut World,
        exe: &Path,
        args: &[&str],
        overrides: &[(&str, &str)],
    ) -> io::Result<Reply> {
        let bash = self.bash.to_string_lossy();
        let mut settings = vec![("ZODCHI_BASH", bash.as_ref()), ("PATH", self.path.as_str())];
        settings.extend_from_slice(overrides);
        invoke(w, exe, args, &settings)
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        observations: &mut Observations,
        label: &str,
        extra: &[&str],
        overrides: &[(&str, &str)],
    ) -> io::Result<Reply> {
        observe_inputs(w, observations, label, &self.args)?;
        let args_path = self.args.to_string_lossy();
        let mut args = vec!["ops-script", "--args", args_path.as_ref()];
        args.extend_from_slice(extra);
        self.invoke(w, exe, &args, overrides)
    }
}

fn prepend_path(dirs: &[&Path], rest: &str) -> String {
    let delimiter = if cfg!(windows) { ';' } else { ':' };
    let mut path = String::new();
    for dir in dirs {
        path.push_str(&dir.to_string_lossy());
        path.push(delimiter);
    }
    path.push_str(rest);
    path
}

fn helper_command(program: &str) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.stdin(std::process::Stdio::null());
    command
}

fn check_startup(program: &str, output: &Output) -> io::Result<()> {
    if output.status.code() == Some(-1073741502) {
        return Err(io::Error::other(format!(
            "{program}: STATUS_DLL_INIT_FAILED (exit -1073741502)"
        )));
    }
    Ok(())
}

fn find_python() -> io::Result<&'static str> {
    for name in ["python3", "python"] {
        match helper_command(name)
            .args([
                "-c",
                "import sys; assert sys.version_info.major == 3; print(sys.executable)",
            ])
            .output()
        {
            Ok(output) => {
                check_startup(name, &output)?;
                if output.status.success()
                    && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
                {
                    return Ok(name);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Python 3 is required for the ops-script fixtures",
    ))
}

fn fake_bash(root: &Path) -> io::Result<PathBuf> {
    let source = root.join("ops-fake-bash.rs");
    let bash = root.join(if cfg!(windows) {
        "ops-fake-bash.exe"
    } else {
        "ops-fake-bash"
    });
    let sha = root.join(if cfg!(windows) {
        "sha256sum.exe"
    } else {
        "sha256sum"
    });
    // These two binaries only answer version probes. The Python fixtures never run a shell.
    fs::write(&source, "fn main() { let exe = std::env::current_exe().unwrap(); if exe.file_name().unwrap().to_string_lossy().contains(\"sha256sum\") { println!(\"sha256sum (GNU coreutils) fixture\"); } else { println!(\"GNU bash, version fixture\"); } }\n")?;
    let output = helper_command("rustc")
        .arg(&source)
        .arg("-o")
        .arg(&bash)
        .env("TMP", root)
        .env("TEMP", root)
        .env("TMPDIR", root)
        .output()?;
    check_startup("rustc", &output)?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "Cannot build fake Bash ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    fs::copy(&bash, &sha)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(sha, fs::Permissions::from_mode(0o755))?;
    }
    Ok(bash)
}

fn elevated_windows() -> io::Result<bool> {
    if !cfg!(windows) {
        return Ok(false);
    }
    let output = helper_command("powershell.exe").args([
        "-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
        "$p = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()); $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
    ]).output()?;
    check_startup("powershell.exe", &output)?;
    match (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim(),
    ) {
        (true, "True") => Ok(true),
        (true, "False") => Ok(false),
        (_, stdout) => Err(io::Error::other(format!(
            "Cannot detect Windows elevation ({}): {stdout} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ))),
    }
}

struct Reply {
    code: i32,
    body: Value,
}

fn invoke(
    w: &mut World,
    exe: &Path,
    args: &[&str],
    settings: &[(&str, &str)],
) -> io::Result<Reply> {
    // An empty cut value has the same effect as removing the inherited cut variable.
    let mut environment = vec![("ZODCHI_FLOW_CUT", "")];
    environment.extend_from_slice(settings);
    let args = std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let cwd = w.dir.clone();
    let (code, stdout, _) = w.command_with_env(exe, &args, &cwd, &environment)?;
    Ok(Reply {
        code,
        body: serde_json::from_str(&stdout).unwrap_or(Value::Null),
    })
}

fn write_json(file: &Path, value: &Value) -> io::Result<()> {
    fs::write(file, serde_json::to_vec(value)?)
}

fn observe_inputs(
    w: &World,
    observations: &mut Observations,
    label: &str,
    args: &Path,
) -> io::Result<()> {
    let value: Value = serde_json::from_slice(&fs::read(args)?)?;
    let read = |path: &Value| -> io::Result<Value> {
        let Some(path) = path.as_str() else {
            return Ok(Value::Null);
        };
        match fs::read(w.dir.join(path)) {
            Ok(bytes) => Ok(json!(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
            Err(err) => Err(err),
        }
    };
    let script = read(&value["script"])?;
    let companions = value["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(read)
        .collect::<io::Result<Vec<_>>>()?;
    observe(
        w,
        observations,
        label,
        json!({
            "args": value, "scriptBytes": script, "companionBytes": companions,
        }),
    );
    Ok(())
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn string_field<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing {field} in ops-script receipt")))
}

fn check(w: &mut World, label: &str, passed: bool) -> io::Result<()> {
    w.assertion(label.into(), passed)
}

fn directory_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn events(path: &Path) -> io::Result<Vec<Value>> {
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
        if Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn check_macos(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let tmp = w.dir.join("snapshots");
    let script = w.dir.join("script.sh");
    let args = w.dir.join("args.json");
    fs::create_dir(&tmp)?;
    fs::write(&script, "#!/bin/sh\necho never-run\n")?;
    write_json(
        &args,
        &json!({
            "script": script, "tmp": tmp, "sudo": ["sudo", "bash", "{script}"], "fixes": 0,
        }),
    )?;
    observe_inputs(w, observations, "unsupportedInputs", &args)?;
    let result = invoke(
        w,
        exe,
        &["ops-script", "--args", &args.to_string_lossy()],
        &[],
    )?;
    let snapshots = directory_names(&tmp)?;
    observe(w, observations, "unsupportedSnapshots", json!(snapshots));
    check(
        w,
        "macOS is explicitly refused before effects",
        result.code == 2
            && text(&result.body["refused"]).contains("cannot enforce")
            && snapshots.is_empty(),
    )
}

fn check_snapshots(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    f: &Fixture,
) -> io::Result<()> {
    fs::write(&f.script, "import sys\nassert '--check' in sys.argv\nassert open('payload with spaces.txt').read() == 'expected payload\\n'\nprint('checked')\n")?;
    let good = f.start(w, exe, observations, "initialInputs", &[], &[])?;
    check(
        w,
        "the unprivileged check succeeds",
        good.code == 0
            && good.body["ready"] == true
            && text(&good.body["dry"]["stdout"]).trim() == "checked",
    )?;
    check(
        w,
        "Python-only checks do not claim ShellCheck ran",
        good.body["static"]["shellcheck"] == "not applicable",
    )?;
    let digest = zodchi_flow_engine::video_media::stamp(&f.script)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let digest = string_field(&digest, "sha256")?;
    let human = text(&good.body["forHuman"]);
    observe(w, observations, "originalScriptSha256", json!(digest));
    check(
        w,
        "the human command checks the snapshot hash before sudo",
        human.contains(digest) && human.contains("sha256sum -c -") && human.contains("'sudo'"),
    )?;

    #[cfg(target_os = "linux")]
    check_linux_direct_and_pinned(w, exe, observations, f)?;

    let dir = Path::new(string_field(&good.body["snapshot"], "dir")?);
    let original = dir.join(f.script.file_name().expect("fixture script has a name"));
    let copy = fs::canonicalize(&original)?;
    if !copy.starts_with(fs::canonicalize(&f.tmp)?) {
        return Err(io::Error::other(
            "snapshot script is outside the fixture snapshot directory",
        ));
    }
    fs::OpenOptions::new()
        .append(true)
        .open(&copy)?
        .write_all(b"# changed after check\n")?;
    observe(
        w,
        observations,
        "modifiedSnapshot",
        json!({
            "path": original, "bytes": fs::read(copy)?,
        }),
    );
    let id = string_field(&good.body, "runId")?;
    let stale = f.invoke(w, exe, &["ops-script", "--resume", id], &[])?;
    check(
        w,
        "resume refuses a modified completed snapshot",
        stale.code == 2 && stale.body["ready"] == false && stale.body["status"] == "changed",
    )?;
    let stale_status = f.invoke(w, exe, &["status", id], &[])?;
    check(
        w,
        "status does not repeat a stale command",
        stale_status.body["result"]["ready"] == false
            && text(&stale_status.body["result"]["forHuman"]).is_empty(),
    )?;

    fs::write(&f.script, "import sys\nsys.exit(7)\n")?;
    let bad = f.start(w, exe, observations, "nonzeroInputs", &[], &[])?;
    check(
        w,
        "a nonzero check refuses readiness",
        bad.code == 2 && bad.body["ready"] == false && bad.body["detail"]["code"] == 7,
    )?;
    fs::write(
        &f.script,
        "with open(__file__, 'a') as f: f.write('# mutated\\n')\n",
    )?;
    let changed = f.start(w, exe, observations, "mutationInputs", &[], &[])?;
    check(
        w,
        "a changed snapshot cannot produce the human command",
        changed.code == 2
            && changed.body["ready"] == false
            && text(&changed.body["forHuman"]).is_empty(),
    )?;
    fs::write(&f.script, "p = __file__\nwith open(p, 'rb') as f: original = f.read()\nwith open(p, 'ab') as f: f.write(b'# temporary\\n')\nwith open(p, 'wb') as f: f.write(original)\n")?;
    let restored = f.start(w, exe, observations, "restoredBytesInputs", &[], &[])?;
    check(
        w,
        "a copy changed and restored to the same bytes is refused",
        restored.code == 2
            && restored.body["ready"] == false
            && text(&restored.body["forHuman"]).is_empty(),
    )?;

    #[cfg(windows)]
    check_child_cleanup(w, exe, observations, f)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn executable_file(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, contents)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(target_os = "linux")]
fn check_linux_direct_and_pinned(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    f: &Fixture,
) -> io::Result<()> {
    let shell_script = w.dir.join("direct.sh");
    let args_file = w.dir.join("direct.json");
    let direct_args = |script: &Path| {
        json!({
            "script": script, "tmp": f.tmp, "check": ["{copy}", "--check"],
            "sudo": ["sudo", "{script}"], "fixes": 0,
        })
    };
    let real_tools = [("ZODCHI_BASH", "/bin/bash"), ("PATH", f.host_path.as_str())];
    executable_file(
        &shell_script,
        "#!/bin/sh\nprintf 'shell=%s\\n' \"${BASH_VERSION:-other}\"\n",
    )?;
    write_json(&args_file, &direct_args(&shell_script))?;
    let path = args_file.to_string_lossy();
    let args = ["ops-script", "--args", &path];
    observe_inputs(w, observations, "directShellInputs", &args_file)?;
    let direct = f.invoke(w, exe, &args, &real_tools)?;
    let host_shell = helper_command("/bin/sh")
        .arg(&shell_script)
        .arg("--check")
        .output()?;
    let host_stdout = String::from_utf8_lossy(&host_shell.stdout);
    observe(
        w,
        observations,
        "hostShebang",
        json!({
            "code": host_shell.status.code(), "stdout": host_stdout.trim(),
        }),
    );
    check(
        w,
        "direct dry run follows the host shebang interpreter",
        Some(direct.code) == host_shell.status.code()
            && direct.body["dry"]["stdout"].as_str().map(str::trim) == Some(host_stdout.trim()),
    )?;

    executable_file(&shell_script, "#!/bin/sh\nif then\n")?;
    let lint_dir = w.dir.join("lint-tools");
    fs::create_dir(&lint_dir)?;
    let lint = lint_dir.join("shellcheck");
    executable_file(&lint, "#!/bin/sh\necho 'ShellCheck fixture'\n")?;
    observe(w, observations, "shellcheckStub", json!(fs::read(lint)?));
    let lint_path = prepend_path(&[&lint_dir], &f.host_path);
    observe_inputs(w, observations, "invalidSyntaxInputs", &args_file)?;
    let syntax = f.invoke(
        w,
        exe,
        &args,
        &[("ZODCHI_BASH", "/bin/bash"), ("PATH", &lint_path)],
    )?;
    check(
        w,
        "real Bash rejects invalid syntax before the dry run",
        syntax.code == 2 && syntax.body["step"] == "static 0" && syntax.body["dry"].is_null(),
    )?;
    check(
        w,
        "an early syntax failure is not reported as a ShellCheck run",
        syntax.body["detail"]["shellcheck"] == "not reached",
    )?;

    executable_file(&shell_script, "#!/usr/bin/env bash\necho never\n")?;
    observe_inputs(w, observations, "envShebangInputs", &args_file)?;
    let env_shebang = f.invoke(w, exe, &args, &real_tools)?;
    check(
        w,
        "a PATH-dependent direct shebang is refused before journaling",
        env_shebang.code == 2 && text(&env_shebang.body["runId"]).is_empty(),
    )?;
    executable_file(&shell_script, "#!/bin/sh\r\necho never\n")?;
    observe_inputs(w, observations, "crlfShebangInputs", &args_file)?;
    let crlf = f.invoke(w, exe, &args, &real_tools)?;
    check(
        w,
        "a CRLF direct shebang is refused before journaling",
        crlf.code == 2 && text(&crlf.body["runId"]).is_empty(),
    )?;
    let missing = [
        "/usr/local/bin/python3",
        "/usr/local/bin/python",
        "/usr/bin/python3",
        "/usr/bin/python",
    ]
    .into_iter()
    .find(|path| !Path::new(path).exists());
    observe(w, observations, "unavailableInterpreter", json!(missing));
    if let Some(missing) = missing {
        let missing_script = w.dir.join("missing.py");
        executable_file(&missing_script, format!("#!{missing}\nprint('never')\n"))?;
        write_json(&args_file, &direct_args(&missing_script))?;
        observe_inputs(w, observations, "unavailableShebangInputs", &args_file)?;
        let result = f.invoke(w, exe, &args, &real_tools)?;
        check(
            w,
            "an unavailable absolute shebang is refused before journaling",
            result.code == 2
                && text(&result.body["runId"]).is_empty()
                && text(&result.body["refused"]).contains("unavailable"),
        )?;
    }

    let a = w.dir.join("python-a");
    let b = w.dir.join("python-b");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    let output = helper_command(f.python)
        .args(["-c", "import sys; print(sys.executable)"])
        .output()?;
    if !output.status.success() || String::from_utf8_lossy(&output.stdout).trim().is_empty() {
        return Err(io::Error::other(format!(
            "cannot resolve fixture Python ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let python = String::from_utf8_lossy(&output.stdout);
    let quoted = format!("'{}'", python.trim().replace('\'', "'\\''"));
    for (dir, label) in [(&a, "first"), (&b, "second")] {
        let wrapper = dir.join("python3");
        executable_file(&wrapper, format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Python 3.0'; exit 0; fi\necho {label}\nexec {quoted} \"$@\"\n"
        ))?;
        observe(
            w,
            observations,
            label,
            json!({"path": wrapper, "bytes": fs::read(&wrapper)?}),
        );
    }
    let selected_path = prepend_path(&[&a, &b], &f.host_path);
    let alternate_path = prepend_path(&[&b, &a], &f.host_path);
    let selected = [
        ("ZODCHI_BASH", "/bin/bash"),
        ("PATH", selected_path.as_str()),
    ];
    let alternate = [
        ("ZODCHI_BASH", "/bin/bash"),
        ("PATH", alternate_path.as_str()),
    ];
    let first = a.join("python3");
    let second = b.join("python3");
    let first = first.to_string_lossy();
    let second = second.to_string_lossy();
    let flows = w.zhome.join("flows");

    let direct_python = w.dir.join("direct-python.py");
    executable_file(
        &direct_python,
        format!("#!{first}\nimport sys\nassert '--check' in sys.argv\n"),
    )?;
    write_json(&args_file, &direct_args(&direct_python))?;
    observe_inputs(w, observations, "directPythonInputs", &args_file)?;
    let direct_cut = f.invoke(w, exe, &args, &cut_env(alternate, "ops-done static 0"))?;
    check(
        w,
        "direct Python cuts after static checks",
        direct_cut.code == 75,
    )?;
    let direct_receipt = find_receipt(&flows, "static 0", "python", &first)?;
    observe(
        w,
        observations,
        "directStaticReceipt",
        json!(direct_receipt),
    );
    check(
        w,
        "direct static compilation records the shebang interpreter",
        direct_receipt.is_some(),
    )?;
    let (direct_id, _) = direct_receipt.expect("receipt assertion passed");
    let direct_resume = f.invoke(w, exe, &["ops-script", "--resume", &direct_id], &alternate)?;
    check(
        w,
        "direct dry run retains the shebang interpreter after PATH changes",
        direct_resume.code == 0
            && direct_resume.body["ready"] == true
            && direct_resume.body["dry"]["stdout"] == "first",
    )?;
    check(
        w,
        "direct dry run still renders the operator command",
        text(&direct_resume.body["forHuman"]).contains("'sudo'"),
    )?;

    let pinned_args = w.dir.join("pinned.json");
    write_json(
        &pinned_args,
        &json!({
            "script": f.script, "tmp": f.tmp, "files": [&f.companion],
            "check": ["python3", "{copy}", "--check"], "sudo": ["sudo", "python3", "{script}"], "fixes": 0,
        }),
    )?;
    let pinned_path = pinned_args.to_string_lossy();
    let args = ["ops-script", "--args", &pinned_path];
    observe_inputs(w, observations, "pinnedDryInputs", &pinned_args)?;
    let pinned = f.invoke(w, exe, &args, &cut_env(selected, "ops-done dry 0"))?;
    check(
        w,
        "cut after saving the selected interpreter",
        pinned.code == 75,
    )?;
    let pinned_receipt = find_receipt(&flows, "dry 0", "interpreter", &first)?;
    observe(w, observations, "pinnedDryReceipt", json!(pinned_receipt));
    check(
        w,
        "the dry receipt records the selected executable",
        pinned_receipt.is_some(),
    )?;
    let (pinned_id, _) = pinned_receipt.expect("receipt assertion passed");
    let resumed = f.invoke(w, exe, &["ops-script", "--resume", &pinned_id], &alternate)?;
    let human = text(&resumed.body["forHuman"]);
    check(
        w,
        "resume renders the executable used by the dry run even after PATH changes",
        resumed.body["ready"] == true
            && human.contains(first.as_ref())
            && !human.contains(second.as_ref()),
    )?;

    observe_inputs(w, observations, "pinnedStaticInputs", &pinned_args)?;
    let static_cut = f.invoke(w, exe, &args, &cut_env(selected, "ops-done static 0"))?;
    check(w, "cut after static receipt", static_cut.code == 75)?;
    let static_receipt = find_receipt(&flows, "static 0", "python", &first)?;
    observe(
        w,
        observations,
        "pinnedStaticReceipt",
        json!(static_receipt),
    );
    check(
        w,
        "static receipt records the selected Python",
        static_receipt.is_some(),
    )?;
    let (static_id, _) = static_receipt.expect("receipt assertion passed");
    let resumed = f.invoke(w, exe, &["ops-script", "--resume", &static_id], &alternate)?;
    check(
        w,
        "dry run and command retain the static interpreter after PATH changes",
        resumed.body["ready"] == true
            && text(&resumed.body["dry"]["stdout"]).starts_with("first\n")
            && resumed.body["dry"]["interpreter"].as_str() == Some(first.as_ref())
            && text(&resumed.body["forHuman"]).contains(first.as_ref()),
    )
}

#[cfg(target_os = "linux")]
fn cut_env<'a>(env: [(&'a str, &'a str); 2], cut: &'a str) -> [(&'a str, &'a str); 3] {
    [env[0], env[1], ("ZODCHI_FLOW_CUT", cut)]
}

#[cfg(target_os = "linux")]
fn find_receipt(
    flows: &Path,
    step: &str,
    field: &str,
    interpreter: &str,
) -> io::Result<Option<(String, Value)>> {
    for id in directory_names(flows)? {
        let journal = flows.join(&id).join("events.jsonl");
        if !journal.try_exists()? {
            continue;
        }
        let rows = events(&journal)?;
        if step == "static 0" && rows.iter().any(|row| row["step"] == "dry 0") {
            continue;
        }
        if let Some(receipt) = rows.into_iter().find(|row| {
            row["kind"] == "ops-done"
                && row["step"] == step
                && row["result"][field].as_str() == Some(interpreter)
        }) {
            return Ok(Some((id, receipt)));
        }
    }
    Ok(None)
}

#[cfg(windows)]
fn check_child_cleanup(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    f: &Fixture,
) -> io::Result<()> {
    fs::write(&f.script, "import subprocess, sys\np = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\nprint(p.pid)\n")?;
    let result = f.start(w, exe, observations, "childProcessInputs", &[], &[])?;
    check(
        w,
        "a check that leaves a child can complete safely",
        result.code == 0 && result.body["ready"] == true,
    )?;
    let pid = text(&result.body["dry"]["stdout"])
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0);
    check(w, "the fixture reported its child pid", pid.is_some())?;
    let gone = poll(|| Ok(windows_process_absent(pid.expect("pid assertion passed"))))?;
    observe(
        w,
        observations,
        "childProcess",
        json!({"pid": pid, "absent": gone}),
    );
    if !gone {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out waiting for the child process to terminate before readiness",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn windows_process_absent(pid: u32) -> bool {
    use std::ffi::c_void;
    type Handle = *mut c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn GetExitCodeProcess(handle: Handle, exit_code: *mut u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const STILL_ACTIVE: u32 = 259;
    // Only query the child. Lack of permission to open it is not evidence that it exited.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER);
    }
    let mut exit_code = 0;
    let known = unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0;
    unsafe { CloseHandle(handle) };
    known && exit_code != STILL_ACTIVE
}

fn check_refusals(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    f: &Fixture,
) -> io::Result<()> {
    fs::write(&f.script, "print('never run')\n")?;
    if elevated_windows()? {
        let result = f.start(w, exe, observations, "elevatedInputs", &[], &[])?;
        let flows = w.zhome.join("flows");
        let runs = if flows.try_exists()? {
            Some(directory_names(&flows)?)
        } else {
            None
        };
        let snapshots = directory_names(&f.tmp)?;
        observe(
            w,
            observations,
            "elevatedEffects",
            json!({
                "runs": runs, "snapshots": snapshots,
            }),
        );
        check(
            w,
            "elevation is explicitly refused before a journal or snapshot",
            result.code == 2
                && text(&result.body["refused"])
                    .contains("dry run must not run as root or elevated")
                && text(&result.body["runId"]).is_empty()
                && snapshots.is_empty()
                && runs.as_ref().is_none_or(Vec::is_empty),
        )?;
    }

    let mut args: Value = serde_json::from_slice(&fs::read(&f.args)?)?;
    args["check"] = json!(["bash", "-c", "{copy}"]);
    write_json(&f.args, &args)?;
    let shell = f.start(w, exe, observations, "shellTemplateInputs", &[], &[])?;
    let snapshots = directory_names(&f.tmp)?;
    observe(w, observations, "shellTemplateSnapshots", json!(snapshots));
    check(
        w,
        "shell injection is refused before snapshots",
        shell.code == 2 && !text(&shell.body["refused"]).is_empty() && snapshots.is_empty(),
    )?;

    args["check"] = json!(["python3", "{copy}", "--check"]);
    args["sudo"] = json!(["sudo", "python", "{script}"]);
    write_json(&f.args, &args)?;
    let mismatch = f.start(w, exe, observations, "interpreterMismatchInputs", &[], &[])?;
    let snapshots = directory_names(&f.tmp)?;
    observe(
        w,
        observations,
        "interpreterMismatchSnapshots",
        json!(snapshots),
    );
    check(
        w,
        "different operator interpreter is refused before snapshots",
        mismatch.code == 2
            && text(&mismatch.body["refused"]).contains("same interpreter")
            && snapshots.is_empty(),
    )?;

    args["check"] = json!([f.python, "{copy}", "--check"]);
    args["sudo"] = json!(["sudo", f.python, "{script}", "--apply"]);
    let remote_host = "example.invalid";
    args["remote"] = json!(["root", remote_host].join("@"));
    write_json(&f.args, &args)?;
    let root = f.start(w, exe, observations, "rootRemoteInputs", &[], &[])?;
    let snapshots = directory_names(&f.tmp)?;
    observe(w, observations, "rootRemoteSnapshots", json!(snapshots));
    check(
        w,
        "remote root is refused without connecting",
        root.code == 2 && !text(&root.body["refused"]).is_empty() && snapshots.is_empty(),
    )?;

    let mut remote_args = args.clone();
    remote_args["remote"] = json!(["operator", remote_host].join("@"));
    remote_args["script"] = json!("missing");
    remote_args["tmp"] = json!("missing");
    write_json(&f.args, &remote_args)?;
    let unsupported = f.start(w, exe, observations, "operatorRemoteInputs", &[], &[])?;
    let snapshots = directory_names(&f.tmp)?;
    observe(w, observations, "operatorRemoteSnapshots", json!(snapshots));
    check(
        w,
        "a valid remote is explicitly refused before path validation or effects",
        unsupported.code == 2
            && text(&unsupported.body["refused"]).contains("no remote action")
            && snapshots.is_empty(),
    )?;

    args.as_object_mut()
        .expect("fixture arguments are an object")
        .remove("remote");
    args["check"] = json!(["{copy}", "--check"]);
    args["sudo"] = json!(["sudo", "{script}"]);
    args["repo"] = json!(w.dir);
    args["fixes"] = json!(1);
    write_json(&f.args, &args)?;
    let direct = f.start(w, exe, observations, "unsupportedDirectInputs", &[], &[])?;
    let snapshots = directory_names(&f.tmp)?;
    observe(
        w,
        observations,
        "unsupportedDirectSnapshots",
        json!(snapshots),
    );
    check(
        w,
        "unsupported direct invocation is refused before a snapshot or repair child",
        direct.code == 2
            && !text(&direct.body["refused"]).is_empty()
            && text(&direct.body["runId"]).is_empty()
            && snapshots.is_empty(),
    )
}

fn check_resume(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    f: &Fixture,
) -> io::Result<()> {
    fs::write(&f.script, "print('checked')\n")?;
    let cut = f.start(
        w,
        exe,
        observations,
        "snapshotCutInputs",
        &[],
        &[("ZODCHI_FLOW_CUT", "ops-done snapshot 0")],
    )?;
    check(w, "cut after snapshot receipt", cut.code == 75)?;
    let flows = w.zhome.join("flows");
    let runs = directory_names(&flows)?;
    let id = runs
        .first()
        .ok_or_else(|| io::Error::other("snapshot cut produced no run"))?;
    let run_dir = flows.join(id);
    let journal = run_dir.join("events.jsonl");
    let rows = events(&journal)?;
    let receipt = rows
        .last()
        .ok_or_else(|| io::Error::other("snapshot cut journal is empty"))?;
    let snapshot = string_field(&receipt["result"]["snapshot"], "dir")?;
    observe(
        w,
        observations,
        "snapshotCutReceipt",
        json!({"runId": id, "receipt": receipt}),
    );

    let worker = run_dir.join("worker.json");
    write_json(&worker, &json!({"pid": 4294967295u64, "start": "dead"}))?;
    observe(
        w,
        observations,
        "staleWorker",
        json!({"path": worker, "bytes": fs::read(&worker)?}),
    );
    let dry_cut = f.invoke(
        w,
        exe,
        &["ops-script", "--resume", id],
        &[("ZODCHI_FLOW_CUT", "ops-done dry 0")],
    )?;
    check(
        w,
        "cut after the successful dry-run receipt",
        dry_cut.code == 75,
    )?;
    let rows = events(&journal)?;
    observe(
        w,
        observations,
        "dryCutReceipt",
        json!({"runId": id, "receipt": rows.last()}),
    );

    fs::remove_file(&f.script)?;
    observe(
        w,
        observations,
        "originalAfterRemoval",
        json!({
            "path": f.script, "exists": f.script.try_exists()?,
        }),
    );
    let resumed = f.invoke(w, exe, &["ops-script", "--resume", id], &[("PATH", "")])?;
    check(
        w,
        "resume reuses the original snapshot and completed dry run without inputs or tools",
        resumed.code == 0
            && resumed.body["ready"] == true
            && resumed.body["snapshot"]["dir"].as_str() == Some(snapshot)
            && text(&resumed.body["dry"]["stdout"]).trim() == "checked",
    )?;
    let reused = f.invoke(w, exe, &["ops-script", "--resume", id], &[("PATH", "")])?;
    check(
        w,
        "completed receipt remains usable without the original or tools",
        reused.code == 0
            && reused.body["ready"] == true
            && reused.body["snapshot"]["dir"].as_str() == Some(snapshot),
    )?;

    let mut args: Value = serde_json::from_slice(&fs::read(&f.args)?)?;
    args["fixes"] = json!(1);
    write_json(&f.args, &args)?;
    fs::write(&f.script, "import sys\nsys.exit(9)\n")?;
    let waiting = f.start(w, exe, observations, "failedCheckInputs", &[], &[])?;
    check(
        w,
        "failure is handed to the owner",
        waiting.code == 2 && waiting.body["status"] == "waiting",
    )?;
    let failed_id = string_field(&waiting.body, "runId")?;
    let rows = events(&flows.join(failed_id).join("events.jsonl"))?;
    let receipt = rows
        .iter()
        .find(|event| event["step"] == "snapshot 0" && event["kind"] == "ops-done")
        .ok_or_else(|| io::Error::other("owner handoff has no snapshot receipt"))?;
    let prior = string_field(&receipt["result"]["snapshot"], "dir")?;
    observe(
        w,
        observations,
        "failedCheckSnapshotReceipt",
        json!({"runId": failed_id, "receipt": receipt}),
    );

    fs::write(&f.script, "print('fixed')\n")?;
    let answer = w.dir.join("answer.txt");
    fs::write(&answer, "Fixed the original script.\n")?;
    observe(
        w,
        observations,
        "ownerReply",
        json!({"path": answer, "bytes": fs::read(&answer)?}),
    );
    let reply = f.invoke(
        w,
        exe,
        &["reply", failed_id, "--file", &answer.to_string_lossy()],
        &[],
    )?;
    check(w, "owner response is journaled", reply.code == 0)?;
    observe_inputs(w, observations, "repairedInputs", &f.args)?;
    let repaired = f.invoke(w, exe, &["ops-script", "--resume", failed_id], &[])?;
    check(
        w,
        "the resumed handoff checks a fresh snapshot",
        repaired.code == 0 && repaired.body["snapshot"]["dir"].as_str() != Some(prior),
    )?;
    let turns = w.codex.join("fake-turns.jsonl");
    let exists = turns.try_exists()?;
    observe(
        w,
        observations,
        "handoffModelCalls",
        json!({"fileExists": exists}),
    );
    check(w, "handoff spent no model calls", !exists)?;

    let detached = f.start(w, exe, observations, "detachedInputs", &["--detach"], &[])?;
    check(
        w,
        "a detached worker starts",
        detached.code == 0 && detached.body["status"] == "submitted",
    )?;
    let detached_id = string_field(&detached.body, "runId")?;
    let detached_journal = flows.join(detached_id).join("events.jsonl");
    let mut finished_event = None;
    let durable = poll(|| {
        let contents = match fs::read_to_string(&detached_journal) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        finished_event = contents
            .lines()
            .find(|line| line.contains("\"kind\":\"finished\""))
            .map(str::to_owned);
        Ok(finished_event.is_some())
    })?;
    observe(
        w,
        observations,
        "detachedFinishedEvent",
        json!({
            "runId": detached_id, "event": finished_event,
        }),
    );
    if !durable {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out waiting for detached run to have a durable result",
        ));
    }
    let finished = f.invoke(w, exe, &["status", detached_id], &[])?;
    check(
        w,
        "status exposes the completed detached result",
        finished.body["result"]["ready"] == true,
    )
}

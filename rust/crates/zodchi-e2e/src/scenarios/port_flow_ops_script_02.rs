use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const RECOVERY: &str = "flow-ops-script-recovery";
const TOOLS: &str = "flow-ops-script-no-repair-on-tools";
const SCOPED: &str = "flow-ops-script-scoped-repair";
const SCRIPT: &str = "src/operator.py";
const ORIGINAL: &str = "raise SystemExit(9)\n";
const FIXED: &str = "import sys\nassert '--check' in sys.argv\nprint('repaired')\n";
const CUT: &str = "ZODCHI_FLOW_CUT";

pub fn flow_ops_script_recovery(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_ops(
        bin,
        out,
        scratch,
        RECOVERY,
        "flow-ops-script-recovery-damaged",
        recovery,
    )
}

pub fn flow_ops_script_no_repair_on_tools(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_ops(bin, out, scratch, TOOLS, TOOLS, no_repair_on_tools)
}

pub fn flow_ops_script_scoped_repair(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_ops(bin, out, scratch, SCOPED, SCOPED, scoped_repair)
}

fn record_ops(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    fixture: &str,
    run: fn(&mut World, &Path, &mut Observations) -> io::Result<()>,
) -> io::Result<()> {
    let unsupported = format!("{id}-unsupported");
    let fixture = if cfg!(target_os = "macos") {
        &unsupported
    } else {
        fixture
    };
    let mut skipped = false;
    record_flow(bin, out, scratch, id, fixture, |w, exe, observations| {
        if elevated_windows(&w.root)? {
            skipped = true;
            observe(
                w,
                observations,
                "skipReason",
                json!(
                    "Windows test process is elevated; the dry run requires an unprivileged token"
                ),
            );
            return Ok(());
        }
        if cfg!(target_os = "macos") {
            let tmp = w.dir.join("snapshots");
            let script = w.dir.join("script.sh");
            let args = w.dir.join("args.json");
            fs::create_dir(&tmp)?;
            fs::write(&script, "#!/bin/sh\necho never-run\n")?;
            write_json(
                &args,
                &json!({
                    "script": script, "tmp": tmp, "sudo": ["sudo", "bash", "{script}"], "fixes": 0
                }),
            )?;
            let (code, result) = ops(w, exe, None, "--args", &path_arg(&args), &[])?;
            let entries = names(&tmp)?;
            observe(
                w,
                observations,
                "unsupportedSnapshotEntries",
                json!(entries),
            );
            return w.assertion(
                "macOS is explicitly refused before effects".into(),
                code == 2 && contains(&result["refused"], "cannot enforce") && entries.is_empty(),
            );
        }
        run(w, exe, observations)
    })?;
    if skipped {
        let file = out.join(format!("{id}.json"));
        let mut record = read_json(&file)?;
        record["verdict"] = json!("skip");
        fs::write(file, serde_json::to_vec_pretty(&record)?)?;
    }
    Ok(())
}

fn elevated_windows(root: &Path) -> io::Result<bool> {
    if !cfg!(windows) {
        return Ok(false);
    }
    let output = probe(root, "powershell.exe", &[
        "-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
        "$p = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()); $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
    ])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match (output.status.success(), stdout.trim()) {
        (true, "True") => Ok(true),
        (true, "False") => Ok(false),
        _ => Err(io::Error::other(format!(
            "Cannot detect Windows elevation ({}): {} {}",
            output.status,
            stdout.trim(),
            String::from_utf8_lossy(&output.stderr).trim(),
        ))),
    }
}

fn probe(root: &Path, program: &str, argv: &[&str]) -> io::Result<Output> {
    let mut command = Command::new(program);
    command
        .args(argv)
        .current_dir(root)
        .env("TMPDIR", root)
        .env("TMP", root)
        .env("TEMP", root)
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let output = command
        .output()
        .map_err(|error| io::Error::new(error.kind(), format!("cannot run {program}: {error}")))?;
    if output.status.code() == Some(-1073741502) {
        return Err(io::Error::other(format!(
            "{program} {argv:?}: STATUS_DLL_INIT_FAILED (exit -1073741502)"
        )));
    }
    Ok(output)
}

fn python(root: &Path) -> io::Result<&'static str> {
    for name in ["python3", "python"] {
        match probe(
            root,
            name,
            &[
                "-c",
                "import sys; assert sys.version_info.major == 3; print(sys.executable)",
            ],
        ) {
            Ok(output)
                if output.status.success()
                    && !String::from_utf8_lossy(&output.stdout).trim().is_empty() =>
            {
                return Ok(name);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Python 3 is required for the ops-script fixtures",
    ))
}

fn executable(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.into()
    }
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

struct Tools {
    bash: String,
    path: String,
}

impl Tools {
    fn build(root: &Path) -> io::Result<Self> {
        let bash = super::port_flow_ops_script_01::fake_bash(root)?;
        let inherited = env::var_os("PATH").unwrap_or_default();
        Ok(Self {
            bash: path_arg(&bash),
            path: prepend_path(root, &inherited)?,
        })
    }

    fn overrides(&self) -> [(&str, &str); 2] {
        [("ZODCHI_BASH", &self.bash), ("PATH", &self.path)]
    }
}

fn prepend_path(dir: &Path, rest: &std::ffi::OsStr) -> io::Result<String> {
    env::join_paths(std::iter::once(dir.to_path_buf()).chain(env::split_paths(rest)))
        .map_err(io::Error::other)?
        .into_string()
        .map_err(|_| io::Error::other("fixture PATH is not Unicode"))
}

fn ops(
    w: &mut World,
    exe: &Path,
    cwd: Option<&Path>,
    flag: &str,
    argument: &str,
    overrides: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    let mut env = vec![(CUT, "")];
    env.extend_from_slice(overrides);
    let cwd = cwd.unwrap_or(&w.dir).to_owned();
    let (code, stdout, _) = w.command_with_env(
        exe,
        &[
            "flow".into(),
            "ops-script".into(),
            flag.into(),
            argument.into(),
        ],
        &cwd,
        &env,
    )?;
    // A cut can have no JSON. The raw command always retains the original bytes.
    Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
}

fn ops_settings(script: &Path, tmp: &Path, interpreter: &str, repairs: bool) -> Value {
    json!({
        "script": script, "tmp": tmp, "fixes": if repairs { 1 } else { 0 },
        "check": [interpreter, "{copy}", "--check"],
        "sudo": ["sudo", interpreter, "{script}", "--apply"]
    })
}

struct LocalOps {
    script: PathBuf,
    tmp: PathBuf,
    args: PathBuf,
    settings: Value,
}

impl LocalOps {
    fn create(w: &World, interpreter: &str) -> io::Result<Self> {
        let script = w.dir.join("script with spaces.py");
        let companion = w.dir.join("payload with spaces.txt");
        let tmp = w.dir.join("snapshots with spaces");
        let args = w.dir.join("args.json");
        fs::create_dir_all(&tmp)?;
        fs::write(&companion, "expected payload\n")?;
        let mut settings = ops_settings(&script, &tmp, interpreter, false);
        settings["files"] = json!([companion]);
        write_json(&args, &settings)?;
        Ok(Self {
            script,
            tmp,
            args,
            settings,
        })
    }

    fn enable_repair(&mut self, w: &World) {
        self.settings["repo"] = json!(w.dir);
        self.settings["fixes"] = json!(1);
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        tools: &Tools,
        extra: &[(&str, &str)],
    ) -> io::Result<(i32, Value)> {
        let mut overrides = tools.overrides().to_vec();
        overrides.extend_from_slice(extra);
        ops(w, exe, None, "--args", &path_arg(&self.args), &overrides)
    }
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn names(dir: &Path) -> io::Result<Vec<String>> {
    let mut entries = fs::read_dir(dir)?
        .map(|entry| {
            entry?
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("non-Unicode fixture filename"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

fn existing(path: &Path) -> io::Result<bool> {
    path.try_exists()
}

fn flows(w: &World) -> PathBuf {
    w.zhome.join("flows")
}

fn run_names(dir: &Path) -> io::Result<Vec<String>> {
    match names(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        other => other,
    }
}

fn new_names(dir: &Path, earlier: &[String]) -> io::Result<Vec<String>> {
    Ok(names(dir)?
        .into_iter()
        .filter(|id| !earlier.contains(id))
        .collect())
}

fn first_name(entries: &[String]) -> io::Result<&str> {
    entries
        .first()
        .map(String::as_str)
        .ok_or_else(|| io::Error::other("missing flow run"))
}

fn parent_id(dir: &Path, ids: &[String]) -> io::Result<String> {
    for id in ids {
        if read_json(&dir.join(id).join("run.json"))?["workflow"] == "ops-script" {
            return Ok(id.clone());
        }
    }
    Err(io::Error::other("missing ops-script parent run"))
}

fn events(dir: &Path) -> io::Result<Vec<Value>> {
    let file = dir.join("events.jsonl");
    if !file.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing journal {}", file.display()),
        ));
    }
    FlowWorld::journal(&file)
}

fn event<'a>(rows: &'a [Value], kind: &str, step: Option<&str>) -> io::Result<&'a Value> {
    rows.iter()
        .find(|row| row["kind"] == kind && step.is_none_or(|step| row["step"] == step))
        .ok_or_else(|| io::Error::other(format!("missing {kind} journal event {step:?}")))
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing string field {key}")))
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|value| value.contains(text))
}

fn equal(w: &mut World, name: &str, actual: Value, expected: Value) -> io::Result<()> {
    w.assertion(name.into(), actual == expected)
        .map_err(|error| io::Error::other(format!("{error}: got {actual}, expected {expected}")))
}

fn repair_brief(dir: &Path) -> io::Result<(String, String)> {
    let filename = names(dir)?
        .into_iter()
        .find(|name| name.starts_with("repair-0-") && name.ends_with(".md"))
        .ok_or_else(|| io::Error::other("missing repair brief"))?;
    let contents = fs::read_to_string(dir.join(&filename))?;
    Ok((filename, contents))
}

fn snapshot_dir(w: &World, snapshot: &Value) -> io::Result<PathBuf> {
    let dir = real_path(Path::new(field(snapshot, "dir")?))?;
    if !dir.starts_with(&w.dir) || dir == w.dir {
        return Err(io::Error::other(format!(
            "snapshot outside fixture: {}",
            dir.display()
        )));
    }
    Ok(dir)
}

fn remove_inputs(w: &World, f: &LocalOps) -> io::Result<()> {
    let tmp = real_path(&f.tmp)?;
    if !tmp.starts_with(&w.dir) || tmp == w.dir {
        return Err(io::Error::other("snapshot root outside fixture"));
    }
    fs::remove_dir_all(tmp)?;
    fs::remove_file(&f.script)
}

fn recovery(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let interpreter = python(&w.root)?;
    let tools = Tools::build(&w.root)?;
    let damaged = LocalOps::create(w, interpreter)?;
    fs::write(
        &damaged.script,
        "with open(__file__, 'a') as f: f.write('# changed\\n')\n",
    )?;
    let (code, _) = damaged.start(w, exe, &tools, &[(CUT, "ops-done dry 0")])?;
    w.assertion(
        "cut after the failed dry run is recorded".into(),
        code == 75,
    )?;
    let damaged_ids = names(&flows(w))?;
    let damaged_id = first_name(&damaged_ids)?;
    remove_inputs(w, &damaged)?;
    observe(
        w,
        observations,
        "damagedInputsAfterRemoval",
        json!({
            "runId": damaged_id, "scriptExists": existing(&damaged.script)?, "tmpExists": existing(&damaged.tmp)?
        }),
    );
    let (code, result) = ops(w, exe, None, "--resume", damaged_id, &tools.overrides())?;
    equal(
        w,
        "recorded failure survives missing inputs and snapshot directory",
        json!([code, result["status"], result["step"]]),
        json!([2, "failed", "dry 0"]),
    )?;

    *w = w.next_fixture("flow-ops-script-recovery-interrupted")?;
    let interrupted = LocalOps::create(w, python(&w.root)?)?;
    fs::write(&interrupted.script, "print('not run')\n")?;
    let (code, _) = interrupted.start(w, exe, &tools, &[(CUT, "ops-start dry 0")])?;
    w.assertion("cut after dry-run intent".into(), code == 75)?;
    let interrupted_ids = names(&flows(w))?;
    let interrupted_id = first_name(&interrupted_ids)?;
    let (code, result) = ops(w, exe, None, "--resume", interrupted_id, &tools.overrides())?;
    equal(
        w,
        "an interrupted dry run is not replayed",
        json!([code, result["status"], result["step"]]),
        json!([2, "unresolved", "dry 0"]),
    )?;
    let interrupted_events = events(&flows(w).join(interrupted_id))?;
    let snapshot =
        &event(&interrupted_events, "ops-done", Some("snapshot 0"))?["result"]["snapshot"];
    let copy = snapshot_dir(w, snapshot)?.join("script with spaces.py");
    OpenOptions::new()
        .append(true)
        .open(&copy)?
        .write_all(b"# damaged\n")?;
    observe(
        w,
        observations,
        "interruptedSnapshotAfterDamage",
        json!({
            "runId": interrupted_id, "snapshot": snapshot, "scriptBytes": fs::read(&copy)?
        }),
    );
    remove_inputs(w, &interrupted)?;
    observe(
        w,
        observations,
        "interruptedInputsAfterRemoval",
        json!({
            "scriptExists": existing(&interrupted.script)?, "tmpExists": existing(&interrupted.tmp)?
        }),
    );
    let (code, result) = ops(w, exe, None, "--resume", interrupted_id, &tools.overrides())?;
    equal(
        w,
        "interrupted dry run stays unresolved when inputs and snapshot are missing",
        json!([code, result["status"], result["step"]]),
        json!([2, "unresolved", "dry 0"]),
    )?;

    *w = w.next_fixture("flow-ops-script-recovery-repair")?;
    let mut repair = LocalOps::create(w, python(&w.root)?)?;
    fs::write(
        &repair.script,
        "print('benign-output')\nprint('pass' + 'word=private-fixture')\nraise SystemExit(9)\n",
    )?;
    repair.enable_repair(w);
    repair.settings.as_object_mut().unwrap().remove("files");
    write_json(&repair.args, &repair.settings)?;
    let (code, _) = repair.start(w, exe, &tools, &[(CUT, "ops-repair 0")])?;
    w.assertion(
        "child id is saved before the repair gate".into(),
        code == 75,
    )?;
    let repair_flows = flows(w);
    let repair_ids = names(&repair_flows)?;
    let repair_id = first_name(&repair_ids)?;
    let repair_dir = repair_flows.join(repair_id);
    let repair_events = events(&repair_dir)?;
    let receipt = &event(&repair_events, "ops-done", Some("dry 0"))?["result"];
    let (filename, brief) = repair_brief(&repair_dir)?;
    let interpreter = field(receipt, "interpreter")?;
    let escaped = serde_json::to_string(interpreter)?;
    observe(
        w,
        observations,
        "repairBriefAtGate",
        json!({
            "runId": repair_id, "receipt": receipt, "briefFile": filename, "brief": brief
        }),
    );
    w.assertion(
        "repair brief retains benign output".into(),
        contains(&receipt["stdout"], "benign-output") && brief.contains("benign-output"),
    )?;
    w.assertion(
        "repair brief scrubs private output".into(),
        !brief.contains("private-fixture"),
    )?;
    w.assertion(
        "repair brief removes raw and JSON-escaped interpreter paths".into(),
        !brief.contains(interpreter) && !brief.contains(&escaped[1..escaped.len() - 1]),
    )?;
    let child = field(event(&repair_events, "ops-repair", None)?, "child")?;
    fs::remove_file(&repair.script)?;
    let (_, result) = ops(w, exe, None, "--resume", repair_id, &tools.overrides())?;
    w.assertion(
        "an uncertain gate is not started again even when the original is missing".into(),
        result["status"] == "unresolved" && contains(&result["step"], child),
    )?;
    let child_exists = existing(&repair_flows.join(child))?;
    let turns_exists = existing(&w.codex.join("fake-turns.jsonl"))?;
    observe(
        w,
        observations,
        "uncertainRepairAfterResume",
        json!({
            "childRunId": child, "childExists": child_exists, "turnsExist": turns_exists
        }),
    );
    w.assertion(
        "the cut and resume make no model call".into(),
        !child_exists && !turns_exists,
    )?;

    *w = w.next_fixture("flow-ops-script-echoed-data")?;
    let mut echoed = LocalOps::create(w, python(&w.root)?)?;
    fs::write(
        &echoed.script,
        "print(open('payload with spaces.txt').read())\nraise SystemExit(9)\n",
    )?;
    echoed.enable_repair(w);
    write_json(&echoed.args, &echoed.settings)?;
    let (code, _) = echoed.start(w, exe, &tools, &[(CUT, "ops-repair 0")])?;
    w.assertion(
        "save a repair after a check echoes companion data".into(),
        code == 75,
    )?;
    let echoed_flows = flows(w);
    let echoed_ids = names(&echoed_flows)?;
    let echoed_id = first_name(&echoed_ids)?;
    let echoed_dir = echoed_flows.join(echoed_id);
    let echoed_events = events(&echoed_dir)?;
    let (filename, brief) = repair_brief(&echoed_dir)?;
    let stdout = &event(&echoed_events, "ops-done", Some("dry 0"))?["result"]["stdout"];
    observe(
        w,
        observations,
        "echoedDataAtRepairGate",
        json!({
            "runId": echoed_id, "dryStdout": stdout, "briefFile": filename, "brief": brief
        }),
    );
    w.assertion(
        "echoed data stays in the local receipt and out of the repair brief".into(),
        contains(stdout, "expected payload") && !brief.contains("expected payload"),
    )?;

    *w = w.next_fixture("flow-ops-script-private-static-label")?;
    let mut failing = LocalOps::create(w, python(&w.root)?)?;
    let companion = w.dir.join("private-project-settings.py");
    fs::write(&failing.script, "print('ok')\n")?;
    fs::write(&companion, "def broken(:\n")?;
    failing.enable_repair(w);
    failing.settings["files"] = json!([companion]);
    write_json(&failing.args, &failing.settings)?;
    let (_, result) = failing.start(w, exe, &tools, &[])?;
    equal(
        w,
        "an unselected companion static failure hands off to the owner",
        result["status"].clone(),
        json!("waiting"),
    )?;
    let static_flows = flows(w);
    let ids = names(&static_flows)?;
    let id = first_name(&ids)?;
    let static_events = events(&static_flows.join(id))?;
    let receipt = &event(&static_events, "ops-done", Some("static 0"))?["result"];
    let repairs: Vec<_> = static_events
        .iter()
        .filter(|event| event["kind"] == "ops-repair")
        .collect();
    let turns_exists = existing(&w.codex.join("fake-turns.jsonl"))?;
    observe(
        w,
        observations,
        "companionStaticFailure",
        json!({
            "runIds": ids, "receipt": receipt, "repairs": repairs, "turnsExist": turns_exists
        }),
    );
    w.assertion(
        "the local diagnostic names the failing companion".into(),
        receipt.to_string().contains("private-project-settings.py")
            && result["detail"]
                .to_string()
                .contains("private-project-settings.py"),
    )?;
    w.assertion(
        "the handoff creates no repair event, child, or model call".into(),
        repairs.is_empty() && ids.len() == 1 && !turns_exists,
    )?;

    for (name, source, deny) in [
        (
            "credential",
            "# password=synthetic\nraise SystemExit(9)\n",
            "",
        ),
        (
            "private-word",
            "# local-only-fixture\nraise SystemExit(9)\n",
            "local-only-fixture\n",
        ),
    ] {
        *w = w.next_fixture(&format!("flow-ops-script-hidden-{name}"))?;
        let mut hidden = LocalOps::create(w, python(&w.root)?)?;
        fs::write(&hidden.script, source)?;
        let denylist = w.dir.join("denylist.txt");
        fs::write(&denylist, deny)?;
        hidden.enable_repair(w);
        write_json(&hidden.args, &hidden.settings)?;
        let (_, result) =
            hidden.start(w, exe, &tools, &[("ZODCHI_DENYLIST", &path_arg(&denylist))])?;
        equal(
            w,
            &format!("{name} in source hands repair to the owner"),
            result["status"].clone(),
            json!("waiting"),
        )?;
        let turns_exists = existing(&w.codex.join("fake-turns.jsonl"))?;
        observe(
            w,
            observations,
            "turnsFileAfterHandoff",
            json!(turns_exists),
        );
        w.assertion(format!("{name} source causes no model call"), !turns_exists)?;
    }
    Ok(())
}

fn no_repair_on_tools(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let interpreter = python(&w.root)?;
    let tools = Tools::build(&w.root)?;
    let script = f.repo.join(SCRIPT);
    fs::write(&script, "print('checked')\n")?;
    git(&f.repo, &["add", SCRIPT])?;
    fixture_commit(&f.repo, &["-q", "-m", "add valid operator script"])?;
    let blob = git(&f.repo, &["rev-parse", "HEAD:src/operator.py"])?;
    observe(w, observations, "trackedOperatorBlob", json!(blob));
    w.assertion(
        "the script is tracked in the repair repo".into(),
        blob.len() == 40
            && blob
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    let tmp = w.dir.join("snapshots");
    fs::create_dir(&tmp)?;
    let args = w.dir.join("args.json");
    let mut settings = ops_settings(&script, &tmp, interpreter, true);
    settings["repo"] = json!(f.repo);
    settings["sudo"] = json!(["sudo", interpreter, "{script}"]);
    write_json(&args, &settings)?;
    let flows = flows(w);
    let broken = w.dir.join("python-without-compiler");
    fs::create_dir(&broken)?;
    let version_probe = broken.join(executable(interpreter));
    fs::copy(
        crate::harness::selected_codex_fixture(false)?,
        &version_probe,
    )?;
    let version = probe(&w.root, &path_arg(&version_probe), &["--version"])?;
    w.assertion(
        "the version-only Python fixture answers its version probe".into(),
        version.status.success() && version.stdout == b"Python 3.0 fixture\n",
    )?;

    let missing_bash = path_arg(&w.dir.join("missing-bash"));
    let broken_path = prepend_path(&broken, std::ffi::OsStr::new(&tools.path))?;
    let args_path = path_arg(&args);
    for (tool_override, diagnostic) in [
        (("ZODCHI_BASH", missing_bash.as_str()), "Bash is required"),
        (
            ("PATH", broken_path.as_str()),
            "A working Python 3 interpreter with isolated py_compile is required",
        ),
    ] {
        for cut_after_failure in [false, true] {
            let earlier = run_names(&flows)?;
            let mut cut_env = tools.overrides().to_vec();
            cut_env.push((CUT, "ops-done snapshot 0"));
            let (code, _) = ops(w, exe, None, "--args", &args_path, &cut_env)?;
            w.assertion(
                "cut after snapshot and before static tool preflight".into(),
                code == 75,
            )?;
            let created = new_names(&flows, &earlier)?;
            let id = first_name(&created)?;
            let mut tool_env = tools.overrides().to_vec();
            tool_env.push(tool_override);
            if cut_after_failure {
                tool_env.push((CUT, "ops-done static 0"));
            }
            let (mut code, mut result) = ops(w, exe, None, "--resume", id, &tool_env)?;
            if cut_after_failure {
                w.assertion(
                    "cut after recording the static tool failure".into(),
                    code == 75,
                )?;
                (code, result) = ops(w, exe, None, "--resume", id, &tools.overrides())?;
            }
            equal(
                w,
                "a tool failure ends the parent at the static step",
                json!([code, result["ready"], result["status"], result["step"]]),
                json!([2, false, "failed", "static 0"]),
            )?;
            equal(
                w,
                "the failure preserves the tool diagnostic",
                result["detail"]["error"].clone(),
                json!(diagnostic),
            )?;
            let rows = events(&flows.join(id))?;
            let starts: Vec<_> = rows
                .iter()
                .filter(|event| event["kind"] == "ops-start")
                .map(|event| &event["step"])
                .collect();
            let repairs: Vec<_> = rows
                .iter()
                .filter(|event| event["kind"] == "ops-repair")
                .collect();
            let new_ids = new_names(&flows, &earlier)?;
            let steps = f.steps()?;
            observe(
                w,
                observations,
                "toolFailureJournal",
                json!({
                    "runId": id, "starts": starts, "repairs": repairs, "newRunIds": new_ids,
                    "fakeSteps": steps, "cutAfterFailure": cut_after_failure
                }),
            );
            equal(
                w,
                "the journal shows one static attempt and no dry run",
                json!(starts),
                json!(["snapshot 0", "static 0"]),
            )?;
            w.assertion("the journal records no repair".into(), repairs.is_empty())?;
            equal(w, "there is no child run", json!(new_ids), json!([id]))?;
            equal(
                w,
                "the fake model received no requests",
                json!(steps),
                json!([]),
            )?;
        }
    }

    let earlier = names(&flows)?;
    fs::write(&script, "def broken(:\n")?;
    let shadow = w.dir.join("py_compile.py");
    fs::write(&shadow, "raise SystemExit(0)\n")?;
    settings["files"] = json!([shadow]);
    write_json(&args, &settings)?;
    let mut cut_env = tools.overrides().to_vec();
    cut_env.push((CUT, "ops-repair 0"));
    let (code, _) = ops(w, exe, None, "--args", &args_path, &cut_env)?;
    w.assertion(
        "a real syntax error reaches the repair gate".into(),
        code == 75,
    )?;
    let created = new_names(&flows, &earlier)?;
    let id = first_name(&created)?;
    let rows = events(&flows.join(id))?;
    let checks = &event(&rows, "ops-done", Some("static 0"))?["result"]["checks"];
    let check = checks
        .as_array()
        .and_then(|checks| checks.last())
        .unwrap_or(&Value::Null);
    let repairs: Vec<_> = rows
        .iter()
        .filter(|event| event["kind"] == "ops-repair")
        .collect();
    observe(
        w,
        observations,
        "isolatedCompilerAtRepairGate",
        json!({
            "runId": id, "lastCheck": check, "repairs": repairs
        }),
    );
    w.assertion(
        "the real compiler recorded the syntax error despite the snapshot's py_compile.py".into(),
        check["code"] == 1 && contains(&check["stderr"], "SyntaxError"),
    )?;
    equal(
        w,
        "the syntax error qualifies for a repair",
        json!(repairs.len()),
        json!(1),
    )
}

fn scoped_args(
    w: &World,
    f: &FlowWorld,
    interpreter: &str,
    tmp_name: &str,
    args_name: &str,
    extra: Value,
) -> io::Result<PathBuf> {
    let tmp = w.dir.join(tmp_name);
    let file = w.dir.join(args_name);
    fs::create_dir(&tmp)?;
    let mut settings = ops_settings(&f.repo.join(SCRIPT), &tmp, interpreter, true);
    settings["repo"] = json!(f.repo);
    settings["sudo"] = json!(["sudo", interpreter, "{script}"]);
    settings["models"] = json!({
        "expertWriter": {"candidates": [{"provider": "codex", "model": "scoped-writer"}]},
        "reviewer": {"candidates": [{"provider": "codex", "model": "scoped-reviewer"}]}
    });
    settings.as_object_mut().unwrap().extend(
        extra
            .as_object()
            .ok_or_else(|| io::Error::other("expected ops options object"))?
            .clone(),
    );
    write_json(&file, &settings)?;
    Ok(file)
}

fn answer_repair(
    f: &FlowWorld,
    path: &str,
    original: &str,
    fixed: &str,
    summary: &str,
) -> io::Result<()> {
    f.answer(
        "write",
        &FlowWorld::patch(vec![f.modify_from(path, original, fixed)?], summary),
    )
}

fn assert_steps(
    w: &mut World,
    observations: &mut Observations,
    f: &FlowWorld,
    message: &str,
) -> io::Result<()> {
    let steps = f.steps()?;
    observe(w, observations, "fakeSteps", json!(steps));
    equal(w, message, json!(steps), json!(["write", "review 1"]))
}

fn scoped_repair(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let tools = Tools::build(&w.root)?;
    let script = f.repo.join(SCRIPT);
    let data = f.repo.join("src/payload.json");
    let settings = f.repo.join("src/settings.py");
    let synthetic_value = "synthetic-local-payload-67291";
    let synthetic_setting = "synthetic-local-region-48261";
    fs::write(&script, ORIGINAL)?;
    write_json(&data, &json!({"value": synthetic_value}))?;
    fs::write(&settings, format!("REGION = '{synthetic_setting}'\n"))?;
    git(
        &f.repo,
        &["add", SCRIPT, "src/payload.json", "src/settings.py"],
    )?;
    fixture_commit(&f.repo, &["-q", "-m", "add fixture"])?;
    answer_repair(&f, SCRIPT, ORIGINAL, FIXED, "repair the operator check")?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    let interpreter = python(&w.root)?;
    let args = scoped_args(
        w,
        &f,
        interpreter,
        "ops snapshots",
        "ops-args.json",
        json!({"files": [data, settings]}),
    )?;
    let args_path = path_arg(&args);
    let plain_env = tools.overrides();
    let mut cut_env = plain_env.to_vec();
    cut_env.push((CUT, "submit write"));
    let (code, _) = ops(w, exe, Some(&f.repo), "--args", &args_path, &cut_env)?;
    w.assertion(
        "cut after the child submitted its writer".into(),
        code == 75,
    )?;
    let parent_flows = flows(w);
    let ids = names(&parent_flows)?;
    let parent = parent_id(&parent_flows, &ids)?;
    let rows = events(&parent_flows.join(&parent))?;
    let repair = event(&rows, "ops-repair", None)?;
    observe(
        w,
        observations,
        "repairClaimAfterSubmit",
        json!({
            "parentRunId": parent, "repair": repair
        }),
    );
    equal(
        w,
        "the child claim contains only the named script",
        repair["args"]["files"].clone(),
        json!([SCRIPT]),
    )?;

    let snapshot = &event(&rows, "ops-done", Some("snapshot 0"))?["result"]["snapshot"];
    let snapshot_root = snapshot_dir(w, snapshot)?;
    let files = snapshot["files"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing snapshot files"))?;
    for (name, value, message) in [
        (
            "payload.json",
            synthetic_value,
            "data remains in the checked snapshot",
        ),
        (
            "settings.py",
            synthetic_setting,
            "Python settings remain in the checked snapshot",
        ),
    ] {
        let listed = files.iter().any(|file| file["name"] == name);
        let contents = if listed {
            Some(fs::read_to_string(snapshot_root.join(name))?)
        } else {
            None
        };
        observe(
            w,
            observations,
            "checkedCompanion",
            json!({
                "snapshot": snapshot, "file": name, "contents": contents
            }),
        );
        w.assertion(
            message.into(),
            contents.is_some_and(|text| text.contains(value)),
        )?;
    }

    let (code, result) = ops(w, exe, Some(&f.repo), "--resume", &parent, &plain_env)?;
    equal(
        w,
        "approved repair receives a fresh successful check",
        json!([
            code,
            result["ready"],
            result["dry"]["stdout"].as_str().map(str::trim)
        ]),
        json!([0, true, "repaired"]),
    )?;
    let child_id = field(repair, "child")?;
    let child = read_json(&parent_flows.join(child_id).join("run.json"))?;
    let models = json!([
        child["pair"]["expertWriter"]["model"],
        child["pair"]["reviewer"]["model"]
    ]);
    observe(
        w,
        observations,
        "resumedChildModels",
        json!({"childRunId": child_id, "models": models}),
    );
    equal(
        w,
        "both role overrides reach independent models",
        models,
        json!(["scoped-writer", "scoped-reviewer"]),
    )?;
    assert_steps(
        w,
        observations,
        &f,
        "resume does not submit a second writer call",
    )?;
    let turns = FlowWorld::journal(&w.codex.join("fake-turns.jsonl"))?;
    let prompt = turns
        .iter()
        .find(|turn| turn["step"] == "write")
        .and_then(|turn| turn["prompt"].as_str());
    observe(w, observations, "writerPromptAfterResume", json!(prompt));
    w.assertion(
        "writer request excludes the local data value".into(),
        prompt.is_some_and(|prompt| !prompt.contains(synthetic_value)),
    )?;
    w.assertion(
        "writer request excludes the Python settings companion".into(),
        prompt.is_some_and(|prompt| {
            !prompt.contains(synthetic_setting) && !prompt.contains("settings.py")
        }),
    )?;

    let selected_world = w.next_fixture("flow-ops-script-selected-repair")?;
    let mut primary_world = std::mem::replace(w, selected_world);
    selected_repair(w, exe, observations, &tools, interpreter)?;
    primary_world.commands = std::mem::take(&mut w.commands);
    primary_world.assertions = std::mem::take(&mut w.assertions);
    *w = primary_world;

    fs::write(&script, ORIGINAL)?;
    git(&f.repo, &["add", SCRIPT])?;
    fixture_commit(&f.repo, &["-q", "-m", "new failing check"])?;
    let earlier = names(&parent_flows)?;
    let mut cut_env = plain_env.to_vec();
    cut_env.push((CUT, "code-package context"));
    let (code, _) = ops(w, exe, Some(&f.repo), "--args", &args_path, &cut_env)?;
    w.assertion("cut before child context is durable".into(), code == 75)?;
    let new_ids = new_names(&parent_flows, &earlier)?;
    let next_parent = parent_id(&parent_flows, &new_ids)?;
    let next_events = events(&parent_flows.join(&next_parent))?;
    let incomplete = field(event(&next_events, "ops-repair", None)?, "child")?;
    let (_, result) = ops(w, exe, Some(&f.repo), "--resume", &next_parent, &plain_env)?;
    w.assertion(
        "incomplete child initialization is unresolved".into(),
        result["status"] == "unresolved" && contains(&result["step"], incomplete),
    )?;
    let initialized = existing(&parent_flows.join(incomplete).join("initialized"))?;
    observe(
        w,
        observations,
        "incompleteChildAfterResume",
        json!({
            "parentRunId": next_parent, "childRunId": incomplete, "initialized": initialized
        }),
    );
    w.assertion("child is not published as resumable".into(), !initialized)?;
    assert_steps(
        w,
        observations,
        &f,
        "the incomplete child gate is not repeated",
    )?;

    let normalized = path_arg(&f.repo).replace('\\', "/");
    let folded = if cfg!(windows) {
        normalized.to_lowercase()
    } else {
        normalized
    };
    let claim_key: String = folded
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let claim_dir = w.home.join(".zodchi").join("packages").join(claim_key);
    fs::create_dir_all(&claim_dir)?;
    write_json(
        &claim_dir.join("other.json"),
        &json!({"label": "other", "status": "open", "files": [SCRIPT]}),
    )?;
    let (code, conflict) = ops(w, exe, Some(&f.repo), "--args", &args_path, &plain_env)?;
    equal(
        w,
        "a finished child claim refusal becomes an owner handoff",
        json!([code, conflict["status"]]),
        json!([2, "waiting"]),
    )?;
    let conflict_rows = events(&parent_flows.join(field(&conflict, "runId")?))?;
    let waiting = conflict_rows.iter().find(|row| row["kind"] == "waiting");
    observe(w, observations, "claimConflictJournal", json!(waiting));
    w.assertion("the handoff is journaled".into(), waiting.is_some())?;
    assert_steps(w, observations, &f, "a claim conflict makes no model call")?;

    *w = w.next_fixture("flow-ops-script-rejected-repair")?;
    rejected_repair(w, exe, observations, &tools, interpreter)?;
    *w = w.next_fixture("flow-ops-script-child-check-failure")?;
    child_check_failure(w, exe, observations, interpreter)
}

fn selected_repair(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    tools: &Tools,
    interpreter: &str,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let helper = f.repo.join("src/helper.py");
    let helper_original = "VALUE = 0\n";
    let helper_fixed = "VALUE = 1\n";
    fs::write(
        f.repo.join(SCRIPT),
        "from helper import VALUE\nraise SystemExit(0 if VALUE else 9)\n",
    )?;
    fs::write(&helper, helper_original)?;
    git(&f.repo, &["add", SCRIPT, "src/helper.py"])?;
    fixture_commit(&f.repo, &["-q", "-m", "add selected fixture"])?;
    answer_repair(
        &f,
        "src/helper.py",
        helper_original,
        helper_fixed,
        "repair helper",
    )?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    let args = scoped_args(
        w,
        &f,
        interpreter,
        "snapshots",
        "args.json",
        json!({"files": [helper], "repairFiles": [helper]}),
    )?;
    let (code, result) = ops(
        w,
        exe,
        Some(&f.repo),
        "--args",
        &path_arg(&args),
        &tools.overrides(),
    )?;
    let contents = fs::read_to_string(&helper)?;
    observe(
        w,
        observations,
        "selectedHelperAfterRepair",
        json!(contents),
    );
    equal(
        w,
        "repairFiles allows an eligible companion to be repaired",
        json!([code, result["ready"], contents]),
        json!([0, true, helper_fixed]),
    )?;
    let rows = events(&flows(w).join(field(&result, "runId")?))?;
    let repair = event(&rows, "ops-repair", None)?;
    observe(w, observations, "selectedHelperClaim", repair.clone());
    equal(
        w,
        "explicit companion joins the child claim",
        repair["args"]["files"].clone(),
        json!([SCRIPT, "src/helper.py"]),
    )
}

fn rejected_repair(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    tools: &Tools,
    interpreter: &str,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    fs::write(f.repo.join(SCRIPT), ORIGINAL)?;
    git(&f.repo, &["add", SCRIPT])?;
    fixture_commit(&f.repo, &["-q", "-m", "add failing fixture"])?;
    answer_repair(&f, SCRIPT, ORIGINAL, FIXED, "propose repair")?;
    f.answer(
        "review 1",
        &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
    )?;
    let args = scoped_args(w, &f, interpreter, "snapshots", "args.json", json!({}))?;
    let (code, handoff) = ops(
        w,
        exe,
        Some(&f.repo),
        "--args",
        &path_arg(&args),
        &tools.overrides(),
    )?;
    w.assertion(
        "a review at the round limit leaves the parent waiting for its child".into(),
        code == 2
            && handoff["status"] == "waiting-repair"
            && field(&handoff, "childRunId").is_ok()
            && contains(&handoff["next"], "Resolve or resume"),
    )?;
    let child_id = field(&handoff, "childRunId")?;
    let (code, child_status) = f.status(w, exe, child_id, &[])?;
    let child_status = child_status.unwrap_or(Value::Null);
    w.assertion(
        "the child asks the owner to resolve the review limit".into(),
        code == 0
            && child_status["status"] == "waiting"
            && child_status["reason"] == "review round limit"
            && contains(&child_status["question"], "After 1 review rounds")
            && contains(&child_status["question"], "close command")
            && contains(&child_status["answerForm"]["template"], "expert"),
    )?;
    let (code, closed) = f.command(
        w,
        exe,
        &[
            "close".into(),
            child_id.into(),
            "--reason".into(),
            "Owner stopped the repair".into(),
        ],
        &tools.overrides(),
    )?;
    w.assertion(
        "the owner closes the non-approved child".into(),
        code == 0 && closed.unwrap_or(Value::Null)["status"] == "closed",
    )?;
    let parent_id = field(&handoff, "runId")?;
    let (code, handoff) = ops(
        w,
        exe,
        Some(&f.repo),
        "--resume",
        parent_id,
        &tools.overrides(),
    )?;
    w.assertion(
        "a finished non-approved review hands control to the owner with its reason".into(),
        code == 2
            && handoff["status"] == "waiting"
            && field(&handoff, "childRunId").is_ok()
            && field(&handoff, "reason").is_ok(),
    )?;
    let dir = flows(w);
    let child_id = field(&handoff, "childRunId")?;
    let child = read_json(&dir.join(child_id).join("result.json"))?;
    let reason = [
        "reason",
        "question",
        "infra",
        "refused",
        "next",
        "stoppedAt",
        "verdict",
    ]
    .into_iter()
    .map(|key| &child[key])
    .find(|value| !value.is_null())
    .unwrap_or(&Value::Null);
    let rows = events(&dir.join(field(&handoff, "runId")?))?;
    let waiting = event(&rows, "waiting", None)?;
    observe(
        w,
        observations,
        "rejectedChildHandoff",
        json!({
            "childRunId": child_id, "childResult": child, "waiting": waiting
        }),
    );
    equal(
        w,
        "the response preserves the child diagnostic",
        handoff["reason"].clone(),
        reason.clone(),
    )?;
    equal(
        w,
        "the journal preserves the child diagnostic",
        waiting["reason"].clone(),
        reason.clone(),
    )?;
    assert_steps(
        w,
        observations,
        &f,
        "a rejected repair is not retried automatically",
    )
}

fn child_check_failure(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    interpreter: &str,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    fs::write(f.repo.join(SCRIPT), ORIGINAL)?;
    fs::create_dir_all(f.repo.join(".zodchi"))?;
    write_json(
        &f.repo.join(".zodchi/verify.json"),
        &json!({"checks": ["node -e 'process.exit(7)'"]}),
    )?;
    git(&f.repo, &["add", SCRIPT, ".zodchi/verify.json"])?;
    fixture_commit(&f.repo, &["-q", "-m", "add failing check fixture"])?;
    answer_repair(&f, SCRIPT, ORIGINAL, FIXED, "propose repair")?;
    let args = scoped_args(w, &f, interpreter, "snapshots", "args.json", json!({}))?;
    let (code, handoff) = ops(
        w,
        exe,
        Some(&f.repo),
        "--args",
        &path_arg(&args),
        &[("ZODCHI_BASH", "")],
    )?;
    let dir = flows(w);
    let child_id = field(&handoff, "childRunId")?;
    let (status_code, child) = f.status(w, exe, child_id, &[])?;
    let child = child.unwrap_or(Value::Null);
    let child_rows = events(&dir.join(child_id))?;
    let checks = event(&child_rows, "done", Some("checks 1"))?;
    let evidence = checks["result"]["evidence"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing child check evidence"))?;
    observe(
        w,
        observations,
        "childCheckFailureHandoff",
        json!({
            "childRunId": child_id, "childStatus": child, "checks": checks
        }),
    );
    w.assertion(
        "child check failure waits with evidence and uncommitted work".into(),
        code == 2
            && handoff["status"] == "waiting-repair"
            && status_code == 0
            && child["status"] == "waiting"
            && child["reason"] == "check fix limit"
            && contains(&child["question"], "project.checks #1 exit 7")
            && contains(&child["answerForm"]["template"], "fix <1..3>")
            && contains(
                &child["answerForm"]["template"],
                "direction: <one sentence>",
            )
            && evidence.len() == 1
            && evidence[0]["source"] == "project.checks"
            && evidence[0]["exitCode"] == 7
            && evidence[0]["log"]
                .as_str()
                .is_some_and(|path| Path::new(path).is_file())
            && fs::read_to_string(f.repo.join(SCRIPT))? == FIXED
            && !git(&f.repo, &["status", "--porcelain"])?.is_empty(),
    )?;
    let (code, closed) = f.command(
        w,
        exe,
        &[
            "close".into(),
            child_id.into(),
            "--reason".into(),
            "Owner stopped the failed check".into(),
        ],
        &[],
    )?;
    w.assertion(
        "the owner closes the child with failed checks".into(),
        code == 0 && closed.unwrap_or(Value::Null)["status"] == "closed",
    )?;
    let parent_id = field(&handoff, "runId")?;
    let (code, handoff) = ops(
        w,
        exe,
        Some(&f.repo),
        "--resume",
        parent_id,
        &[("ZODCHI_BASH", "")],
    )?;
    let rows = events(&dir.join(parent_id))?;
    w.assertion(
        "the parent hands the closed child back to the owner".into(),
        code == 2 && handoff["status"] == "waiting" && handoff["childRunId"] == child_id,
    )?;
    equal(
        w,
        "response preserves the owner's child-close reason",
        handoff["reason"].clone(),
        json!("Owner stopped the failed check"),
    )?;
    equal(
        w,
        "journal preserves the owner's child-close reason",
        event(&rows, "waiting", None)?["reason"].clone(),
        json!("Owner stopped the failed check"),
    )
}

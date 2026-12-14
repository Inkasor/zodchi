//! Black-box fixtures. Each run owns a new home, project, plugin store and Git config.
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0);
static STARTS: AtomicUsize = AtomicUsize::new(0);
pub fn starts() -> usize {
    STARTS.load(Ordering::Relaxed)
}

pub fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}
pub fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}
pub fn binary(name: &str) -> PathBuf {
    let gateway = name == "zodchi-gateway";
    let key = if gateway {
        "ZODCHI_E2E_GATEWAY"
    } else {
        "ZODCHI_E2E_ENGINE"
    };
    if let Some(p) = std::env::var_os(key) {
        let p = PathBuf::from(p);
        assert!(p.is_absolute() && p.is_file());
        return p;
    }
    if gateway {
        let local = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(exe(name));
        if local.is_file() {
            return local;
        }
    }
    let root = if gateway {
        source().join("gateway")
    } else {
        source()
    };
    for kind in ["release", "debug"] {
        let p = root.join("target").join(kind).join(exe(name));
        if p.is_file() {
            return p;
        }
    }
    panic!("Build {name} first");
}

pub fn put(path: impl AsRef<Path>, content: impl AsRef<[u8]>) {
    let p = path.as_ref();
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}
pub fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}
pub fn json_file(path: impl AsRef<Path>) -> Value {
    serde_json::from_str(&read(path)).expect("bad JSON file")
}

#[derive(Debug)]
pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}
impl Out {
    pub fn ok(&self) -> &Self {
        assert_eq!(
            self.code,
            0,
            "command failed: {}",
            self.stderr.chars().take(640).collect::<String>()
        );
        self
    }
    pub fn fail(&self) -> &Self {
        assert_ne!(self.code, 0, "expected refusal");
        self
    }
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).expect("stdout must be JSON")
    }
    pub fn ok_json(&self) -> Value {
        self.ok().json()
    }
    pub fn text(&self) -> &str {
        self.stdout.trim()
    }
}

pub fn execute(cmd: &mut Command, input: &[u8]) -> Out {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::piped())
        .spawn()
        .expect("cannot start program");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (status, out, err) = std::thread::scope(|s| {
        let read = |file: &mut dyn Read| {
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            String::from_utf8_lossy(&data).replace("\r\n", "\n")
        };
        let out = s.spawn(move || read(&mut stdout));
        let err = s.spawn(move || read(&mut stderr));
        s.spawn(move || {
            let _ = stdin.write_all(input);
        });
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > Duration::from_secs(150) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("command timed out");
            }
            std::thread::sleep(Duration::from_millis(8));
        };
        (status, out.join().unwrap(), err.join().unwrap())
    });
    Out {
        code: status.code().unwrap_or(-1),
        stdout: out,
        stderr: err,
    }
}

pub struct Lab {
    pub dir: PathBuf,
    pub repo: PathBuf,
    pub home: PathBuf,
    pub store: PathBuf,
    pub tools: PathBuf,
}
impl Lab {
    pub fn new() -> Self {
        let parent = fs::canonicalize(std::env::temp_dir()).expect("canonical scratch directory");
        // Windows runners can abbreviate TEMP via 8.3 names. Pass the same long
        // drive path to native programs and PowerShell, without a verbatim prefix.
        #[cfg(windows)]
        let parent = match parent.components().next() {
            Some(std::path::Component::Prefix(p))
                if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_)) =>
            {
                PathBuf::from(&parent.to_str().expect("Unicode test path")[4..])
            }
            _ => parent,
        };
        assert!(parent.is_absolute());
        let dir = parent.join(format!(
            "zodchi case {}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).expect("scratch collision");
        let f = Lab {
            repo: dir.join("repo"),
            home: dir.join("home"),
            store: dir.join("state"),
            tools: dir.join("tools"),
            dir,
        };
        for path in [&f.repo, &f.home, &f.store, &f.tools, &f.dir.join("tmp")] {
            fs::create_dir(path).unwrap();
        }
        f
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.repo.join(name)
    }
    pub fn write(&self, rel: &str, contents: impl AsRef<[u8]>) {
        put(self.path(rel), contents);
    }
    pub fn read(&self, rel: &str) -> String {
        read(self.path(rel))
    }
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut c = Command::new(program);
        c.current_dir(&self.repo).env_clear();
        for k in [
            "PATH",
            "PATHEXT",
            "OS",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
            "PSModulePath",
            "SystemRoot",
            "SystemDrive",
            "windir",
            "ComSpec",
            "LANG",
            "LC_ALL",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
        ] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        for k in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME"] {
            c.env(k, &self.home);
        }
        for k in ["TMPDIR", "TEMP", "TMP"] {
            c.env(k, self.dir.join("tmp"));
        }
        c.env("APPDATA", self.home.join("roaming"))
            .env("LOCALAPPDATA", self.home.join("local"))
            .env("ZODCHI_HOME", &self.store)
            .env("CODEX_HOME", self.home.join("codex"))
            .env("CLAUDE_CONFIG_DIR", self.home.join("claude"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.home.join("empty.config"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("NO_COLOR", "1")
            .env("TZ", "UTC");
        c
    }
    pub fn git(&self, args: &[&str]) -> String {
        let mut c = self.command("git");
        c.args([
            "-c",
            "user.name=Scenario",
            "-c",
            "user.email=scenario@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            // No delayed repository maintenance between the before/after snapshots.
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args);
        execute(&mut c, &[]).ok().text().to_owned()
    }
    pub fn init(&self) {
        self.git(&["init", "-q"]);
        self.git(&["config", "user.name", "Scenario"]);
        self.git(&["config", "user.email", "scenario@localhost"]);
        self.git(&["config", "core.autocrlf", "false"]);
    }
    pub fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "--allow-empty", "-qm", "fixture"]);
    }
    pub fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }
    pub fn clean(&self) {
        assert_eq!(self.git(&["status", "--porcelain"]), "");
    }
    pub fn tools_path(&self) -> OsString {
        let old = std::env::var_os("PATH").unwrap_or_default();
        std::env::join_paths(std::iter::once(self.tools.clone()).chain(std::env::split_paths(&old)))
            .unwrap()
    }
    pub fn minimal_path(&self) -> OsString {
        let path = std::env::var_os("PATH").unwrap();
        std::env::join_paths(["node", "git"].iter().map(|name| {
            std::env::split_paths(&path)
                .find(|p| p.is_absolute() && p.join(exe(name)).is_file())
                .expect("node and git required")
        }))
        .unwrap()
    }
    pub fn product(&self, program: impl AsRef<OsStr>) -> Command {
        let mut c = self.command(program);
        c.env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_CONFIG_NOSYSTEM");
        c
    }
    pub fn cli_cmd(&self, args: &[&str]) -> Command {
        let mut c = if let Some(prefix) = std::env::var_os("ZODCHI_E2E_PREFIX") {
            let location = PathBuf::from(prefix);
            if cfg!(windows) {
                let mut c = self.product("pwsh.exe");
                c.args(["-NoProfile", "-NonInteractive", "-File"])
                    .arg(location.join("zodchi.ps1"));
                c
            } else {
                self.product(location.join("bin/zodchi"))
            }
        } else {
            let entry = match args.first().copied() {
                Some("project") => "cycle.mjs",
                Some("onboard" | "doctor" | "recommend" | "install") => "tools.mjs",
                Some("marketing") => "marketing.mjs",
                _ => {
                    let mut c = self.product(binary("zodchi"));
                    c.args(args);
                    return c;
                }
            };
            let mut c = self.product("node");
            c.arg(source().join("scripts").join(entry));
            c
        };
        c.args(args);
        c
    }
    pub fn background(&self, cmd: &mut Command) -> std::process::Child {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        STARTS.fetch_add(1, Ordering::Relaxed);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
    pub fn launch(&self, cmd: &mut Command, input: &[u8]) -> Out {
        STARTS.fetch_add(1, Ordering::Relaxed);
        execute(cmd, input)
    }
    pub fn cli(&self, args: &[&str]) -> Out {
        self.launch(&mut self.cli_cmd(args), &[])
    }
    pub fn script(&self, name: &str, args: &[&str]) -> Out {
        let mut c = self.product("node");
        c.arg(source().join("scripts").join(name)).args(args);
        self.launch(&mut c, &[])
    }
    pub fn native(&self, args: &[&str]) -> Out {
        let mut c = self.product(binary("zodchi"));
        c.args(args);
        self.launch(&mut c, &[])
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.dir) {
            if !std::thread::panicking() {
                panic!("scratch cleanup failed: {e}");
            }
        }
    }
}

use std::collections::BTreeSet;
use std::sync::Mutex;
static PASSED: Mutex<Vec<(String, Vec<u16>, usize)>> = Mutex::new(Vec::new());
pub fn scenario(name: &str, ids: &[u16], body: impl FnOnce()) {
    assert!(!name.trim().is_empty() && !ids.is_empty());
    let before = starts();
    eprintln!("> {name}");
    body();
    let runs = starts() - before;
    assert!(runs > 0, "scenario without a product launch: {name}");
    PASSED
        .lock()
        .unwrap()
        .push((name.to_owned(), ids.to_vec(), runs));
}
pub fn partial(suite: &str) -> Value {
    let mut passed = PASSED.lock().unwrap_or_else(|e| e.into_inner());
    let rows = std::mem::take(&mut *passed);
    let count = rows.iter().map(|r| r.1.len()).sum::<usize>();
    serde_json::json!({"suite":suite,"contracts":count,"scenarios":rows,"failed":true})
}

pub fn report(suite: &str, expected: std::ops::RangeInclusive<u16>) -> Value {
    let mut rows = PASSED.lock().unwrap();
    let mut labels = BTreeSet::new();
    let mut contracts = BTreeSet::new();
    for (name, ids, _) in rows.iter() {
        assert!(labels.insert(name), "duplicate scenario {name}");
        for &id in ids {
            assert!(contracts.insert(id), "duplicate coverage {id} in {name}");
        }
    }
    assert_eq!(
        contracts,
        expected.collect(),
        "incomplete scenario suite {suite}"
    );
    let summary = serde_json::json!({"suite":suite,"contracts":contracts.len(),"scenarios":*rows});
    rows.clear();
    summary
}

// A local client speaks the gateway process protocol. Only this executable knows
// about the files below. The shipped CLI still chooses, invokes and verifies stages.
#[path = "codex_client.rs"]
pub mod codex_client;
#[path = "gateway_client.rs"]
pub mod gateway_client;
#[path = "plugin_client.rs"]
pub mod plugin_client;
pub fn actor() {
    use std::process::exit;
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|s| s == "app-server") {
        codex_client::run(&args);
    }
    if let Some(dir) = std::env::var_os("PROVIDER_FIXTURE") {
        gateway_client::provider(&args, Path::new(&dir));
    }
    if args.first().is_some_and(|a| a == "plugin") {
        plugin_client::run(&args);
    }
    if args == ["--version"] {
        println!("2.1.0");
        exit(0);
    }
    if let Some(name) = std::env::current_exe().unwrap().file_stem() {
        if name == "project-probe" {
            let log = Path::new(&args[0]);
            let mut stream = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
                .unwrap();
            writeln!(stream, "run").unwrap();
            let text = read("app/greet.js");
            let code = match args[1].as_str() {
                "greeting" => i32::from(!text.contains("'hi'")),
                "planned" | "alter-test" => {
                    let file = Path::new("checks/boundary.rs");
                    if !file.exists() || !read(file).contains("check_boundary") {
                        0
                    } else if args[1] == "alter-test" {
                        put(file, "rewritten");
                        0
                    } else {
                        i32::from(!text.contains("'hi'"))
                    }
                }
                "fatal-after-edit" => {
                    if text.contains("'hello'") {
                        1
                    } else {
                        127
                    }
                }
                "valid" => i32::from(!(text.contains("'hello'") || text.contains("'hi'"))),
                "reject" => {
                    if text.contains("'hi'") {
                        3
                    } else {
                        0
                    }
                }
                "literal" => {
                    put(log.with_extension("argv"), &args[2]);
                    0
                }
                "candidate" => {
                    put(
                        log.with_extension("cwd"),
                        std::env::current_dir().unwrap().to_str().unwrap(),
                    );
                    i32::from(!text.contains("'hi'"))
                }
                "tamper-other" | "tamper-new" | "tamper-self" | "tamper-added" => {
                    let path = match args[1].as_str() {
                        "tamper-other" => "app/other.js",
                        "tamper-new" => "extra.txt",
                        "tamper-added" => "app/added.js",
                        _ => "app/greet.js",
                    };
                    put(path, "tampered\n");
                    0
                }
                "timeout" => {
                    std::thread::sleep(Duration::from_secs(4));
                    0
                }
                code => code.parse().unwrap(),
            };
            if code != 0 {
                eprintln!("hidden-log-text");
            }
            exit(code)
        }
    }
    let Some(dir) = std::env::var_os("CLIENT_SANDBOX").map(PathBuf::from) else {
        return;
    };
    assert_eq!(args[0], "run");
    let arg = |key: &str| args[args.iter().position(|x| x == key).unwrap() + 1].as_str();
    let prompt = Path::new(arg("--prompt"));
    let role = match prompt.file_name().unwrap().to_str().unwrap() {
        "expert-scope-prompt.txt" => "scope",
        "expert-plan-prompt.txt" => "plan",
        "author-prompt.txt" => "author",
        "expert-review-prompt.txt" => "review",
        other => panic!("unexpected request {other}"),
    };
    let calls = dir.join("calls");
    let index = read(&calls).lines().filter(|s| *s == role).count();
    writeln!(
        fs::OpenOptions::new().append(true).open(calls).unwrap(),
        "{role}"
    )
    .unwrap();
    put(dir.join(format!("{role}-{index}.txt")), read(prompt));
    put(
        dir.join(format!("{role}-{index}.json")),
        serde_json::to_vec(&args).unwrap(),
    );
    let replies = json_file(dir.join(format!("{role}.json")));
    let replies = replies.as_array().unwrap();
    let value = replies
        .get(index)
        .or_else(|| replies.last())
        .expect("no reply");
    if let Some(code) = value.get("exit").and_then(Value::as_i64) {
        print!("{}", value["out"].as_str().unwrap_or(""));
        eprint!("{}", value["err"].as_str().unwrap_or(""));
        exit(code as i32)
    }
    if let Some(raw) = value.as_str() {
        print!("{raw}");
    } else {
        print!("{value}");
    }
    exit(0)
}
pub const GREET: &str = "export const greeting = 'hello';\n";
pub const PATCHED: &str = "export const greeting = 'hi';\n";
pub const OTHER: &str = "export const unused = 'UNUSED_OTHER_MARKER';\n";
pub const PROFILE: &str = "profiles/ok.json";
impl Lab {
    pub fn replies(&self, role: &str, values: &[Value]) {
        put(
            self.dir.join(format!("{role}.json")),
            serde_json::to_vec(values).unwrap(),
        );
    }
    pub fn calls(&self) -> Vec<String> {
        read(self.dir.join("calls"))
            .lines()
            .map(String::from)
            .collect()
    }
    pub fn prompt(&self, role: &str, n: usize) -> String {
        read(self.dir.join(format!("{role}-{n}.txt")))
    }
    pub fn client(&self) {
        let bin = std::env::current_exe().unwrap();
        fs::copy(&bin, self.tools.join(exe("project-probe"))).unwrap();
        for (name, data) in [
            ("goal.txt", "change the greeting\n"),
            ("roles.json", "{}"),
            ("calls", ""),
            ("runs", ""),
        ] {
            put(self.dir.join(name), data);
        }
        use serde_json::json;
        self.replies("scope",&[json!({"steps":["change greeting"],"files":["app/greet.js"],"create":[],"risk":false})]);
        self.replies("plan", &[json!({"steps":["do it"]})]);
        self.replies(
            "author",
            &[json!({"edits":[{"file":"app/greet.js","old":"'hello'","new":"'hi'"}]})],
        );
        self.replies("review", &[json!({"approved":true,"findings":[]})]);
    }
    pub fn checks(&self) -> usize {
        read(self.dir.join("runs")).lines().count()
    }
    pub fn probe(&self, name: &str, mode: &str) -> Value {
        serde_json::json!({"name":name,"argv":["project-probe",self.dir.join("runs"),mode],"timeoutMs":if mode=="timeout"{1000}else{60000}})
    }
    pub fn greeting(mode: &str) -> Self {
        let l = Self::new();
        l.client();
        l.write("app/greet.js", GREET);
        l.write("app/other.js", OTHER);
        l.write(PROFILE,serde_json::json!({"version":1,"name":"work","files":["app/greet.js","app/other.js"],"checks":[l.probe("greeting",mode)]}).to_string());
        l.init();
        l.commit();
        l
    }
    pub fn project_cmd(&self, args: &[&str]) -> Command {
        let mut c = self.cli_cmd(&[&["project"][..], args].concat());
        let bin = std::env::current_exe().unwrap();
        c.env("CLIENT_SANDBOX", &self.dir)
            .env("Z3_TRUSTED_ROOT", &self.repo)
            .env("ZODCHI_CLAUDE_BIN", &bin)
            .env("ZODCHI_CODEX_BIN", &bin)
            .env("Z3_PROVIDER", "claude")
            .env("Z3_MODEL", "sonnet")
            .env("Z3_EFFORT", "medium")
            .env("Z3_GATEWAY", bin)
            .env("ZODCHI_ROLES", self.dir.join("roles.json"))
            .env("PATH", self.tools_path());
        c
    }
    pub fn project(&self, args: &[&str]) -> Out {
        self.launch(&mut self.project_cmd(args), &[])
    }
    pub fn phase(&self, cmd: &str, flags: &[&str]) -> Out {
        let goal = self.dir.join("goal.txt");
        self.project(&[&[cmd, PROFILE, goal.to_str().unwrap()][..], flags].concat())
    }
}

// Some exported contracts intentionally return more detail than the user CLI can
// show. Capture those values in a second process after the CLI scenario. This
// client only serializes API results. It cannot satisfy the CLI launch counter.
impl Lab {
    pub fn api(&self, module: &str, method: &str, args: Value) -> Value {
        self.api_env(module, method, args, &[])
    }
    pub fn api_env(&self, module: &str, method: &str, args: Value, vars: &[(&str, &str)]) -> Value {
        assert!(module.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));
        let binary = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .filter(|p| p.is_absolute())
            .map(|p| p.join(exe("node")))
            .find(|p| p.is_file())
            .unwrap();
        let mut c = self.product(binary);
        for (name, value) in vars {
            c.env(name, value);
        }
        c.args(["--input-type=module","-e",r#"
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
const calls=[];
if(process.env.CAPTURE_CLIENT_CALLS==="1"){
 const {default:processes}=await import('node:child_process');
 const {syncBuiltinESMExports}=await import('node:module');
 for(const key of ['spawn','spawnSync','exec','execSync','execFile','execFileSync','fork']){
   processes[key]=(...values)=>{calls.push([key,values[0]]);throw Error('external program disabled');};
 }
 syncBuiltinESMExports();
}
const api=await import(pathToFileURL(process.argv[1]));
const args=JSON.parse(readFileSync(0,'utf8'),(_,v)=>{
 if(v?.__fixtureUndefined__)return Object.fromEntries(v.__fixtureUndefined__.map(k=>[k,undefined]));
 if(v?.__fixturePrototype__)return Object.create(v.__fixturePrototype__);
 const response=v?.__fixtureCall__;
 if(!response)return v;
 return (...args)=>{calls.push(args);
   if(response.paths)return response.paths[args[0]];
   if(response.throw)throw Object.assign(new Error(response.throw.message),response.throw);
   return response.return;
 };
});
try{
 const member=api[process.argv[2]];
 const result=typeof member==='function'?member(...args):member;
 const raw=await result;
 const value=raw instanceof Set?[...raw]:raw;
 const frozen=Object.fromEntries(Object.entries(value??{}).map(([k,v])=>[k,Object.isFrozen(v)]));
 const same=Object.keys(value??{}).filter(k=>Object.is(value[k],args[0]?.[k]));
 const elements=Object.fromEntries(Object.entries(value??{}).filter(([,v])=>Array.isArray(v)).map(([k,v])=>[k,v.map(Object.isFrozen)]));
 console.log(JSON.stringify({value,args,frozen,elements,same,calls,immutable:Object.isFrozen(value),async:result instanceof Promise}));
}catch(e){console.log(JSON.stringify({error:e.message,type:e.name,category:e.category,args,calls}));}
"#]).arg(source().join("scripts").join(format!("{module}.mjs"))).arg(method);
        execute(&mut c, args.to_string().as_bytes()).ok_json()
    }
}

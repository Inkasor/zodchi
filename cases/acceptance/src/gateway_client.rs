//! Real gateway processes over temporary journals with deterministic provider inputs.
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn worker() -> PathBuf {
    let file = exe("offline-worker");
    let compiled = std::env::current_exe().unwrap();
    for path in [
        compiled.parent().unwrap().join("examples").join(&file),
        source().join("gateway/target/debug/examples").join(&file),
    ] {
        if path.is_file() {
            return path;
        }
    }
    panic!("Build the offline-worker example first");
}
pub fn provider(args: &[String], dir: &Path) -> ! {
    let mode = dir.join("stream-mode");
    if mode.is_file() && args != ["auth", "status", "--json"] {
        stream(&read(mode));
    }
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
    let auth = args == ["auth", "status", "--json"];
    let name = if auth { "auth" } else { "answer" };
    put(dir.join(format!("{name}.args")), json!(args).to_string());
    put(dir.join(format!("{name}.stdin")), input);
    let names: Vec<_> = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .collect();
    put(dir.join(format!("{name}.env")), json!(names).to_string());
    let reply = fs::read(dir.join(format!("{name}.reply"))).unwrap();
    std::io::stdout().write_all(&reply).unwrap();
    std::process::exit(0)
}
fn stream(mode: &str) -> ! {
    use std::io::{stdin, stdout};
    let mib = 1024 * 1024;
    match mode {
        "blocked" => std::thread::sleep(std::time::Duration::from_secs(30)),
        "flood" => {
            let _ = stdout().write_all(&vec![b'#'; 5 * mib]);
            std::process::exit(0);
        }
        "duplex" | "failure" => {
            let chunk = "#".repeat(mib);
            if mode == "duplex" {
                print!("{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"{chunk}");
                stdout().flush().unwrap();
            }
            let mut input = Vec::new();
            stdin().read_to_end(&mut input).unwrap();
            if mode == "failure" {
                print!("################");
            } else if input.iter().all(|&b| b == b'i') {
                println!("{chunk}<received {}>\"}}", input.len());
                std::process::exit(0);
            }
        }
        _ => {}
    }
    std::process::exit(7)
}

pub fn success(text: &str) -> Value {
    json!({"type":"result","subtype":"success","is_error":false,"result":text})
}
pub fn claude() -> Value {
    json!({"provider":"claude","prompt":"prompt","images":[],"role":{"model":"sonnet","effort":"high","kind":"text","instructions":"","timeoutMin":1}})
}
pub fn decisions() -> Value {
    json!({"role":{"kind":"decisions","model":"gpt-6-luna","timeoutMin":5,"questions":[{"id":"a"},{"id":"b"}]},"prompt":"Which?","images":[],"credits":false,"paid":true,"resume":null})
}
pub fn image(index: u64, ext: &str, bytes: &[u8]) -> Value {
    json!({"index":index,"ext":ext,"bytes":bytes.len(),"sha256":sha(bytes)})
}
pub fn fake_key(n: u8) -> String {
    format!("sk-fixture_{n:022}")
}
pub fn reply(value: Value) -> String {
    format!("{value}\n200")
}

impl Lab {
    pub fn gateway() -> Lab {
        let l = Lab::new();
        put(l.store.join("flow.json"), r#"{"claudeExperts":true}"#);
        put(
            l.dir.join("auth.reply"),
            r#"{"loggedIn":true,"authMethod":"claude.ai"}"#,
        );
        put(l.dir.join("answer.reply"), success("OK").to_string());
        l.write(
            "sandbox.json",
            json!({"wire":reply(json!({"answers":[{},{}]}))}).to_string(),
        );
        l
    }
    // Supplemental measurements never count as a product start.
    pub fn observation(&self) -> Command {
        let mut cmd = self.command(worker());
        cmd.arg("observe").env("PATH", &self.tools);
        cmd
    }
    pub fn observe(&self, request: Value) -> Value {
        execute(&mut self.observation(), request.to_string().as_bytes()).ok_json()
    }
    pub fn gw(&self, args: &[&str]) -> Command {
        let mut c = self.command(binary("zodchi-gateway"));
        let client = std::env::current_exe().unwrap();
        c.args(args)
            .env("PATH", &self.tools)
            .env("PROVIDER_FIXTURE", &self.dir)
            .env("ZODCHI_CLAUDE_BIN", &client)
            .env("ZODCHI_CODEX_BIN", &client)
            .env("ZODCHI_ROLES", source().join("roles"))
            .env("ZODCHI_TEST_PRIVATE_ROOT", &self.dir);
        c
    }
    pub fn once(&self) -> Out {
        let input = json!({"provider":"claude","model":"sonnet","effort":"high","prompt":"prompt","timeout_ms":20000});
        self.launch(&mut self.gw(&["once"]), input.to_string().as_bytes())
    }
    pub fn job(&self, key: &str) -> PathBuf {
        let context = self.repo.canonicalize().unwrap();
        let digest = sha(context.to_string_lossy().as_bytes());
        self.store.join("local-jobs").join(&digest[..16]).join(key)
    }
    pub fn queue(&self, key: &str, request: &Value) {
        let data = request.to_string();
        let job = self.job(key);
        assert!(!job.join("job.json").exists(), "unique job key required");
        put(job.join("request.json"), &data);
        put(
            job.join("job.json"),
            json!({"key":key,"status":"queued","requestSha256":sha(data.as_bytes())}).to_string(),
        );
    }
    pub fn work_cmd(&self, key: &str, offline: bool) -> Command {
        let args = ["work", "--context", ".", "--key", key];
        if offline {
            let mut cmd = self.command(worker());
            cmd.args(args)
                .env("PATH", &self.tools)
                .env("ZODCHI_TEST_PRIVATE_ROOT", &self.dir)
                .env("OPENAI_API_KEY", fake_key(1))
                .env("ZODCHI_CLAUDE_BIN", self.tools.join("absent"))
                .env("ZODCHI_CODEX_BIN", self.tools.join("absent"));
            cmd
        } else {
            self.gw(&args)
        }
    }
    pub fn perform(&self, key: &str, request: &Value) -> Value {
        let offline = request["role"]["kind"] == "decisions";
        self.queue(key, request);
        self.launch(&mut self.work_cmd(key, offline), &[]).ok();
        json_file(self.job(key).join("final.json"))
    }
}

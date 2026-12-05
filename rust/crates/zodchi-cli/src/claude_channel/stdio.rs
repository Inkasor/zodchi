use super::{binding::LiveBinding, protocol, Endpoint, NativePackage};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    sync::mpsc,
    thread,
    time::Duration,
};
use zodchi_core::{config::Config, util::Result};

const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

struct Native;
impl NativePackage for Native {
    fn start(&mut self, args: &Value) -> Result<Value> {
        Ok(zodchi_flow::code_package::start_detached(args)?.result)
    }
    fn resume(&mut self, id: &str) -> Result<Value> {
        let args = vec![
            "code-package".into(),
            "--resume".into(),
            id.into(),
            "--detach".into(),
        ];
        Ok(zodchi_flow::cli(&args)?.result)
    }
}

enum Output {
    Control(Value),
    Tool(Value),
}

pub(crate) fn run() -> Result<()> {
    let home = Config::new(None)?.home;
    let binding = LiveBinding::from_host(&home)
        .or_else(|_| super::provision_original(&home, "unavailable"))?;
    let mut endpoint = Endpoint::open_tools_only(&binding)?;
    let (out, output) = mpsc::sync_channel::<Output>(32);
    let writer = thread::spawn(move || {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();
        for item in output {
            let frame = match item {
                Output::Control(frame) | Output::Tool(frame) => frame,
            };
            let result = writeln!(stdout, "{frame}").and_then(|_| stdout.flush());
            if result.is_err() {
                break;
            }
        }
    });
    let (requests, incoming) = mpsc::sync_channel::<(Value, Option<LiveBinding>)>(32);
    let mut lease = endpoint._lease.take().expect("endpoint lease");
    let mut lease_dir = binding.dir.clone();
    let worker_out = out.clone();
    let worker = thread::spawn(move || {
        let mut native = Native;
        for (request, accepted) in incoming {
            let current = accepted
                .as_ref()
                .filter(|binding| binding.validate().is_ok());
            let ready = current.is_some_and(|binding| {
                if binding.dir != lease_dir {
                    match binding.lease() {
                        Ok(next) => {
                            lease = next;
                            lease_dir = binding.dir.clone();
                        }
                        Err(_) => return false,
                    }
                }
                true
            });
            let reply = match current.filter(|_| ready) {
                Some(binding) => protocol::tool_call(binding, &request, &mut native),
                None => protocol::ToolReply::Denied(
                    json!({"jsonrpc":"2.0", "id":request["id"], "result":{
                        "isError":true, "content":[{"type":"text", "text":"Conversation unavailable. This tool call was denied before execution."}]
                    }}),
                ),
            };
            let reply = match reply {
                protocol::ToolReply::Denied(frame) => Output::Control(frame),
                protocol::ToolReply::Owner(frame) => Output::Tool(frame),
            };
            if worker_out.send(reply).is_err() {
                break;
            }
        }
        drop(lease);
    });
    let input = read_requests(&mut endpoint, &requests, &out);
    drop(requests);
    drop(out);

    let (done, drained) = mpsc::channel();
    thread::spawn(move || {
        let _ = worker.join();
        let _ = writer.join();
        let _ = done.send(());
    });
    if drained.recv_timeout(SHUTDOWN_GRACE).is_err() {
        // This command owns the stdio process. Keep the lease until process
        // termination cancels any blocked write and closes the lock handle.
        std::process::exit(i32::from(input.is_err()));
    }
    input.map_err(Into::into)
}

fn read_requests(
    endpoint: &mut Endpoint,
    requests: &mpsc::SyncSender<(Value, Option<LiveBinding>)>,
    out: &mpsc::SyncSender<Output>,
) -> io::Result<()> {
    let mut native = Native;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if let Ok(request) = serde_json::from_str::<Value>(&line) {
            if request["method"] == "tools/call"
                && endpoint.initialized
                && request.get("id").is_some()
            {
                if let Err(error) = requests.try_send((request, endpoint.binding.current().ok())) {
                    let (request, _) = match error {
                        mpsc::TrySendError::Full(request)
                        | mpsc::TrySendError::Disconnected(request) => request,
                    };
                    let response = json!({"jsonrpc":"2.0", "id":request["id"], "error":{"code":-32000, "message":"Operation queue unavailable"}});
                    if out.try_send(Output::Control(response)).is_err() {
                        break;
                    }
                }
            } else if let Some(response) = endpoint.receive(request, &mut native) {
                if out.try_send(Output::Control(response)).is_err() {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod claude_channel_tests {
    use super::*;
    use std::{
        io::Read,
        process::{Command, Stdio},
        time::Instant,
    };

    #[test]
    fn eof_releases_lease_with_undrained_stdout() {
        const CHILD: &str = "ZODCHI_CHANNEL_PIPE_FIXTURE";
        if std::env::var_os(CHILD).is_some() {
            run().unwrap();
            return;
        }

        let home = tempfile::tempdir().unwrap();
        let binding = super::super::provision_original(home.path(), "unavailable").unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
            .env(CHILD, "1")
            .env("ZODCHI_HOME", home.path())
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, r#"{{"method":"ping","id":"ready"}}"#).unwrap();
        let id = "x".repeat(4 * 1024 * 1024);
        writeln!(stdin, r#"{{"method":"ping","id":"{id}"}}"#).unwrap();
        let lease_held = Endpoint::open(&binding).is_err();
        drop(stdin);

        let deadline = Instant::now() + SHUTDOWN_GRACE + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("stdio endpoint remained alive after EOF");
            }
            thread::sleep(Duration::from_millis(25));
        };
        assert!(status.success());
        assert!(lease_held);
        Endpoint::open(&binding).unwrap();
        let mut output = String::new();
        child.stdout.unwrap().read_to_string(&mut output).unwrap();
        assert!(output.contains(r#""id":"ready""#));
        assert!(output.len() < id.len());
    }
}

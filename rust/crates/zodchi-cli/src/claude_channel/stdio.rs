use super::{binding::LiveBinding, protocol, Endpoint, NativePackage};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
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
    Notice(
        Value,
        zodchi_flow::journal::owner_delivery::Notice,
        mpsc::Sender<()>,
    ),
}

pub(crate) fn run() -> Result<()> {
    let home = Config::new(None)?.home;
    let binding = LiveBinding::from_host(&home)
        .or_else(|_| super::provision_original(&home, "unavailable"))?;
    let mut endpoint = Endpoint::open(&binding)?;
    let (out, output) = mpsc::sync_channel::<Output>(32);
    let writer_binding = binding.clone();
    let writer = thread::spawn(move || {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();
        for item in output {
            let (frame, ack) = match item {
                Output::Control(frame) => (frame, None),
                Output::Tool(frame) => {
                    if writer_binding.validate().is_err() {
                        continue;
                    }
                    (frame, None)
                }
                Output::Notice(frame, notice, ack) => {
                    if writer_binding.validate().is_err()
                        || super::delivery::mark_possible(&writer_binding, &notice).is_err()
                    {
                        let _ = ack.send(());
                        continue;
                    }
                    (frame, Some(ack))
                }
            };
            let result = writeln!(stdout, "{frame}").and_then(|_| stdout.flush());
            if let Some(ack) = ack {
                let _ = ack.send(());
            }
            if result.is_err() {
                break;
            }
        }
    });
    let (requests, incoming) = mpsc::sync_channel::<Value>(32);
    let worker_binding = binding.clone();
    let worker_out = out.clone();
    let worker = thread::spawn(move || {
        let mut native = Native;
        for request in incoming {
            let reply = match protocol::tool_call(&worker_binding, &request, &mut native) {
                protocol::ToolReply::Denied(frame) => Output::Control(frame),
                protocol::ToolReply::Owner(frame) => Output::Tool(frame),
            };
            if worker_out.send(reply).is_err() {
                break;
            }
        }
    });
    let running = Arc::new(AtomicBool::new(true));
    let initialized = Arc::new(AtomicBool::new(false));
    let polling = Arc::clone(&running);
    let poll_initialized = Arc::clone(&initialized);
    let poll_binding = binding.clone();
    let poll_out = out.clone();
    let poller = thread::spawn(move || {
        while polling.load(Ordering::Acquire) {
            if poll_initialized.load(Ordering::Acquire) {
                let _ = super::delivery::poll(&poll_binding, |frame, notice| {
                    let (ack, received) = mpsc::channel();
                    poll_out
                        .try_send(Output::Notice(frame.clone(), notice.clone(), ack))
                        .map_err(|_| {
                            io::Error::new(io::ErrorKind::WouldBlock, "channel unavailable")
                        })?;
                    received.recv().map_err(|_| {
                        io::Error::new(io::ErrorKind::BrokenPipe, "writer unavailable")
                    })
                });
            }
            thread::park_timeout(Duration::from_secs(1));
        }
    });
    let input = read_requests(&mut endpoint, &initialized, &requests, &out);
    running.store(false, Ordering::Release);
    poller.thread().unpark();
    drop(requests);
    drop(out);

    let (done, drained) = mpsc::channel();
    thread::spawn(move || {
        let _ = worker.join();
        let _ = poller.join();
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
    initialized: &AtomicBool,
    requests: &mpsc::SyncSender<Value>,
    out: &mpsc::SyncSender<Output>,
) -> io::Result<()> {
    let mut native = Native;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if let Ok(request) = serde_json::from_str::<Value>(&line) {
            if request["method"] == "notifications/initialized" {
                initialized.store(true, Ordering::Release);
            }
            if request["method"] == "tools/call"
                && endpoint.initialized
                && request.get("id").is_some()
            {
                if let Err(error) = requests.try_send(request) {
                    let request = match error {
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

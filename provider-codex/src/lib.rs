mod find;
mod talk;
mod turn;

pub use find::{candidates, find, System};

use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use talk::{Exchange, Link};
use zodchi_contract::{
    Answer, Client, Event, Failure, FailureKind as K, Limits, Request, Spent, Usage,
};
use zodchi_proc as proc;

pub trait Wire {
    fn send(&mut self, line: &[u8]) -> io::Result<()>;
    fn line(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>>;
}

pub struct Setup {
    pub cwd: PathBuf,
    pub web: bool,
    pub line: usize,
    pub total: usize,
}

pub struct Codex<W> {
    link: Link<W>,
    cwd: PathBuf,
    web: bool,
    first: Option<Request>,
    thread: String,
    fast: Option<bool>,
    previous: Option<Usage>,
    closed: bool,
    image: bool,
}

impl<W: Wire> Codex<W> {
    pub fn new(wire: W, setup: Setup) -> Self {
        Self {
            link: Link::new(wire, setup.line, setup.total),
            cwd: setup.cwd,
            web: setup.web,
            first: None,
            thread: String::new(),
            fast: None,
            previous: None,
            closed: false,
            image: false,
        }
    }
}

impl<W: Wire> Codex<W> {
    pub fn image(wire: W, setup: Setup) -> Self {
        Self {
            image: true,
            ..Self::new(wire, setup)
        }
    }
}

impl<W: Wire> Client for Codex<W> {
    fn ask(
        &mut self,
        request: &Request,
        cancel: &AtomicBool,
        note: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        let started = Instant::now();
        if self.closed {
            return Err(failure(K::Closed, "Codex conversation"));
        }

        // Only a complete answer makes the conversation reusable.
        self.closed = true;
        let parts = request.parts();
        let mut exchange = Exchange::new(
            &mut self.link,
            cancel,
            note,
            started,
            parts.timeout,
            self.previous,
            self.image,
        );
        let result = (|| {
            exchange.check()?;
            if parts.web != self.web || self.image != request.generates_image() {
                return Err(K::Unsupported);
            }
            if let Some(first) = &self.first {
                request.continues(first).map_err(|_| K::Unsupported)?;
            } else {
                let limits = Limits {
                    text: usize::MAX,
                    images: usize::MAX,
                    image_bytes: usize::MAX,
                    timeout: parts.timeout,
                };
                if !self.image {
                    self.first =
                        Some(Request::new(parts.clone(), limits).map_err(|_| K::Unsupported)?);
                }
                let cwd = self.cwd.to_str().ok_or(K::Unsupported)?;
                let (thread, fast) = exchange.open(parts, cwd, request.window)?;
                self.thread = thread;
                self.fast = fast;
            }
            if self.image {
                let caps =
                    exchange.call("modelProvider/capabilities/read", serde_json::json!({}))?;
                if caps.get("imageGeneration").and_then(|v| v.as_bool()) != Some(true) {
                    return Err(K::Unsupported);
                }
            }
            exchange.turn(request, &self.thread, self.fast)
        })();

        match result {
            Ok(answer) => {
                self.previous = Some(exchange.total());
                self.closed = self.image;
                Ok(answer)
            }
            Err(kind) => Err(exchange.failure(kind)),
        }
    }
}

fn failure(kind: K, place: &str) -> Failure {
    let (reason, next) = match kind {
        K::Missing => (
            "The native Codex executable is unavailable",
            "Install Codex or specify its absolute executable path",
        ),
        K::Auth => (
            "Codex rejected the account credentials",
            "Sign in to Codex with ChatGPT",
        ),
        K::Limited => (
            "Codex reported a usage or rate limit",
            "Check the account limits before starting another conversation",
        ),
        K::Safety => (
            "Codex declined the request for safety reasons",
            "Review the request and its safety requirements",
        ),
        K::Unsupported => (
            "Codex cannot confirm the requested conversation settings",
            "Check the model, permissions and conversation settings",
        ),
        K::Timeout => (
            "The Codex request exceeded its time limit",
            "Check the time limit and the status of the request",
        ),
        K::Cancelled => (
            "The Codex request was cancelled",
            "Check the request status before starting another conversation",
        ),
        K::Interrupted => (
            "Codex interrupted the turn",
            "Check the turn status before starting another conversation",
        ),
        K::Closed => (
            "The Codex conversation is closed or unavailable",
            "Check the Codex installation and process status",
        ),
        K::Protocol => (
            "A Codex frame is invalid or exceeds the conversation limits",
            "Check the app-server version and message limits",
        ),
        K::Refused => (
            "Codex refused the request",
            "Review the request and the Codex account settings",
        ),
        K::Image => (
            "Codex cannot accept the image",
            "Check the image format and size",
        ),
    };
    Failure {
        kind,
        place: place.into(),
        reason: reason.into(),
        next: next.into(),
        spent: Spent::No,
        usage: None,
    }
}

pub fn image_arguments() -> Vec<String> {
    settings(false, true)
}

pub fn arguments(web: bool) -> Vec<String> {
    settings(web, false)
}

fn settings(web: bool, image: bool) -> Vec<String> {
    let mut args = vec!["app-server".to_owned()];
    let mode = if web { "live" } else { "disabled" };
    for setting in [
        r#"approval_policy="never""#,
        r#"sandbox_mode="read-only""#,
        r#"forced_login_method="chatgpt""#,
        r#"model_provider="openai""#,
        "notify=[]",
        "project_doc_max_bytes=0",
        &format!("web_search=\"{mode}\""),
    ] {
        args.extend(["-c".into(), setting.into()]);
    }
    for name in [
        "shell_tool",
        "unified_exec",
        "apps",
        "hooks",
        "multi_agent",
        "goals",
        "browser_use",
        "browser_use_external",
        "computer_use",
        "remote_plugin",
        "memories",
        "plugins",
        "skill_search",
        "sleep_tool",
        "in_app_browser",
        "in_app_local_automation",
        "guardian_approval",
        "mentions_v2",
        "image_generation",
        "shell_snapshot",
        "skill_mcp_dependency_install",
        "plugin_discovery_prefetch",
        "context_management",
    ] {
        let enabled = image && name == "image_generation";
        args.extend(["-c".into(), format!("features.{name}={enabled}")]);
    }
    args
}

pub fn environment() -> &'static [&'static str] {
    &[
        "PATH",
        "SYSTEMROOT",
        "SYSTEMDRIVE",
        "WINDIR",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "HOME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "https_proxy",
        "http_proxy",
        "all_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "CODEX_HOME",
        "CODEX_SQLITE_HOME",
    ]
}

fn inherited(name: &OsStr) -> bool {
    environment().iter().any(|allowed| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(OsStr::new(allowed))
        } else {
            name == OsStr::new(allowed)
        }
    })
}

struct ProcessWire<'a, 'b>(&'a mut proc::Talk<'b>);

impl Wire for ProcessWire<'_, '_> {
    fn send(&mut self, line: &[u8]) -> io::Result<()> {
        self.0.send(line)
    }

    fn line(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>> {
        self.0.line(limit)
    }
}

struct SessionClient<'a, W> {
    client: Codex<W>,
    cancel: &'a AtomicBool,
}

impl<W: Wire> Client for SessionClient<'_, W> {
    fn ask(
        &mut self,
        request: &Request,
        cancel: &AtomicBool,
        note: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        let mut answer = self.client.ask(request, cancel, note);
        if let Err(fault) = &mut answer {
            // The raised session flag stops the program, so the turn sees only a closed pipe.
            if fault.kind == K::Closed && self.cancel.load(Ordering::Acquire) {
                let told = failure(K::Cancelled, &fault.place);
                fault.kind = told.kind;
                fault.reason = told.reason;
                fault.next = told.next;
            }
        }
        answer
    }
}

#[allow(clippy::result_large_err)]
pub fn session<T>(
    program: &Path,
    setup: Setup,
    limits: proc::Limits,
    cancel: &AtomicBool,
    body: impl FnOnce(&mut dyn Client) -> T,
) -> Result<T, Failure> {
    launch(program, setup, limits, cancel, false, body)
}

#[allow(clippy::result_large_err)]
pub fn image_session<T>(
    program: &Path,
    setup: Setup,
    limits: proc::Limits,
    cancel: &AtomicBool,
    body: impl FnOnce(&mut dyn Client) -> T,
) -> Result<T, Failure> {
    launch(program, setup, limits, cancel, true, body)
}

#[allow(clippy::result_large_err)]
fn launch<T>(
    program: &Path,
    setup: Setup,
    limits: proc::Limits,
    cancel: &AtomicBool,
    image: bool,
    body: impl FnOnce(&mut dyn Client) -> T,
) -> Result<T, Failure> {
    let settings = if image {
        image_arguments()
    } else {
        arguments(setup.web)
    };
    let args: Vec<_> = settings.iter().map(OsStr::new).collect();
    let names: Vec<_> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| !inherited(name))
        .collect();
    let remove: Vec<_> = names.iter().map(|name| name.as_os_str()).collect();
    let program = proc::Program {
        path: program,
        args: &args,
        cwd: &setup.cwd,
        remove: &remove,
        set: &[],
    };
    let client_setup = Setup {
        cwd: setup.cwd.clone(),
        ..setup
    };
    proc::talk(program, limits, cancel, |mut handle| {
        handle.tick(Duration::from_millis(50));
        let result = {
            let mut client = SessionClient {
                client: if image {
                    Codex::image(ProcessWire(&mut handle), client_setup)
                } else {
                    Codex::new(ProcessWire(&mut handle), client_setup)
                },
                cancel,
            };
            body(&mut client)
        };
        // Shutdown cannot invalidate an answer already delivered to the caller.
        let _ = handle.finish();
        result
    })
    .map_err(|fault| {
        let kind = if fault.kind() == proc::Kind::Missing {
            K::Missing
        } else {
            K::Closed
        };
        failure(kind, "Codex app-server launch")
    })
}

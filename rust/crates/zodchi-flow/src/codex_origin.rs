mod worker;

use std::{
    cell::RefCell,
    env, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use zodchi_core::{
    process::Ran,
    util::{GatewayError, Result},
};
use zodchi_flow_engine::journal::{
    owner_delivery::{self, DispatchReport, Host, Owner},
    Journal,
};

const ROUTE: &str = "codex-origin-v1.json";
#[derive(Clone, Copy)]
pub(super) struct HostInput<'a> {
    pub(super) thread_id: &'a str,
    pub(super) profile: &'a Path,
    pub(super) client: &'a Path,
    pub(super) cwd: &'a Path,
}
#[allow(
    dead_code,
    reason = "reserved for a future attested host and exercised by frozen tests"
)]
#[derive(Clone, Copy)]
pub(super) enum Proof {
    Hints,
    OptIn,
    Attested,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    schema_version: u32,
    run_id: String,
    thread_id: String,
    client: PathBuf,
    profile: PathBuf,
    cwd: PathBuf,
}
thread_local! { static ROUTE_SCOPE: RefCell<Option<Route>> = const { RefCell::new(None) }; }
struct Restore(Option<Route>);
impl Drop for Restore {
    fn drop(&mut self) {
        ROUTE_SCOPE.with(|v| *v.borrow_mut() = self.0.take());
    }
}
fn error() -> GatewayError {
    GatewayError("Invalid or unauthorized Codex origin route.".into())
}
fn canonical(path: &Path, directory: bool) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(error());
    }
    let path = path.canonicalize().map_err(|_| error())?;
    if path.to_str().is_none() {
        return Err(error());
    }
    if if directory {
        !path.is_dir()
    } else {
        !path.is_file()
    } {
        return Err(error());
    }
    #[cfg(windows)]
    if !directory
        && !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(error());
    }
    #[cfg(unix)]
    if !directory {
        use std::os::unix::fs::PermissionsExt;
        if path.metadata().map_err(|_| error())?.permissions().mode() & 0o111 == 0 {
            return Err(error());
        }
    }
    Ok(path)
}
fn route(input: HostInput<'_>) -> Result<Route> {
    let thread = input.thread_id;
    if thread.len() != 36
        || !thread.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
            }
        })
    {
        return Err(error());
    }
    Ok(Route {
        schema_version: 1,
        run_id: String::new(),
        thread_id: thread.into(),
        client: canonical(input.client, false)?,
        profile: canonical(input.profile, true)?,
        cwd: canonical(input.cwd, true)?,
    })
}
pub(super) fn start<T>(
    input: HostInput<'_>,
    proof: Proof,
    native_start: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if matches!(proof, Proof::Hints) {
        return native_start();
    }
    let route = route(input)?;
    let owner = Owner::new(Host::Codex, &route.thread_id)?;
    let old = ROUTE_SCOPE.with(|v| v.replace(Some(route)));
    let _restore = Restore(old);
    owner_delivery::with_package_owner(&owner, native_start)
}
pub(super) fn pin_launch(home: &Path, id: &str) -> Result<bool> {
    let Some(mut route) = ROUTE_SCOPE.with(|v| v.borrow().clone()) else {
        return Ok(false);
    };
    let owner = Owner::new(Host::Codex, &route.thread_id)?;
    owner_delivery::resume_owned(home, id, &owner, |_| Ok(()))?;
    let (journal, _) = Journal::open(home, id)?;
    route.run_id = id.into();
    if journal.file(ROUTE).exists() {
        if read_route(&journal, id, &owner)? != route {
            return Err(error());
        }
    } else {
        journal.write_value(ROUTE, &serde_json::json!({"schemaVersion": route.schema_version, "runId": route.run_id, "threadId": route.thread_id, "client": route.client, "profile": route.profile, "cwd": route.cwd}))?;
    }
    Ok(true)
}
fn read_route(journal: &Journal, id: &str, owner: &Owner) -> Result<Route> {
    let value = journal.read_value(ROUTE).ok_or_else(error)?;
    let object = value
        .as_object()
        .filter(|v| v.len() == 6)
        .ok_or_else(error)?;
    let field = |name: &str| {
        object
            .get(name)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(error)
    };
    let route = Route {
        schema_version: object
            .get("schemaVersion")
            .and_then(serde_json::Value::as_u64)
            .filter(|&v| v == 1)
            .ok_or_else(error)? as u32,
        run_id: field("runId")?.into(),
        thread_id: field("threadId")?.into(),
        client: field("client")?.into(),
        profile: field("profile")?.into(),
        cwd: field("cwd")?.into(),
    };
    let validated = self::route(HostInput {
        thread_id: &route.thread_id,
        profile: &route.profile,
        client: &route.client,
        cwd: &route.cwd,
    })?;
    if route.schema_version != 1
        || route.run_id != id
        || route.thread_id != owner.conversation_id()
        || route.client != validated.client
        || route.profile != validated.profile
        || route.cwd != validated.cwd
    {
        return Err(error());
    }
    Ok(route)
}
fn bound(home: &Path, id: &str) -> Result<Option<(Journal, Owner, Route)>> {
    let (journal, run) = Journal::open(home, id)?;
    if run["workflow"] != "code-package" || run["ownerDelivery"]["host"] != "codex" {
        return Ok(None);
    }
    let thread = run["ownerDelivery"]["conversationId"]
        .as_str()
        .ok_or_else(error)?;
    let owner = Owner::new(Host::Codex, thread)?;
    owner_delivery::resume_owned(home, id, &owner, |_| Ok(()))?;
    let route = read_route(&journal, id, &owner)?;
    Ok(Some((journal, owner, route)))
}
pub(super) fn authorize_resume(
    home: &Path,
    id: &str,
    input: HostInput<'_>,
    proof: Proof,
) -> Result<()> {
    let Some((_, owner, pinned)) = bound(home, id)? else {
        return Ok(());
    };
    if matches!(proof, Proof::Hints) {
        return Err(error());
    }
    let caller = route(input)?;
    if caller.thread_id != pinned.thread_id
        || caller.profile != pinned.profile
        || caller.client != pinned.client
    {
        return Err(error());
    }
    owner_delivery::resume_owned(home, id, &owner, |_| Ok(()))
}
pub(super) fn with_host<T>(
    proof: Proof,
    f: impl FnOnce(HostInput<'_>, Proof) -> Result<T>,
) -> Result<T> {
    let thread = env::var("CODEX_THREAD_ID").map_err(|_| error())?;
    let profile = env::var_os("CODEX_HOME").ok_or_else(error)?;
    let client = env::var_os("CODEX_APP_RUNTIME_CLI_PATH").ok_or_else(error)?;
    let cwd = env::current_dir().map_err(|_| error())?;
    f(
        HostInput {
            thread_id: &thread,
            profile: Path::new(&profile),
            client: Path::new(&client),
            cwd: &cwd,
        },
        proof,
    )
}
pub(super) fn guard_resume(home: &Path, id: &str, opt_in: bool) -> Result<bool> {
    let is_bound = bound(home, id)?.is_some();
    if is_bound && !opt_in {
        return Err(error());
    }
    if opt_in {
        with_host(Proof::OptIn, |input, proof| {
            route(input)?;
            authorize_resume(home, id, input, proof)
        })?;
    }
    Ok(is_bound)
}
pub(super) fn tick(
    home: &Path,
    id: &str,
    run: impl FnMut(Command, &[u8], &Path, Duration) -> io::Result<Ran>,
    read: impl FnMut(&Path, &Path, &str) -> Option<Vec<String>>,
) -> Result<Option<DispatchReport>> {
    let Some((journal, owner, route)) = bound(home, id)? else {
        return Ok(None);
    };
    let mut transport = worker::Bridge {
        journal,
        owner,
        route,
        run,
        read,
    };
    owner_delivery::dispatch(home, id, &mut transport).map(Some)
}
pub(super) use worker::delivery_loop;

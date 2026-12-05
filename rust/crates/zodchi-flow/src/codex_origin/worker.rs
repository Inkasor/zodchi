use super::*;
use crate::codex_delivery::{self as adapter, Claim, Delivery, Evidence, Kind, Ledger, State};
use serde_json::json;
use zodchi_flow_engine::journal::owner_delivery::{
    LookupOutcome, Notice, NoticeKind, SendOutcome, Transport,
};

pub(super) struct Bridge<R, F> {
    pub(super) journal: Journal,
    pub(super) owner: Owner,
    pub(super) route: Route,
    pub(super) run: R,
    pub(super) read: F,
}
struct Grant<'a> {
    journal: &'a Journal,
    fresh: bool,
}
impl Ledger for Grant<'_> {
    fn claim(&mut self, _: &Delivery) -> std::result::Result<Claim, &'static str> {
        if !self.fresh {
            return Err("Delivery grant already used");
        }
        self.fresh = false;
        Ok(Claim::Fresh)
    }
    fn record_attempt(
        &mut self,
        delivery: &Delivery,
        state: State,
    ) -> std::result::Result<State, &'static str> {
        self.journal
            .write_value(
                &format!("codex-origin-attempt-{}.json", delivery.key.seq),
                &json!({"seq": delivery.key.seq, "state": format!("{state:?}")}),
            )
            .map_err(|_| "Cannot record delivery attempt")?;
        Ok(state)
    }
}
impl<R, F> Bridge<R, F> {
    fn prepare(&self, notice: &Notice) -> std::result::Result<Delivery, &'static str> {
        let (kind, label) = match notice.kind {
            NoticeKind::Question => (Kind::Question, "question"),
            NoticeKind::Stop => (Kind::Stopped, "stopped"),
            NoticeKind::Completion => (Kind::Finished, "finished"),
        };
        adapter::prepare(
            Some(adapter::VerifiedOrigin {
                authority: &self.route.thread_id,
                thread_id: Some(&self.route.thread_id),
                client: &self.route.client,
                cwd: &self.route.cwd,
            }),
            adapter::Notice {
                run_id: &notice.run_id,
                seq: notice.seq,
                kind,
                reason: if notice.kind == NoticeKind::Question {
                    label
                } else {
                    notice.text.as_deref().unwrap_or(label)
                },
                stage: label,
                question: if notice.kind == NoticeKind::Question {
                    notice.text.as_deref()
                } else {
                    None
                },
            },
        )
    }
}
impl<R, F> Transport for Bridge<R, F>
where
    R: FnMut(Command, &[u8], &Path, Duration) -> io::Result<Ran>,
    F: FnMut(&Path, &Path, &str) -> Option<Vec<String>>,
{
    fn send(&mut self, owner: &Owner, notice: &Notice) -> SendOutcome {
        if owner != &self.owner {
            return SendOutcome::Unknown;
        }
        if let Ok(delivery) = self.prepare(notice) {
            let mut grant = Grant {
                journal: &self.journal,
                fresh: true,
            };
            let profile = &self.route.profile;
            let thread = &self.route.thread_id;
            let client = &self.route.client;
            let run = &mut self.run;
            let _ = adapter::deliver(&delivery, &mut grant, |mut command, stdin, cwd, limit| {
                command
                    .env("CODEX_HOME", profile)
                    .env("CODEX_THREAD_ID", thread)
                    .env("CODEX_APP_RUNTIME_CLI_PATH", client);
                run(command, stdin, cwd, limit)
            });
        }
        SendOutcome::Unknown
    }
    fn lookup(&mut self, owner: &Owner, notice: &Notice) -> LookupOutcome {
        if owner != &self.owner {
            return LookupOutcome::Unknown;
        }
        let Ok(delivery) = self.prepare(notice) else {
            return LookupOutcome::Unknown;
        };
        let Some(inputs) = (self.read)(
            &self.route.client,
            &self.route.profile,
            &self.route.thread_id,
        ) else {
            return LookupOutcome::Unknown;
        };
        let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
        match adapter::observe(
            &delivery,
            State::Ambiguous,
            Evidence {
                authority: &self.route.thread_id,
                thread_id: &self.route.thread_id,
                user_inputs: &refs,
            },
        ) {
            Ok(State::Consumed) => LookupOutcome::Delivered,
            _ => LookupOutcome::Unknown,
        }
    }
}

pub(crate) struct DeliveryLoop {
    stop: std::sync::mpsc::Sender<()>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Drop for DeliveryLoop {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
pub(crate) fn delivery_loop(home: &Path, id: &str) -> Result<Option<DeliveryLoop>> {
    if bound(home, id)?.is_none() {
        return Ok(None);
    }
    let home = home.to_owned();
    let id = id.to_owned();
    let (stop, receiver) = std::sync::mpsc::channel();
    let handle = std::thread::Builder::new()
        .name("codex-origin-delivery".into())
        .spawn(move || {
            loop {
                let _ = tick(&home, &id, zodchi_core::process::run, |_, _, _| None);
                if receiver.recv_timeout(Duration::from_secs(1)).is_ok() {
                    break;
                }
            }
            let _ = tick(&home, &id, zodchi_core::process::run, |_, _, _| None);
        })
        .map_err(|_| error())?;
    Ok(Some(DeliveryLoop {
        stop,
        handle: Some(handle),
    }))
}

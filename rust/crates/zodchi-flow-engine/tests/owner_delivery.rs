use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};
use zodchi_flow_engine::{
    checks,
    journal::{
        owner_delivery::{
            dispatch, read, resume_owned, start_dispatcher, with_package_owner, DispatchReport,
            Host, LookupOutcome, Notice, NoticeKind, Owner, SendOutcome, Transport,
        },
        Journal,
    },
};

const DENIED: &str = "This package is not owned by this host conversation.";

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        Self(checks::temp_dir("test", "owner-delivery").unwrap())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        checks::remove(&self.0);
    }
}

fn package(home: &Path, id: &str) -> Journal {
    Journal::create(
        home,
        id,
        &json!({
            "workflow": "code-package",
            "repo": "shared-repo",
            "ownerDelivery": {"host": "codex", "conversationId": "conversation-b"},
            "inputs": {
                "args": {
                    "ownerDelivery": {"host": "codex", "conversationId": "conversation-b"},
                    "brief": "Send this run to conversation-b."
                }
            }
        }),
    )
    .unwrap()
}

fn append(journal: &mut Journal, events: impl IntoIterator<Item = Value>) {
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    for event in events {
        journal.append(event).unwrap();
    }
}

#[test]
fn binding_is_one_shot_and_read_and_resume_require_the_pinned_conversation() {
    let home = Home::new();
    let claude = Owner::new(Host::ClaudeCode, "conversation-a").unwrap();
    let codex_alias = Owner::new(Host::Codex, "conversation-a").unwrap();
    let codex = Owner::new(Host::Codex, "conversation-b").unwrap();
    let another_claude = Owner::new(Host::ClaudeCode, "conversation-b").unwrap();

    let (mut a, mut unbound) = with_package_owner(&claude, || {
        (
            package(&home.0, "package-a"),
            package(&home.0, "package-unbound"),
        )
    });
    let mut b = with_package_owner(&codex, || package(&home.0, "package-b"));
    for (journal, question) in [
        (&mut a, "Question for A"),
        (&mut b, "Question for B"),
        (&mut unbound, "Unbound question"),
    ] {
        append(journal, [json!({"kind": "waiting", "question": question})]);
    }

    assert_eq!(
        read(&home.0, "package-a", &claude).unwrap(),
        [Notice {
            run_id: "package-a".into(),
            seq: 1,
            kind: NoticeKind::Question,
            text: Some("Question for A".into()),
        }]
    );
    assert_eq!(
        read(&home.0, "package-b", &codex).unwrap()[0]
            .text
            .as_deref(),
        Some("Question for B")
    );
    for (id, caller) in [
        ("package-a", &codex_alias),
        ("package-a", &codex),
        ("package-a", &another_claude),
        ("package-b", &claude),
        ("package-unbound", &claude),
        ("package-unbound", &codex),
    ] {
        assert_eq!(read(&home.0, id, caller).unwrap_err().0, DENIED);
        let result = resume_owned(&home.0, id, caller, |_| -> zodchi_core::util::Result<()> {
            panic!("unauthorized resume reached the enqueue callback");
        });
        assert_eq!(result.unwrap_err().0, DENIED);
    }

    let before = a.snapshot().unwrap();
    let mut enqueued = Vec::new();
    resume_owned(&home.0, "package-a", &claude, |id| {
        enqueued.push(id.to_string());
        Ok(())
    })
    .unwrap();
    assert_eq!(enqueued, ["package-a"]);
    assert_eq!(a.snapshot().unwrap(), before);
}

#[derive(Clone, Copy)]
enum Step {
    Send(u64, SendOutcome),
    Lookup(u64, LookupOutcome),
}

struct Tape<'a> {
    owner: &'a Owner,
    run_id: &'a str,
    rows: usize,
    steps: VecDeque<Step>,
    sends: usize,
    lookups: usize,
    send_budget: usize,
    lookup_budget: usize,
}

impl Tape<'_> {
    fn check_route(&self, owner: &Owner, notice: &Notice) {
        assert_eq!(owner, self.owner);
        assert_eq!(notice.run_id, self.run_id);
    }
}

impl Transport for Tape<'_> {
    fn send(&mut self, owner: &Owner, notice: &Notice) -> SendOutcome {
        self.sends += 1;
        assert!(
            self.sends <= self.send_budget,
            "send: rows={}, actual={}, budget={}",
            self.rows,
            self.sends,
            self.send_budget
        );
        self.check_route(owner, notice);
        match self.steps.pop_front() {
            Some(Step::Send(seq, outcome)) => {
                assert_eq!(notice.seq, seq);
                outcome
            }
            _ => panic!("unexpected send for sequence {}", notice.seq),
        }
    }

    fn lookup(&mut self, owner: &Owner, notice: &Notice) -> LookupOutcome {
        self.lookups += 1;
        assert!(
            self.lookups <= self.lookup_budget,
            "lookup: rows={}, actual={}, budget={}",
            self.rows,
            self.lookups,
            self.lookup_budget
        );
        self.check_route(owner, notice);
        match self.steps.pop_front() {
            Some(Step::Lookup(seq, outcome)) => {
                assert_eq!(notice.seq, seq);
                outcome
            }
            _ => panic!("unexpected lookup for sequence {}", notice.seq),
        }
    }
}

#[test]
fn dispatch_reconciles_unknowns_without_losing_a_late_confirmed_finish() {
    let home = Home::new();
    let owner = Owner::new(Host::Codex, "dispatch-owner").unwrap();
    let id = "dispatch-run";
    let mut journal = with_package_owner(&owner, || package(&home.0, id));
    append(&mut journal, [json!({"kind": "intent", "step": "write"})]);
    journal
        .write_value(
            "worker-result.json",
            &json!({"status": "stopped", "stoppedAt": "worker only"}),
        )
        .unwrap();

    let pass = |rows: usize, steps: &[Step], delivered: &[u64], pending: &[u64]| {
        let mut tape = Tape {
            owner: &owner,
            run_id: id,
            rows,
            steps: steps.iter().copied().collect(),
            sends: 0,
            lookups: 0,
            send_budget: steps
                .iter()
                .filter(|step| matches!(step, Step::Send(..)))
                .count(),
            lookup_budget: steps
                .iter()
                .filter(|step| matches!(step, Step::Lookup(..)))
                .count(),
        };
        let report = dispatch(&home.0, id, &mut tape).unwrap();
        assert!(tape.steps.is_empty(), "missing transport calls");
        assert_eq!(
            report,
            DispatchReport {
                delivered: delivered.to_vec(),
                pending: pending.to_vec(),
            }
        );
    };

    pass(1, &[], &[], &[]);
    append(
        &mut journal,
        [
            json!({"kind": "waiting", "question": "Continue?"}),
            json!({"kind": "finished", "verdict": "approved"}),
            json!({"kind": "stop", "stoppedAt": "checks"}),
        ]
        .into_iter()
        .chain((0..16).map(|_| json!({"kind": "cleanup"}))),
    );
    journal
        .write_value(
            "result.json",
            &json!({"verdict": "approved", "claimLeftOpen": true}),
        )
        .unwrap();

    pass(
        20,
        &[
            Step::Send(2, SendOutcome::Unknown),
            Step::Send(4, SendOutcome::Unknown),
        ],
        &[],
        &[2, 4],
    );
    pass(
        20,
        &[
            Step::Lookup(2, LookupOutcome::Unknown),
            Step::Lookup(4, LookupOutcome::Absent),
            Step::Send(4, SendOutcome::Delivered),
        ],
        &[4],
        &[2],
    );

    journal
        .write_value("result.json", &json!({"verdict": "approved"}))
        .unwrap();
    pass(
        20,
        &[
            Step::Lookup(2, LookupOutcome::Delivered),
            Step::Send(3, SendOutcome::Delivered),
        ],
        &[2, 3, 4],
        &[],
    );
    pass(20, &[], &[2, 3, 4], &[]);
    let notices = read(&home.0, id, &owner).unwrap();
    let projected: Vec<_> = notices
        .iter()
        .map(|notice| (notice.seq, notice.kind, notice.text.as_deref()))
        .collect();
    assert_eq!(
        projected,
        [
            (2, NoticeKind::Question, Some("Continue?")),
            (3, NoticeKind::Completion, Some("approved")),
            (4, NoticeKind::Stop, Some("checks")),
        ]
    );
}

struct Inbox(mpsc::Sender<(thread::ThreadId, Owner, Notice)>);

impl Transport for Inbox {
    fn send(&mut self, owner: &Owner, notice: &Notice) -> SendOutcome {
        self.0
            .send((thread::current().id(), owner.clone(), notice.clone()))
            .unwrap();
        SendOutcome::Delivered
    }

    fn lookup(&mut self, _: &Owner, _: &Notice) -> LookupOutcome {
        panic!("a fresh notice must not need reconciliation");
    }
}

#[test]
fn the_native_dispatcher_recovers_an_existing_run_off_the_caller_thread() {
    let home = Home::new();
    let owner = Owner::new(Host::ClaudeCode, "offline-owner").unwrap();
    let id = "offline-run";
    let mut journal = with_package_owner(&owner, || package(&home.0, id));
    append(
        &mut journal,
        [json!({"kind": "waiting", "question": "Still needed?"})],
    );

    let (send, receive) = mpsc::channel();
    let caller = thread::current().id();
    let dispatcher = start_dispatcher(home.0.clone(), Inbox(send), |run_id, error| {
        panic!("dispatch failed for {run_id}: {}", error.0);
    })
    .unwrap();
    let (worker, target, notice) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    dispatcher.stop().unwrap();

    assert_ne!(worker, caller);
    assert_eq!(target, owner);
    assert_eq!(notice.run_id, id);
    assert_eq!(notice.seq, 1);
    assert_eq!(notice.kind, NoticeKind::Question);
}

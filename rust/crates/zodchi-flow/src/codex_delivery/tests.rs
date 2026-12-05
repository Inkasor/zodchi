use super::VerifiedOrigin;
use super::{deliver, observe, prepare, Claim, Delivery, Evidence, Kind, Ledger, Notice, State};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use zodchi_core::process::Ran;

const THREAD: &str = "e8b931e0-28e7-4ee1-b551-27430fbc72c1";
const OTHER: &str = "9b634357-4ae9-4544-93e6-304eae06ca53";

struct Paths {
    client: PathBuf,
    cwd: PathBuf,
}

impl Paths {
    fn new() -> Self {
        let root = std::env::temp_dir().join("zodchi-codex-argv-fixture");
        Self {
            client: root.join("bundled client").join("codex"),
            cwd: root.join("work tree"),
        }
    }

    fn origin<'a>(&'a self, thread_id: Option<&'a str>) -> VerifiedOrigin<'a> {
        VerifiedOrigin {
            // This fixture supplies the attestation explicitly; it reads no host environment.
            authority: "desktop-fixture",
            thread_id,
            client: &self.client,
            cwd: &self.cwd,
        }
    }
}

fn notice(kind: Kind) -> Notice<'static> {
    Notice {
        run_id: "run-17",
        seq: 9,
        kind,
        reason: "scope",
        stage: "writer",
        question: (kind == Kind::Question).then_some("Approve \"a b\"?\n--thread $(example)"),
    }
}

fn request(paths: &Paths, kind: Kind) -> Delivery {
    prepare(Some(paths.origin(Some(THREAD))), notice(kind)).unwrap()
}

#[derive(Default)]
struct Rows {
    entries: Vec<(Delivery, State)>,
    fail_claim: bool,
    fail_receipt: bool,
}

impl Ledger for Rows {
    fn claim(&mut self, delivery: &Delivery) -> Result<Claim, &'static str> {
        if self.fail_claim {
            return Err("Codex delivery claim failed");
        }
        if let Some((original, state)) = self.entries.iter().find(|row| row.0.key == delivery.key) {
            return if original == delivery {
                Ok(Claim::Existing(*state))
            } else {
                Err("Codex delivery identity conflict")
            };
        }
        self.entries.push((delivery.clone(), State::Reserved));
        Ok(Claim::Fresh)
    }

    fn record_attempt(&mut self, delivery: &Delivery, state: State) -> Result<State, &'static str> {
        if self.fail_receipt {
            return Err("Codex delivery receipt failed");
        }
        let row = self
            .entries
            .iter_mut()
            .find(|row| &row.0 == delivery)
            .expect("receipt without claim");
        assert_eq!(row.1, State::Reserved);
        row.1 = state;
        Ok(state)
    }
}

fn ran(code: Option<i32>, timed_out: bool) -> Ran {
    Ran {
        code,
        timed_out,
        stdout: b"queued".to_vec(),
        stderr: Vec::new(),
    }
}

fn no_launch(_: Command, _: &[u8], _: &Path, _: Duration) -> io::Result<Ran> {
    panic!("queue launch: fixture rows=1, actual=1, budget=0");
}

#[test]
fn frozen_native_argv_and_acceptance() {
    let paths = Paths::new();
    let delivery = request(&paths, Kind::Question);
    let expected = concat!(
        r#"Zodchi Flow delivery v1 {"runId":"run-17","seq":9,"kind":"question","#,
        r#""reason":"scope","stage":"writer","question":"Approve \"a b\"?\n--thread $(example)"}"#,
    );
    let mut rows = Rows::default();
    let mut calls = 0;
    let result = deliver(&delivery, &mut rows, |command, input, cwd, limit| {
        calls += 1;
        assert!(
            calls <= 1,
            "queue launch: fixture rows=1, actual={calls}, budget=1"
        );
        assert_eq!(command.get_program(), paths.client.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["queue", "--thread", THREAD, "--message", expected].map(OsStr::new),
        );
        assert!(input.is_empty());
        assert_eq!(cwd, paths.cwd.as_path());
        assert_eq!(limit, Duration::from_secs(5));
        Ok(ran(Some(0), false))
    });
    assert_eq!(calls, 1);
    assert_eq!(delivery.message, expected);
    assert_eq!(result, Ok(State::QueueAccepted));
    assert_eq!(rows.entries[0].1, State::QueueAccepted);
}

#[test]
fn frozen_origin_fails_closed() {
    let paths = Paths::new();
    let event = notice(Kind::Stage);
    assert_eq!(
        prepare(None, event).unwrap_err(),
        "Codex Desktop origin is not verified",
    );
    assert_eq!(
        prepare(Some(paths.origin(None)), event).unwrap_err(),
        "Codex Desktop origin has no thread ID",
    );
    for id in [
        "",
        "--message",
        "last",
        "e8b931e0-28e7-4ee1-b551-27430fbc72cZ",
    ] {
        assert_eq!(
            prepare(Some(paths.origin(Some(id))), event).unwrap_err(),
            "Codex Desktop thread ID is not a canonical UUID",
        );
    }
    let origin = VerifiedOrigin {
        client: Path::new("codex"),
        ..paths.origin(Some(THREAD))
    };
    assert_eq!(
        prepare(Some(origin), event).unwrap_err(),
        "Codex Desktop route is not pinned",
    );
    let event = Notice {
        question: None,
        ..notice(Kind::Question)
    };
    assert_eq!(
        prepare(Some(paths.origin(Some(THREAD))), event).unwrap_err(),
        "Codex delivery question is missing",
    );
}

#[test]
fn frozen_child_results_do_not_license_retry() {
    let delivery = request(&Paths::new(), Kind::Stopped);
    for (result, want) in [
        (Ok(ran(Some(0), true)), State::Ambiguous),
        (Ok(ran(Some(7), false)), State::Ambiguous),
        (Ok(ran(None, false)), State::Ambiguous),
        (
            Err(io::Error::from(io::ErrorKind::NotFound)),
            State::NotStarted,
        ),
    ] {
        let mut rows = Rows::default();
        assert_eq!(deliver(&delivery, &mut rows, |_, _, _, _| result), Ok(want));
        assert_eq!(rows.entries[0].1, want);
        assert_eq!(deliver(&delivery, &mut rows, no_launch), Ok(want));
    }
}

#[test]
fn frozen_claim_loss_conflicts_and_distinct_kinds() {
    let paths = Paths::new();
    let stopped = request(&paths, Kind::Stopped);
    let mut rows = Rows {
        fail_claim: true,
        ..Rows::default()
    };
    assert_eq!(
        deliver(&stopped, &mut rows, no_launch),
        Err("Codex delivery claim failed"),
    );
    assert!(rows.entries.is_empty());

    rows.fail_claim = false;
    rows.fail_receipt = true;
    assert_eq!(
        deliver(&stopped, &mut rows, |_, _, _, _| Ok(ran(Some(0), false))),
        Ok(State::Ambiguous),
    );
    assert_eq!(rows.entries[0].1, State::Reserved);

    let mut reopened = Rows {
        entries: rows.entries,
        ..Rows::default()
    };
    assert_eq!(
        deliver(&stopped, &mut reopened, no_launch),
        Ok(State::Ambiguous),
    );
    let wrong_target = prepare(Some(paths.origin(Some(OTHER))), notice(Kind::Stopped)).unwrap();
    let changed = prepare(
        Some(paths.origin(Some(THREAD))),
        Notice {
            reason: "different",
            ..notice(Kind::Stopped)
        },
    )
    .unwrap();
    for conflict in [&wrong_target, &changed] {
        assert_eq!(
            deliver(conflict, &mut reopened, no_launch),
            Err("Codex delivery identity conflict"),
        );
    }
    let finished = request(&paths, Kind::Finished);
    assert_eq!(
        deliver(&finished, &mut reopened, |_, _, _, _| Ok(ran(
            Some(0),
            false
        ))),
        Ok(State::QueueAccepted),
    );
    assert_eq!(reopened.entries.len(), 2);
    assert_eq!(
        deliver(&finished, &mut reopened, no_launch),
        Ok(State::QueueAccepted),
    );
}

#[test]
fn frozen_consumption_requires_exact_same_origin_user_input() {
    let delivery = request(&Paths::new(), Kind::Question);
    let message = delivery.message.as_str();
    let exact = [message];
    let evidence = Evidence {
        authority: "desktop-fixture",
        thread_id: THREAD,
        user_inputs: &exact,
    };
    for wrong in [
        Evidence {
            thread_id: OTHER,
            ..evidence
        },
        Evidence {
            authority: "different-desktop",
            ..evidence
        },
    ] {
        assert_eq!(
            observe(&delivery, State::QueueAccepted, wrong),
            Err("Codex delivery evidence is for a different origin"),
        );
    }
    let near = format!("{message} extra");
    let unrelated = [near.as_str()];
    let missing = Evidence {
        user_inputs: &unrelated,
        ..evidence
    };
    assert_eq!(
        observe(&delivery, State::QueueAccepted, missing),
        Ok(State::QueueAccepted),
    );
    assert_eq!(
        observe(&delivery, State::Reserved, missing),
        Ok(State::Ambiguous),
    );
    for prior in [State::Reserved, State::QueueAccepted, State::Ambiguous] {
        assert_eq!(observe(&delivery, prior, evidence), Ok(State::Consumed));
    }
    assert_eq!(
        observe(&delivery, State::NotStarted, evidence),
        Ok(State::NotStarted),
    );
    assert_eq!(
        observe(&delivery, State::Consumed, missing),
        Ok(State::Consumed),
    );
    assert_eq!(
        observe(
            &delivery,
            State::QueueAccepted,
            Evidence {
                user_inputs: &[message, message],
                ..evidence
            },
        ),
        Err("Codex delivery has duplicate user inputs"),
    );
}

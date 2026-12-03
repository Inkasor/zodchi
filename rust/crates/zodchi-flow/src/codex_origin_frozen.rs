// rust/crates/zodchi-flow/src/codex_origin_frozen.rs
use crate::codex_origin::{authorize_resume, pin_launch, start, tick, HostInput, Proof};
use serde_json::{json, Value};
use std::{env, fs, path::PathBuf, process::Command, time::Duration};
use zodchi_flow_engine::{
    checks,
    journal::{
        new_run_id,
        owner_delivery::{self, Host, NoticeKind, Owner},
        Journal,
    },
};

const A: &str = "0199abcd-0123-7123-8123-0123456789ab";
const B: &str = "0199abcd-0123-7123-8123-0123456789ac";

struct FakeRun {
    home: PathBuf,
    id: String,
    client: PathBuf,
}

impl FakeRun {
    fn new() -> Self {
        let id = new_run_id();
        let home = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("zodchi-codex-origin-{id}"));
        let checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .unwrap();
        assert!(!home.starts_with(checkout.ancestors().nth(3).unwrap()));
        fs::create_dir(&home).unwrap();
        for dir in ["profile", "other-profile", "work"] {
            fs::create_dir(home.join(dir)).unwrap();
        }
        Self {
            home,
            id,
            client: env::current_exe().unwrap().canonicalize().unwrap(),
        }
    }

    fn descriptor(&self, host: Option<&str>) {
        let dir = self.home.join("flows").join(&self.id);
        fs::create_dir_all(&dir).unwrap();
        let mut run = json!({"runId": self.id, "workflow": "code-package"});
        if let Some(host) = host {
            run["ownerDelivery"] = json!({"pinVersion": 1, "host": host, "conversationId": A});
        }
        fs::write(dir.join("run.json"), run.to_string()).unwrap();
        let (journal, _) = Journal::open(&self.home, &self.id).unwrap();
        let events = [
            json!({"seq": 1, "kind": "waiting", "question": "Which report format?"}),
            json!({"seq": 2, "kind": "stop", "stoppedAt": "review"}),
            json!({"seq": 3, "kind": "finished", "status": "done", "verdict": "approved"}),
        ];
        let mut rows = String::new();
        for event in events {
            rows.push_str(&event.to_string());
            rows.push('\n');
        }
        fs::write(journal.file("events.jsonl"), rows).unwrap();
        journal
            .write_value(
                "result.json",
                &json!({"runId": self.id, "status": "done", "verdict": "approved"}),
            )
            .unwrap();
    }

    fn bound(&self, proof: Proof) {
        let profile = self.home.join("profile").canonicalize().unwrap();
        let cwd = self.home.join("work").canonicalize().unwrap();
        let host = self.input(&profile, &cwd);
        start(host, proof, || {
            assert!(owner_delivery::owner_start_pending());
            self.descriptor(Some("codex"));
            assert!(pin_launch(&self.home, &self.id)?);
            Ok(())
        })
        .unwrap();
        assert!(!owner_delivery::owner_start_pending());
    }

    fn input<'a>(
        &'a self,
        profile: &'a std::path::Path,
        cwd: &'a std::path::Path,
    ) -> HostInput<'a> {
        HostInput {
            thread_id: A,
            profile,
            client: &self.client,
            cwd,
        }
    }

    fn files(&self) -> Vec<(std::ffi::OsString, Vec<u8>)> {
        let (journal, _) = Journal::open(&self.home, &self.id).unwrap();
        let mut files: Vec<_> = fs::read_dir(journal.file("run.json").parent().unwrap())
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect();
        files.sort();
        files
    }
}

impl Drop for FakeRun {
    fn drop(&mut self) {
        checks::remove(&self.home);
    }
}

#[test]
fn frozen_native_ingress_recognizes_opt_in_without_accepting_a_destination() {
    let args = |tail: &[&str]| {
        ["code-package", "--args", "unused.json"]
            .into_iter()
            .chain(tail.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(crate::starts_run(&args(&["--detach", "--notify-origin"])));
    assert!(!crate::starts_run(&args(&[
        "--detach",
        "--notify-origin",
        A
    ])));
    let error = crate::cli(&args(&["--dry-run", "--notify-origin"]))
        .err()
        .expect("preview must not capture a route");
    assert!(error.0.contains("--notify-origin requires --detach"));
}

#[test]
fn frozen_hints_do_not_bind_and_bound_resume_checks_chat_and_profile() {
    let run = FakeRun::new();
    let profile = run.home.join("profile").canonicalize().unwrap();
    let cwd = run.home.join("work").canonicalize().unwrap();
    let host = run.input(&profile, &cwd);
    start(host, Proof::Hints, || {
        assert!(!owner_delivery::owner_start_pending());
        Ok(())
    })
    .unwrap();

    run.bound(Proof::OptIn);
    let before = run.files();
    authorize_resume(&run.home, &run.id, host, Proof::OptIn).unwrap();
    let wrong_chat = HostInput {
        thread_id: B,
        ..host
    };
    assert!(authorize_resume(&run.home, &run.id, wrong_chat, Proof::Attested).is_err());
    let other = run.home.join("other-profile").canonicalize().unwrap();
    let wrong_profile = HostInput {
        profile: &other,
        ..host
    };
    assert!(authorize_resume(&run.home, &run.id, wrong_profile, Proof::OptIn).is_err());
    assert!(authorize_resume(&run.home, &run.id, host, Proof::Hints).is_err());
    assert_eq!(run.files(), before);
}

#[test]
fn frozen_worker_skips_unbound_and_foreign_descriptors_before_writing() {
    for host in [None, Some("claude-code")] {
        let run = FakeRun::new();
        run.descriptor(host);
        let before = run.files();
        assert!(tick(
            &run.home,
            &run.id,
            |_, _, _, _| panic!("foreign queue launch"),
            |_, _, _| panic!("foreign thread read"),
        )
        .unwrap()
        .is_none());
        assert_eq!(run.files(), before);
    }
}

#[test]
fn frozen_worker_reserves_once_and_requires_user_input_readback() {
    let run = FakeRun::new();
    run.bound(Proof::Attested);
    let owner = Owner::new(Host::Codex, A).unwrap();
    let notices = owner_delivery::read(&run.home, &run.id, &owner).unwrap();
    assert_eq!(
        notices.iter().map(|notice| notice.kind).collect::<Vec<_>>(),
        [
            NoticeKind::Question,
            NoticeKind::Stop,
            NoticeKind::Completion
        ]
    );
    let profile = run.home.join("profile").canonicalize().unwrap();
    let work = run.home.join("work").canonicalize().unwrap();
    let mut queued = Vec::new();
    let report = tick(
        &run.home,
        &run.id,
        |command, stdin, cwd, limit| {
            let argv: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            assert_eq!(command.get_program(), run.client.as_os_str());
            assert_eq!(cwd, work);
            assert!(stdin.is_empty());
            assert_eq!(limit, Duration::from_secs(5));
            assert_eq!(&argv[..4], ["queue", "--thread", A, "--message"]);
            assert_eq!(argv.len(), 5);
            assert!(command
                .get_envs()
                .any(|(key, value)| { key == "CODEX_HOME" && value == Some(profile.as_os_str()) }));
            let prefix = "Zodchi Flow delivery v1 ";
            let body: Value = serde_json::from_str(argv[4].strip_prefix(prefix).unwrap()).unwrap();
            assert_eq!(body["runId"], run.id);
            assert_eq!(body["seq"], queued.len() + 1);
            queued.push(argv[4].to_owned());

            let mut child = Command::new(&run.client);
            child.arg("--list");
            zodchi_core::process::run(child, stdin, cwd, limit)
        },
        |_, _, _| None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(queued.len(), 3);
    assert!(report.delivered.is_empty());
    assert_eq!(report.pending, [1, 2, 3]);

    let pending = tick(
        &run.home,
        &run.id,
        |_, _, _, _| panic!("blind retry"),
        |_, _, _| Some(Vec::new()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(pending.pending, [1, 2, 3]);

    let consumed = tick(
        &run.home,
        &run.id,
        |_, _, _, _| panic!("reconciliation sent a message"),
        |client, home, thread| {
            assert_eq!(client, run.client);
            assert_eq!(home, profile);
            assert_eq!(thread, A);
            Some(vec![queued[0].clone()])
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(consumed.delivered, [1]);
    assert_eq!(consumed.pending, [2, 3]);
}

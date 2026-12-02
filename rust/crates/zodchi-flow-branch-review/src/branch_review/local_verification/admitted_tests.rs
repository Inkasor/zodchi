use super::{
    candidate_batch, completed_checks, export_candidate, prepare_pin, verification_places,
};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use zodchi_core::util::{sha256_hex, Result};
use zodchi_flow_engine::{
    checks::{CheckOutcome, ProjectPaths},
    git::Git,
    journal::{self, Journal},
    verify::{Plan, CONFIG},
};

const CHECK: &str = r#"printf '%s\n' "$FIXTURE_CHECK_CACHE""#;
const VERIFY: &str = r#"test "$FIXTURE_ORIGIN" = base"#;
const WORKSPACE: &str = "branch-review-fixture-workspace";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        let dir = root.join(format!("zodchi-branch-check-{}", journal::new_run_id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    git: Git,
    home: PathBuf,
    slots: [PathBuf; 1],
    paths: ProjectPaths,
    base: String,
    head: String,
    tree: String,
    _scratch: Scratch,
}

impl Fixture {
    fn new() -> Self {
        let scratch = Scratch::new();
        let repo = scratch.0.join("repo");
        let home = scratch.0.join("home");
        let slots = [scratch.0.join("locks")];
        fs::create_dir(&home).unwrap();
        fs::create_dir(&slots[0]).unwrap();
        fs::create_dir_all(repo.join(".zodchi")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        let config = repo.join(".zodchi").join("verify.json");
        fs::write(
            &config,
            json!({
                "env": {"FIXTURE_CHECK_CACHE": "{cache}", "FIXTURE_ORIGIN": "base"},
                "writerEnv": {"FIXTURE_ORIGIN": "writer"},
                "setup": ["exit 97"],
                "full": {"run": "local", "commands": ["exit 98"]},
            })
            .to_string(),
        )
        .unwrap();
        let base = commit(&git, "base");
        fs::write(
            &config,
            json!({"env": {"FIXTURE_ORIGIN": "head"}}).to_string(),
        )
        .unwrap();
        let head = commit(&git, "candidate");
        let tree = git.rev("HEAD^{tree}").unwrap();
        let paths = ProjectPaths::new(&home, &git).unwrap();
        Self {
            git,
            home,
            slots,
            paths,
            base,
            head,
            tree,
            _scratch: scratch,
        }
    }

    fn pin(&self) -> Value {
        prepare_pin(
            &self.git,
            &self.base,
            &self.head,
            &self.paths,
            &[CHECK.into()],
            &[VERIFY.into()],
            true,
        )
        .unwrap()
    }

    fn journal(&self) -> Journal {
        let id = journal::new_run_id();
        Journal::create(
            &self.home,
            &id,
            &json!({"runId": id, "workflow": "branch-review", "head": self.head, "tree": self.tree}),
        )
        .unwrap()
    }

    fn intent(&self, journal: &mut Journal, lane: Option<usize>) {
        let mut row = json!({
            "kind": "intent", "step": "verify", "round": 1, "attempt": 1,
            "effect": "run checks", "digest": sha256_hex(&self.tree),
            "head": self.head, "tree": self.tree, "workspaceId": WORKSPACE,
        });
        if let Some(lane) = lane {
            row["workspaceSlot"] = json!(lane);
        }
        journal.append(row).unwrap();
    }

    fn run(
        &self,
        journal: &mut Journal,
        plan: &Plan,
        per_slot: bool,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> (CheckOutcome, Option<[PathBuf; 2]>) {
        let logs = journal.file("logs/verify-1");
        candidate_batch(&self.git, &self.head, &self.tree, &logs, plan, 1)
            .run_admitted_in(
                &self.home,
                journal,
                &self.paths,
                &plan.project().cache,
                Some(plan),
                (&[], &[]),
                &[],
                (&self.slots, false, Some(OsStr::new("2")), per_slot),
                export,
            )
            .unwrap()
    }
}

fn commit(git: &Git, message: &str) -> String {
    git.run(&["add", "--force", "--", CONFIG]).unwrap();
    git.run(&[
        "-c",
        "user.name=Branch Review Fixture",
        "-c",
        "user.email=fixture@localhost",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--quiet",
        "-m",
        message,
    ])
    .unwrap();
    git.rev("HEAD").unwrap()
}

fn finished(
    (outcome, used): (CheckOutcome, Option<[PathBuf; 2]>),
) -> (PathBuf, Vec<Value>, [PathBuf; 2]) {
    let (checkout, rows) = completed_checks(outcome).unwrap();
    let used = used.expect("a finished batch supplies its path pair");
    assert_eq!(checkout, used[0].join("checkout"));
    (checkout, rows, used)
}

fn assert_commands(journal: &Journal, rows: &[Value], cache: &str) {
    let [fast, verify] = rows else {
        panic!("expected exactly one check and one verify command");
    };
    let logs = journal.file("logs/verify-1");
    for (row, source, command) in [
        (fast, "args.checks", CHECK),
        (verify, "args.verify", VERIFY),
    ] {
        assert_eq!(row["source"], source);
        assert_eq!(row["command"], command);
        assert_eq!(row["exitCode"], 0);
        assert_eq!(
            Path::new(row["log"].as_str().unwrap()).parent(),
            Some(logs.as_path())
        );
    }
    let output = fs::read_to_string(fast["log"].as_str().unwrap()).unwrap();
    assert!(output.lines().any(|line| line == cache), "{output}");
    assert_eq!(journal.all("check started", "verify", 1).len(), 2);
    assert_eq!(journal.all("check ended", "verify", 1).len(), 2);
    let intents = journal.all("intent", "verify", 1);
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0]["workspaceId"], WORKSPACE);
}

#[test]
fn shared_keeps_the_saved_environment_and_replays_without_another_export() {
    let f = Fixture::new();
    let mut pin = f.pin();
    // Make the saved value distinguishable from any expansion of the raw template.
    pin["env"]["FIXTURE_CHECK_CACHE"] = json!("saved-shared-value");
    let plan = Plan::from_branch_review_pin(&pin).unwrap();
    assert!(!plan.requires_legacy_check_paths());

    let mut journal = f.journal();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    f.intent(&mut journal, None);
    let (checkout, rows, used) = finished(f.run(&mut journal, &plan, false, |staging| {
        export_candidate(&f.git, &f.head, staging)
    }));
    assert_commands(&journal, &rows, "saved-shared-value");
    let places = verification_places(&checkout, &f.git.root, &f.home, &f.paths, Some(&used));
    assert_eq!(&places[3..], f.paths.private_places().as_slice());
    assert!(journal
        .last("intent", "verify", 1)
        .unwrap()
        .get("workspaceSlot")
        .is_none());

    let replay = finished(f.run(&mut journal, &plan, false, |_| {
        panic!("terminal batch replay must not export")
    }));
    assert_eq!(replay, (checkout, rows, used));
    assert_commands(&journal, &replay.1, "saved-shared-value");
}

#[test]
fn trusted_base_template_binds_to_the_recorded_dedicated_lane() {
    let f = Fixture::new();
    let pin = f.pin();
    assert_eq!(
        pin["checkEnvTemplate"],
        json!({"FIXTURE_CHECK_CACHE": "{cache}", "FIXTURE_ORIGIN": "base"})
    );
    assert_eq!(
        pin["env"]["FIXTURE_CHECK_CACHE"],
        f.paths.private_places()[1].0
    );
    assert_eq!(pin["checks"], json!([CHECK]));
    assert_eq!(pin["verify"], json!([VERIFY]));
    assert!(pin.get("writerEnv").is_none());

    let plan = Plan::from_branch_review_pin(&pin).unwrap();
    let mut journal = f.journal();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    f.intent(&mut journal, Some(2));
    let (checkout, rows, used) = finished(f.run(&mut journal, &plan, true, |staging| {
        export_candidate(&f.git, &f.head, staging)
    }));
    assert_eq!(
        used,
        f.paths
            .recorded_check_paths(&journal, "verify", 1, &f.tree)
            .unwrap()
    );
    assert!(used[1].starts_with(f.home.join("flow-cache-slots").join("2")));
    assert_commands(&journal, &rows, &used[1].display().to_string());
    assert_eq!(
        verification_places(&checkout, &f.git.root, &f.home, &f.paths, Some(&used)),
        vec![
            (
                checkout.to_string_lossy().into_owned(),
                "<verification-checkout>"
            ),
            (f.git.root.to_string_lossy().into_owned(), "<repo>"),
            (f.home.to_string_lossy().into_owned(), "<zodchi-home>"),
            (used[0].display().to_string(), "<check-workspace>"),
            (used[1].display().to_string(), "<cache>"),
        ]
    );
}

#[test]
fn settings_only_pin_stays_legacy_and_unknown_keeps_the_rerun_text() {
    let pin = json!({"checks": [CHECK], "verify": [VERIFY]});
    let plan = Plan::from_branch_review_pin(&pin).unwrap();
    assert!(plan.requires_legacy_check_paths());
    let git = Git::new(Path::new("repo"));
    let batch = candidate_batch(&git, "head", "tree", Path::new("logs"), &plan, 1);
    assert_eq!(batch.environment.extra, Some(&plan.project().env));
    assert!(plan.project().env.is_empty());

    let why = "check command 1 has no matching result for this candidate; inspect the logs before rerunning";
    let error = completed_checks(CheckOutcome::Unknown(why.into())).unwrap_err();
    assert_eq!(
        error.0,
        format!("{why}. Inspect the attempt before explicitly rerunning verify.")
    );
}

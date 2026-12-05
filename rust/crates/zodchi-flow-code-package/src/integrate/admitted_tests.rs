use super::{TreeCheckAdmission, TreeChecks};
use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use zodchi_core::util::sha256_hex;
use zodchi_flow_engine::{
    checks::{self, CheckOutcome, ProjectPaths},
    git::Git,
    journal::Journal,
    verify::Plan,
};

const STEP: &str = "integration-check-fixture";
const SOURCE: &str = "checks";
const ID: &str = "integration-workspace";
const OBSERVE: &str = r#"test -f input || exit 21
printf '%s\n' "$S2B11B_CACHE" '{cache}' >> observed"#;

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    selected: PathBuf,
    git: Git,
    tree: String,
    paths: ProjectPaths,
    plan: Plan,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "admitted-tree").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        fs::write(repo.join("input"), b"integration fixture\n").unwrap();
        git.run(&["add", "-f", "--", "input"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ])
        .unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let paths = ProjectPaths::new(&home, &git).unwrap();
        let plan = Plan::from_pin(
            &json!({
                "checks": [OBSERVE], "checkSource": SOURCE,
                "setup": ["exit 91"], "setupSource": "args.setup",
                "verify": ["exit 92"], "verifySource": "args.verify",
                "fullLocal": ["exit 93"], "fullInCi": false,
                "env": { "S2B11B_CACHE": cache_value(&paths.cache, "supplied") },
                "checkEnvTemplate": { "S2B11B_CACHE": "{cache}/rebound" },
            }),
            None,
        )
        .unwrap();
        Self {
            selected: root.join("selected"),
            root,
            home,
            git,
            tree,
            paths,
            plan,
        }
    }

    fn journal(&self, id: &str) -> Journal {
        Journal::create(&self.home, id, &json!({})).unwrap()
    }

    fn intent(&self, journal: &mut Journal, tree: &str, lane: Option<u32>) {
        let mut intent = json!({
            "kind": "intent", "step": STEP, "round": 1, "attempt": 1,
            "effect": "run checks", "digest": sha256_hex(tree), "tree": tree,
            "head": null, "workspaceId": ID,
        });
        if let Some(lane) = lane {
            intent["workspaceSlot"] = json!(lane);
        }
        journal.append(intent).unwrap();
    }

    fn run(&self, journal: &mut Journal, per_slot: bool) -> CheckOutcome {
        let setting = OsStr::new(if per_slot { "2" } else { "1" });
        TreeChecks {
            paths: &self.paths,
            plan: &self.plan,
            commands: (self.plan.check_source, &self.plan.checks),
            limit: Duration::from_secs(3),
        }
        .run_with(
            TreeCheckAdmission::Explicit {
                home: &self.home,
                selection: (
                    std::slice::from_ref(&self.selected),
                    false,
                    Some(setting),
                    per_slot,
                ),
            },
            &self.git,
            journal,
            STEP,
            &self.tree,
            1,
        )
        .unwrap()
    }

    fn assert_finished(
        &self,
        journal: &Journal,
        outcome: CheckOutcome,
        workspace: &Path,
        cache: &Path,
        suffix: &str,
    ) -> Vec<Value> {
        let CheckOutcome::Finished { checkout, evidence } = outcome else {
            panic!("expected a finished integration check");
        };
        assert_eq!(checkout, workspace.join("checkout"));
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0]["command"], OBSERVE);
        assert_eq!(evidence[0]["source"], SOURCE);
        assert_eq!(evidence[0]["exitCode"], 0);
        let log = journal.file(&format!("logs/{STEP}")).join("checks-1.log");
        assert_eq!(evidence[0]["log"], log.display().to_string());
        assert_eq!(
            fs::read_to_string(checkout.join("observed")).unwrap(),
            format!("{}\n{{cache}}\n", cache_value(cache, suffix))
        );
        assert!(cache.is_dir());
        assert!(!self.git.root.join("observed").exists());
        let marker: Value = serde_json::from_slice(
            &fs::read(checkout.join(".git/zodchi-check-workspace.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(marker, json!({ "id": ID, "tree": self.tree }));
        assert_eq!(journal.all("intent", STEP, 1).len(), 1);
        assert_eq!(journal.all("check started", STEP, 1).len(), 1);
        assert_eq!(journal.all("check ended", STEP, 1).len(), 1);
        evidence
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn cache_value(cache: &Path, suffix: &str) -> String {
    format!("{}/{suffix}", cache.display())
}

#[test]
fn shared_intent_reexports_with_the_original_environment_and_replay_only_admits() {
    let f = Fixture::new();
    let mut journal = f.journal("integration-shared");
    let workspace = f
        .paths
        .check_root()
        .join(f.paths.cache.file_name().unwrap());
    f.intent(&mut journal, &f.tree, None);

    let outcome = f.run(&mut journal, false);
    let first = f.assert_finished(&journal, outcome, &workspace, &f.paths.cache, "supplied");
    let acquired = journal.last("check slot acquired", STEP, 1).unwrap();
    let started = journal.last("check started", STEP, 1).unwrap();
    assert!(acquired["seq"].as_u64().unwrap() < started["seq"].as_u64().unwrap());
    assert!(journal
        .last("intent", STEP, 1)
        .unwrap()
        .get("workspaceSlot")
        .is_none());

    let sentinel = workspace.join("checkout/replay-sentinel");
    fs::write(&sentinel, b"keep").unwrap();
    let outcome = f.run(&mut journal, false);
    let replayed = f.assert_finished(&journal, outcome, &workspace, &f.paths.cache, "supplied");
    assert_eq!(replayed, first);
    assert_eq!(journal.all("check slot acquired", STEP, 1).len(), 2);
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
}

#[test]
fn recorded_dedicated_lane_exports_the_tree_and_rebinds_only_the_check_environment() {
    let f = Fixture::new();
    let mut journal = f.journal("integration-dedicated");
    let slug = f.paths.cache.file_name().unwrap();
    let workspace = f
        .home
        .join("flow-checks-slots")
        .join("2")
        .join(slug)
        .join("workspace");
    let cache = f.home.join("flow-cache-slots").join("2").join(slug);
    f.intent(&mut journal, &f.tree, Some(2));

    let outcome = f.run(&mut journal, true);
    f.assert_finished(&journal, outcome, &workspace, &cache, "rebound");
    assert_eq!(
        journal.last("check slot acquired", STEP, 1).unwrap()["slot"],
        2
    );
    assert!(!f.paths.cache.exists());
}

#[test]
fn changed_pinned_tree_stays_unknown_after_admission_without_starting_a_check() {
    let f = Fixture::new();
    let mut journal = f.journal("integration-unknown");
    f.intent(&mut journal, "", None);

    let CheckOutcome::Unknown(why) = f.run(&mut journal, false) else {
        panic!("a changed pinned tree must stay unknown");
    };
    assert_eq!(
        why,
        "the candidate tree changed after this check attempt began"
    );
    assert_eq!(journal.all("check slot acquired", STEP, 1).len(), 1);
    assert!(journal.all("check started", STEP, 1).is_empty());
    assert!(journal.all("check ended", STEP, 1).is_empty());
    assert!(!f.paths.cache.exists());
}

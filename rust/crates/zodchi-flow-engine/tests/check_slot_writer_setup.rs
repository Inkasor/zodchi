use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use zodchi_flow_engine::{
    checks::{self, CheckSlot, CheckWorkspace, ProjectPaths},
    journal::Journal,
    verify::Plan,
};

const STEP: &str = "setup writer";
const OBSERVE: &str = r#"test -f writer-input || exit 21
printf '%s\n' "$S2B12_CACHE" "$S2B12_WRITER" "${ZODCHI_CHECK_SLOT_NESTED-unset}" "${ZODCHI_CHECK_SLOT_DIR-unset}" "{cache}" > writer-output"#;

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    selected: PathBuf,
    writer: PathBuf,
    paths: ProjectPaths,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-writer-setup").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        let writer = root.join("prepared writer");
        for dir in [&home, &repo, &writer] {
            fs::create_dir(dir).unwrap();
        }
        fs::write(writer.join("writer-input"), b"prepared").unwrap();
        let paths = ProjectPaths::from_top(&home, repo.to_str().unwrap()).unwrap();
        Arc::new(Self {
            selected: root.join("selected"),
            root,
            home,
            writer,
            paths,
        })
    }

    fn plan(&self, shadow_check_cache: bool) -> Plan {
        let mut pin = json!({
            "setup": [OBSERVE, "exit 7", "exit 99"],
            "setupSource": "args.setup",
            "checks": [],
            "checkSource": "checks",
            "verify": [],
            "verifySource": "args.verify",
            "fullLocal": [],
            "fullInCi": false,
            "env": {"S2B12_CACHE": cache_value(&self.paths.cache)},
            "checkEnvTemplate": {"S2B12_CACHE": "{cache}/target"},
            "writerEnv": {"S2B12_WRITER": "{cache}"},
        });
        if shadow_check_cache {
            pin["writerEnv"]["S2B12_CACHE"] = json!("writer override");
        }
        Plan::from_pin(&pin, None).unwrap()
    }

    fn admit(self: &Arc<Self>, per_slot: bool, lane: Option<usize>) -> (CheckSlot, Journal) {
        let fixture = Arc::clone(self);
        let (send, recv) = mpsc::channel();
        thread::spawn(move || {
            let mut journal = Journal::create(&fixture.home, "writer-setup", &json!({})).unwrap();
            let slot = CheckSlot::acquire_production_in_for(
                &fixture.home,
                &mut journal,
                STEP,
                1,
                std::slice::from_ref(&fixture.selected),
                false,
                Some(OsStr::new("2")),
                &fixture.paths,
                lane,
                per_slot,
            );
            let _ = send.send((slot, journal));
        });
        let (slot, journal) = recv
            .recv_timeout(Duration::from_secs(60))
            .expect("setup admission did not finish");
        assert_eq!(
            journal.last("check slot acquired", STEP, 1).unwrap()["slot"],
            2
        );
        (slot.unwrap(), journal)
    }

    fn run_setup(&self, slot: &mut CheckSlot, journal: &mut Journal, plan: &Plan) -> Vec<String> {
        let setup = slot.prepare_writer_setup(&self.paths, plan).unwrap();
        let (evidence, recorded) = slot
            .run_writer_setup_commands(
                journal,
                STEP,
                1,
                plan,
                &self.writer,
                &self.root.join("logs"),
                Duration::from_secs(2),
                &setup,
            )
            .unwrap();
        assert!(recorded);
        assert_eq!(evidence.len(), 2);
        assert_eq!(evidence[0]["command"], OBSERVE);
        assert_eq!(evidence[0]["exitCode"], 0);
        assert_eq!(evidence[1]["exitCode"], 7);

        let receipts: Vec<_> = journal
            .events()
            .iter()
            .filter(|event| {
                event["step"] == STEP
                    && event["attempt"] == 1
                    && matches!(
                        event["kind"].as_str(),
                        Some("check started" | "check ended")
                    )
            })
            .collect();
        assert_eq!(receipts.len(), 4);
        for pair in receipts.as_chunks::<2>().0 {
            assert_eq!(pair[0]["kind"], "check started");
            assert_eq!(pair[1]["kind"], "check ended");
            assert!(pair[0]["start"].as_str().is_some_and(|s| !s.is_empty()));
            assert_eq!(pair[0]["pid"], pair[1]["pid"]);
            assert!(pair[0]["seq"].as_u64().unwrap() < pair[1]["seq"].as_u64().unwrap());
        }

        fs::read_to_string(self.writer.join("writer-output"))
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }

    fn owner(&self) -> Value {
        let bytes = fs::read(self.selected.join("check-slot-2.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn cache_value(cache: &Path) -> String {
    format!("{}/target", cache.display())
}

#[test]
fn shared_machine_slot_two_preserves_setup_storage_and_environment() {
    let fixture = Fixture::new();
    let mut other = Journal::create(&fixture.home, "other", &json!({})).unwrap();
    let _first = CheckSlot::acquire_in_for(
        &fixture.home,
        &mut other,
        STEP,
        1,
        std::slice::from_ref(&fixture.selected),
        false,
        Some(OsStr::new("2")),
        CheckWorkspace::Shared(Some("other-0123456789ab")),
    )
    .unwrap();
    let (mut slot, mut journal) = fixture.admit(false, None);
    let plan = fixture.plan(true);
    let observed = fixture.run_setup(&mut slot, &mut journal, &plan);
    assert_eq!(observed.len(), 5);
    assert_eq!(observed[0], plan.setup_environment()["S2B12_CACHE"]);
    assert_eq!(observed[0], "writer override");
    assert_eq!(observed[1], "{cache}");
    assert_eq!(observed[2], "unset");
    assert_eq!(observed[3], "unset");
    assert_eq!(observed[4], "{cache}");
    assert!(fixture.paths.cache.is_dir());
    assert!(!fixture.paths.check_root().exists());
    assert!(!fixture.home.join("flow-cache-slots").exists());
    assert!(!fixture.home.join("flow-checks-slots").exists());
    assert!(!fixture.home.join("locks/check-slot-2.lock").exists());

    let owner = fixture.owner();
    assert!(owner["workspaceSlot"].is_null());
    assert!(owner["descendantSlot"].is_null());
    assert!(owner["child"].is_null());
    drop(slot);
    assert!(!fixture.selected.join("check-slot-2.json").exists());
}

#[test]
fn extra_workspace_lane_binds_setup_cache_and_recovers_descendant_directory() {
    let fixture = Fixture::new();
    let (mut slot, mut journal) = fixture.admit(true, Some(2));
    let plan = fixture.plan(false);
    let observed = fixture.run_setup(&mut slot, &mut journal, &plan);
    let slug = fixture.paths.cache.file_name().unwrap();
    let cache = fixture.home.join("flow-cache-slots").join("2").join(slug);
    assert_eq!(observed.len(), 5);
    assert_eq!(observed[0], cache_value(&cache));
    assert_eq!(observed[1], "{cache}");
    assert_eq!(observed[2], "1");
    assert_eq!(observed[4], "{cache}");
    assert!(cache.is_dir());
    assert!(!fixture.paths.cache.exists());
    assert!(!fixture.home.join("flow-checks-slots").exists());

    let owner = fixture.owner();
    assert_eq!(owner["workspaceSlot"], 2);
    assert!(owner["child"].is_null());
    let name = owner["descendantSlot"].as_str().unwrap();
    assert!(name.starts_with(".nested-slot-"));
    let descendant = fixture.paths.check_root().join(name);
    assert_eq!(observed[3], descendant.display().to_string());
    assert!(descendant.is_dir());
    let mirror = fixture.home.join("locks/check-slot-2.json");
    assert!(mirror.is_file());
    drop(slot);
    assert!(!descendant.exists());
    assert!(!mirror.exists());
    assert!(!fixture.selected.join("check-slot-2.json").exists());
}

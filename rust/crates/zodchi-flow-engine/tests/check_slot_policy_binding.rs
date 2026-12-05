use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use zodchi_flow_engine::checks::{CheckSlot, CheckWorkspace, ProjectPaths};
use zodchi_flow_engine::git::Git;
use zodchi_flow_engine::journal::{self, Journal};
use zodchi_flow_engine::verify::{Plan, Selection, CONFIG};

const TEMPLATE: &str = "{cache}/target;{cache}/scratch";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("zodchi-s2b9-{}-{next}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create policy fixture: {error}"),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    home: PathBuf,
    git: Git,
    paths: ProjectPaths,
    temp: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new();
        let home = temp.0.join("home-{cache}");
        let repo = temp.0.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        fs::create_dir(repo.join(".zodchi")).unwrap();
        fs::write(
            repo.join(CONFIG),
            json!({
                "setup": ["echo setup {cache}"],
                "checks": ["echo check {cache}"],
                "verify": ["echo verify {cache}"],
                "full": {"run": "local", "commands": ["echo full {cache}"]},
                "cache": ["generated/"],
                "env": {"s2b9_target": "replaced by override", "S2B9_FIXED": "fixed"},
            })
            .to_string(),
        )
        .unwrap();
        git.run(&["add", "-f", "--", CONFIG]).unwrap();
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
        let paths = ProjectPaths::new(&home, &git).unwrap();
        Self {
            home,
            git,
            paths,
            temp,
        }
    }

    fn plan(&self) -> Plan {
        let commit = self.git.rev("HEAD").unwrap();
        Plan::for_commit(
            &self.git,
            &commit,
            &self.paths,
            &json!({"env": {"S2B9_TARGET": TEMPLATE}}),
            Selection::All,
        )
        .unwrap()
    }

    fn slot(&self, nested: Option<&Path>) -> CheckSlot {
        let [_, (cache, _)] = self.paths.private_places();
        let slug = Path::new(&cache).file_name().unwrap().to_str().unwrap();
        let id = journal::new_run_id();
        let mut journal = Journal::create(&self.home, &id, &json!({"runId": id})).unwrap();
        let (directory, setting, workspace) = match nested {
            Some(dir) => (dir.to_path_buf(), None, CheckWorkspace::Shared(Some(slug))),
            None => (
                self.temp.0.join("locks"),
                Some(OsStr::new("2")),
                CheckWorkspace::PerSlot(slug),
            ),
        };
        CheckSlot::acquire_in_for(
            &self.home,
            &mut journal,
            "verify",
            1,
            &[directory],
            nested.is_some(),
            setting,
            workspace,
        )
        .unwrap()
    }
}

fn expected_env(cache: &Path) -> String {
    let cache = cache.to_string_lossy();
    format!("{cache}/target;{cache}/scratch")
}

fn legacy_pin(value: &str) -> Value {
    json!({
        "env": {"S2B9_TARGET": value},
        "checks": ["echo check {cache}"],
        "checkSource": "checks",
        "verify": [],
        "verifySource": "args.verify",
        "fullLocal": [],
        "fullInCi": false,
    })
}

#[test]
fn fresh_pin_retains_template_and_binds_from_the_held_lane() {
    let fixture = Fixture::new();
    let [_, (legacy_cache, _)] = fixture.paths.private_places();
    let legacy_cache = Path::new(&legacy_cache);
    let plan = fixture.plan();
    let pin = plan.to_json();
    assert!(!plan.requires_legacy_check_paths());
    assert_eq!(
        pin["checkEnvTemplate"],
        json!({"S2B9_TARGET": TEMPLATE, "S2B9_FIXED": "fixed"})
    );
    assert_eq!(pin["env"]["S2B9_TARGET"], expected_env(legacy_cache));
    assert_eq!(pin["cache"], json!(["generated"]));
    assert_eq!(pin["setup"], json!(["echo setup {cache}"]));
    assert_eq!(pin["checks"], json!(["echo check {cache}"]));
    assert_eq!(pin["verify"], json!(["echo verify {cache}"]));
    assert_eq!(pin["fullLocal"], json!(["echo full {cache}"]));

    let resumed = Plan::from_pin(&pin, None).unwrap();
    assert!(!resumed.requires_legacy_check_paths());
    assert_eq!(resumed.to_json(), pin);
    assert_eq!(resumed.project().env, plan.project().env);

    let first = fixture.slot(None);
    let second = fixture.slot(None);
    let legacy = fixture.paths.bind_slot(&first, None).unwrap();
    let lane = fixture.paths.bind_slot(&second, None).unwrap();
    let slug = legacy_cache.file_name().unwrap();
    let cache = fixture.home.join("flow-cache-slots").join("2").join(slug);
    let workspace = fixture
        .home
        .join("flow-checks-slots")
        .join("2")
        .join(slug)
        .join("workspace");
    assert_eq!(legacy.cache(), legacy_cache);
    assert_eq!(lane.cache(), cache.as_path());
    assert_eq!(lane.checkout_parent(), workspace.as_path());
    assert_eq!(
        lane.private_places(),
        [
            (workspace.display().to_string(), "<check-workspace>"),
            (cache.display().to_string(), "<cache>"),
        ]
    );
    assert_eq!(
        legacy.bind_check_environment(&resumed).unwrap(),
        resumed.project().env
    );
    let bound_env = lane.bind_check_environment(&resumed).unwrap();
    assert_eq!(bound_env["S2B9_TARGET"], expected_env(&cache));
    assert_eq!(bound_env["S2B9_FIXED"], "fixed");
    assert!(!cache.exists());
    assert!(!workspace.exists());
    lane.create_env_cache(&bound_env).unwrap();
    assert!(cache.is_dir());
    assert!(!legacy_cache.exists());
}

#[test]
fn old_pin_keeps_legacy_paths_and_literal_environment() {
    let fixture = Fixture::new();
    let [_, (cache, _)] = fixture.paths.private_places();
    let literal = format!("{cache}/literal-{{cache}}");
    let pin = legacy_pin(&literal);
    let resumed = Plan::from_pin(&pin, None).unwrap();
    assert!(resumed.requires_legacy_check_paths());
    assert_eq!(resumed.to_json()["env"], pin["env"]);
    assert!(resumed.to_json().get("checkEnvTemplate").is_none());

    let first = fixture.slot(None);
    let second = fixture.slot(None);
    let legacy = fixture.paths.bind_slot(&first, None).unwrap();
    let lane = fixture.paths.bind_slot(&second, None).unwrap();
    assert_eq!(legacy.private_places(), fixture.paths.private_places());
    assert_eq!(
        legacy.bind_check_environment(&resumed).unwrap()["S2B9_TARGET"],
        literal
    );
    assert_eq!(
        legacy.bind_setup_environment(&resumed).unwrap(),
        resumed.setup_environment()
    );
    assert!(lane.bind_check_environment(&resumed).is_err());
    assert!(lane.bind_setup_environment(&resumed).is_err());
}

#[test]
fn nested_binding_changes_the_check_side_of_setup_only() {
    let fixture = Fixture::new();
    let private = fixture
        .paths
        .check_root()
        .join(".nested-slot-0123456789abcdef0123456789abcdef");
    fs::create_dir_all(&private).unwrap();
    let slot = fixture.slot(Some(&private));
    let default = fixture.paths.bind_slot(&slot, None).unwrap();
    let bound = fixture.paths.bind_slot(&slot, Some(&private)).unwrap();

    let writer_cache = default.cache().join("writer");
    let mut pin = fixture.plan().to_json();
    pin["writerCache"] = json!(writer_cache);
    pin["writerEnv"] = json!({"s2b9_fixed": "writer override", "S2B9_WRITER": "{cache}"});
    let resumed = Plan::from_pin(&pin, None).unwrap();
    assert_eq!(
        resumed.writer().cache.as_deref(),
        Some(writer_cache.as_path())
    );
    assert_eq!(
        default.bind_setup_environment(&resumed).unwrap(),
        resumed.setup_environment()
    );

    let slug = default.cache().file_name().unwrap();
    let cache = private.join("cache").join(slug);
    let workspace = private.join("workspaces").join(slug).join("workspace");
    assert_eq!(bound.cache(), cache.as_path());
    assert_eq!(
        bound.private_places(),
        [
            (workspace.display().to_string(), "<check-workspace>"),
            (cache.display().to_string(), "<cache>"),
        ]
    );
    let setup = bound.bind_setup_environment(&resumed).unwrap();
    assert_eq!(setup["S2B9_TARGET"], expected_env(&cache));
    assert_eq!(setup["S2B9_WRITER"], "{cache}");
    assert_eq!(setup["s2b9_fixed"], "writer override");
    if cfg!(windows) {
        assert!(!setup.contains_key("S2B9_FIXED"));
    } else {
        assert_eq!(setup["S2B9_FIXED"], "fixed");
    }
    assert!(!cache.exists());
    assert!(!writer_cache.exists());
    let old = Plan::from_pin(&legacy_pin("literal"), None).unwrap();
    assert!(bound.bind_check_environment(&old).is_err());
}

#[test]
fn template_presence_is_an_explicit_validated_pin_discriminator() {
    let mut pin = legacy_pin("literal");
    pin["env"] = json!({});
    pin["checkEnvTemplate"] = json!({});
    let plan = Plan::from_pin(&pin, None).unwrap();
    assert!(!plan.requires_legacy_check_paths());
    assert_eq!(plan.to_json()["checkEnvTemplate"], json!({}));

    for bad in [json!(null), json!("text"), json!({"PATH": "reserved"})] {
        pin["checkEnvTemplate"] = bad;
        assert!(Plan::from_pin(&pin, None).is_err());
    }
}

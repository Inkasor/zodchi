use super::*;
use std::{cell::RefCell, fs};

const COMMON: &str =
    "## prototype\n\nCommon prototype text.\n\n## working\n\nCommon working text.\n";

struct Fixture {
    cfg: Config,
    journal: Journal,
}

impl Fixture {
    fn new(level: &str) -> Self {
        let root = checks::temp_dir("test", "gateway-project-level-default").unwrap();
        let roles = root.join("roles");
        fs::create_dir_all(&roles).unwrap();
        let run = json!({"workflow": "research", "inputs": {"projectLevel": level}});
        let journal = Journal::create(&root, "level-fixture", &run).unwrap();
        let cfg = Config {
            root: Some(root.clone()),
            jobs_dir: Some(root.join("jobs")),
            home: root.clone(),
            roles_dir: roles,
            codex_bin: root.join("unused"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: true,
        };
        Self { cfg, journal }
    }

    fn text(&self, name: &str, text: &str) {
        fs::write(self.cfg.roles_dir.join(format!("{name}.levels.md")), text).unwrap();
    }

    /// The prompt of the one request the engine would submit for the role `observer`.
    fn prompt(&mut self) -> std::result::Result<String, CallError> {
        let material = json!({"name": "observer", "mode": "expert", "kind": "decisions"});
        let selected = Pick {
            provider: "codex".into(),
            model: "fixture".into(),
            effort: "low".into(),
            account: String::new(),
        };
        let seen = RefCell::new(None);
        let result = run_call_with_submit(
            &mut self.journal,
            &self.cfg,
            Call {
                id: "level-fixture",
                step: "decision",
                round: 1,
                role: "observer",
                pick: &selected,
                schema: &Value::Null,
                prompt: "Original request.".into(),
                writer_workspace: None,
            },
            CallOptions {
                decision: Some(Decision {
                    role: &material,
                    image: PathBuf::from("fixture.png"),
                    sha256: "fixture-image",
                }),
                ..Default::default()
            },
            |_| Ok(()),
            |_, _, body| {
                *seen.borrow_mut() = Some(body["prompt"].as_str().unwrap().to_owned());
                Err(GatewayError("fixture submit".into()))
            },
        );
        match result {
            Err(CallError::Stop { reason, .. }) if reason == "fixture submit" => {
                Ok(seen.into_inner().expect("the request was submitted"))
            }
            Err(error) => Err(error),
            Ok(_) => panic!("the fixture submission cannot succeed"),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.cfg.home);
    }
}

fn block(level: &str, paragraph: &str) -> String {
    format!(
        "Original request.\n\n<zodchi-project-level>\nProject level: {level}\n{paragraph}\n</zodchi-project-level>"
    )
}

fn prompt_of(f: &mut Fixture) -> String {
    match f.prompt() {
        Ok(prompt) => prompt,
        Err(_) => panic!("the request was not built"),
    }
}

#[test]
fn a_role_without_its_own_text_gets_the_common_text() {
    let mut f = Fixture::new("working");
    f.text("default", COMMON);
    assert_eq!(prompt_of(&mut f), block("working", "Common working text."));
}

#[test]
fn a_role_text_without_the_section_of_the_level_falls_back_to_the_common_text() {
    let mut f = Fixture::new("working");
    f.text("observer", "## prototype\n\nRole prototype text.\n");
    f.text("default", COMMON);
    assert_eq!(prompt_of(&mut f), block("working", "Common working text."));
}

#[test]
fn the_text_of_the_role_wins_over_the_common_text() {
    let mut f = Fixture::new("working");
    f.text("observer", "## working\n\nRole working text.\n");
    f.text("default", COMMON);
    assert_eq!(prompt_of(&mut f), block("working", "Role working text."));
}

#[test]
fn a_level_named_by_neither_text_leaves_the_request_unchanged() {
    let mut f = Fixture::new("production");
    f.text("observer", "## working\n\nRole working text.\n");
    f.text("default", COMMON);
    assert_eq!(prompt_of(&mut f), "Original request.");
}

#[test]
fn without_any_text_the_request_is_unchanged() {
    let mut f = Fixture::new("working");
    assert_eq!(prompt_of(&mut f), "Original request.");
}

#[test]
fn an_invalid_common_text_stops_the_request_that_needs_it() {
    let mut f = Fixture::new("working");
    f.text("default", "not a valid level text");
    match f.prompt() {
        Err(CallError::Stop { at, reason }) => {
            assert_eq!(at, "infrastructure");
            assert_eq!(reason, "Project-level guidance is unavailable or invalid.");
        }
        _ => panic!("expected the request to stop on the invalid common text"),
    }
    assert!(f.journal.last("intent", "decision", 1).is_none());
}

#[test]
fn an_invalid_common_text_is_not_read_when_the_role_has_the_section() {
    let mut f = Fixture::new("working");
    f.text("observer", "## working\n\nRole working text.\n");
    f.text("default", "not a valid level text");
    assert_eq!(prompt_of(&mut f), block("working", "Role working text."));
}

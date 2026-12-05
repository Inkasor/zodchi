use serde_json::{json, Map};
use std::{fs, path::PathBuf, process::Command};
use zodchi_core::{config::Config, util::sha256_hex};
use zodchi_flow::{
    args, gateway,
    git::Git,
    journal::{new_run_id, Journal},
    models, verify,
};
use zodchi_flow_engine::{boundary::REVIEWER_GATEWAY_ROLE, checks::ProjectPaths};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zodchi-config-diagnostics-{}", new_run_id()));
        fs::create_dir_all(root.join("repo/.zodchi")).unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        Self(root)
    }

    fn config(&self) -> Config {
        Config {
            root: Some(self.0.join("repo")),
            jobs_dir: Some(self.0.join("jobs")),
            home: self.0.join("home"),
            roles_dir: self.0.join("roles"),
            codex_bin: self.0.join("unused-codex"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: false,
        }
    }

    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(self.0.join("repo"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.0.join("missing-gitconfig"))
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn model_refusals_name_the_effective_role_source_and_reason() {
    let fixture = Fixture::new();
    let cfg = fixture.config();
    let repo = cfg.root.as_ref().unwrap();
    let home_models = cfg.home.join("models.json");
    let repo_models = repo.join(".zodchi/models.json");
    let writer = json!({ "candidates": [{ "provider": "codex", "model": "same" }] });
    fs::write(
        &home_models,
        json!({ "roles": { "expertWriter": writer, "reviewer": writer } }).to_string(),
    )
    .unwrap();
    fs::write(
        &repo_models,
        json!({ "roles": { "reviewer": writer } }).to_string(),
    )
    .unwrap();

    let table = models::table(&cfg, repo, &Map::new()).unwrap();
    let resolve = |codex| models::resolve(&table, &codex, models::WRITER_ROLE, false, &[]);
    let error = resolve(Ok(())).unwrap_err();
    assert!(
        error.contains("reviewer codex/same: the same model as the writer"),
        "{error}"
    );
    assert!(
        error.contains("role source: .zodchi/models.json"),
        "{error}"
    );
    assert!(
        error.contains("role source: models.json in the Zodchi home"),
        "{error}"
    );
    assert!(error.contains("args.models.reviewer.candidates"), "{error}");

    let exhausted =
        models::codex_usable(&json!({ "connected": true, "ordinaryUsageAllowed": false }));
    let error = resolve(exhausted).unwrap_err();
    assert!(
        error.contains("expertWriter codex/same: the Codex subscription has no limit left"),
        "{error}"
    );
    assert!(
        error.contains("role source: models.json in the Zodchi home")
            && error.contains("zodchi account"),
        "{error}"
    );

    let unconfigured = models::codex_usable(&json!({ "accounts": [] }));
    let error = resolve(unconfigured).unwrap_err();
    assert!(
        error.contains("expertWriter codex/same: no Codex subscription is configured"),
        "{error}"
    );

    let overrides = json!({ "reviewer": { "candidates": [] } });
    let table = models::table(&cfg, repo, overrides.as_object().unwrap()).unwrap();
    let error = models::resolve(&table, &Ok(()), models::WRITER_ROLE, false, &[]).unwrap_err();
    assert!(
        error.contains("No candidate for reviewer")
            && error.contains("args.models.reviewer supplies an empty candidates list"),
        "{error}"
    );
    assert!(!error.contains(".zodchi/models.json"), "{error}");

    let overrides =
        json!({ "reviewer": { "candidates": [{ "provider": "codex", "model": "prior-author" }] } });
    let table = models::table(&cfg, repo, overrides.as_object().unwrap()).unwrap();
    let error = models::resolve(
        &table,
        &Ok(()),
        models::WRITER_ROLE,
        false,
        &["codex/prior-author".into()],
    )
    .unwrap_err();
    assert!(
        error.contains("reviewer codex/prior-author: authored part of the inherited candidate"),
        "{error}"
    );
    assert!(
        error.contains("role source: args.models.reviewer"),
        "{error}"
    );

    let overrides =
        json!({ "expertWriter": { "candidates": [{ "provider": "claude", "model": "sonnet" }] } });
    let table = models::table(&cfg, repo, overrides.as_object().unwrap()).unwrap();
    let error = models::resolve(&table, &Ok(()), models::WRITER_ROLE, false, &[]).unwrap_err();
    assert!(
        error.contains(
            "expertWriter claude/sonnet: Claude is not an executor of this run: not enabled"
        ),
        "{error}"
    );
    assert!(
        error.contains("role source: args.models.expertWriter"),
        "{error}"
    );

    let error = models::resolve(&table, &Ok(()), "missingWriter", false, &[]).unwrap_err();
    assert!(
        error.contains("Role missingWriter is missing")
            && error.contains("args.models.missingWriter.candidates"),
        "{error}"
    );
}

#[test]
fn limited_job_names_the_pinned_model_and_explicit_same_step_rerun() {
    let fixture = Fixture::new();
    let cfg = fixture.config();
    let id = new_run_id();
    let step = "review 1";
    let role = REVIEWER_GATEWAY_ROLE;
    let pick = models::Pick::from_json(
        &json!({ "provider": "codex", "model": "pinned-reviewer", "effort": "high" }),
    );
    let run =
        json!({ "runId": id, "workflow": "code-package", "pair": { "reviewer": pick.to_json() } });
    let mut journal = Journal::create(&cfg.home, &id, &json!({ "runId": id })).unwrap();
    journal.write_value("run.json", &run).unwrap();
    let key = gateway::base_key(&id, step, 1);
    let job = cfg.jobs_dir.as_ref().unwrap().join(&key);
    fs::create_dir_all(&job).unwrap();
    let final_job = json!({
        "key": key, "status": "limited", "turnStartedAt": null,
        "error": "The limit of every subscription is used up. --credits lets a call spend ChatGPT credits.",
    });
    fs::write(job.join("final.json"), final_job.to_string()).unwrap();
    let request = json!({ "role": { "model": pick.model, "effort": pick.effort }, "prompt": "Pinned request" });
    let file = "requests/pinned.json";
    journal.write_value(file, &request).unwrap();
    journal
        .append(json!({
            "kind": "intent", "step": step, "attempt": 1, "key": key, "request": file,
            "digest": sha256_hex(request.to_string()), "executor": "local-gateway",
        }))
        .unwrap();

    for _ in 0..2 {
        let call = gateway::Call {
            id: &id,
            step,
            round: 1,
            role,
            pick: &pick,
            schema: &serde_json::Value::Null,
            prompt: String::new(),
            writer_workspace: None,
        };
        let Err(gateway::CallError::Stop { at, reason }) =
            gateway::ask(&mut journal, &cfg, call, |_| Ok(()))
        else {
            panic!("expected the recorded limit to stop the step");
        };
        assert_eq!(at, "gateway limited at review 1");
        assert!(
            reason.contains("codex/pinned-reviewer") && reason.contains(role),
            "{reason}"
        );
        assert!(reason.contains("zodchi account"), "{reason}");
        assert!(
            reason.contains(&format!(
                "zodchi flow code-package --resume {id} --rerun \"review 1\""
            )),
            "{reason}"
        );
        assert!(!reason.contains("--credits"), "{reason}");
    }
    assert_eq!(journal.events().len(), 1);
    assert_eq!(journal.read_value(file).unwrap(), request);
    assert_eq!(journal.read_value("run.json").unwrap(), run);
}

#[test]
fn unknown_verify_field_reports_the_running_release_and_accepted_top_level_fields() {
    let fixture = Fixture::new();
    let cfg = fixture.config();
    let repo = cfg.root.as_ref().unwrap();
    let git = Git::new(repo);
    fixture.git(&["init", "-q"]);
    fs::write(
        repo.join(verify::CONFIG),
        r#"{ "checks": ["fixture"], "futureOption": true }"#,
    )
    .unwrap();
    fixture.git(&["add", verify::CONFIG]);
    fixture.git(&["commit", "-qm", "verification config"]);
    let paths = ProjectPaths::new(&cfg.home, &git).unwrap();
    let args = args::parse(
        &json!({ "repo": repo, "label": "fixture", "brief": "Fixture", "files": ["change.txt"] }),
    )
    .unwrap();
    let error = verify::Plan::load(&git, "HEAD", &args, &paths)
        .unwrap_err()
        .0;
    assert!(
        error.contains(".zodchi/verify.json: unexpected field \"futureOption\""),
        "{error}"
    );
    assert!(
        error.contains(concat!(
            "running Zodchi engine v",
            env!("CARGO_PKG_VERSION")
        )),
        "{error}"
    );
    assert!(error.contains("Allowed top-level fields: setup, checks, verify, full, tools, cache, env, writerEnv, writerBlockedTools, levels, projectLevel, candidateFormatter."), "{error}");
    assert!(error.contains("zodchi release current"), "{error}");
}

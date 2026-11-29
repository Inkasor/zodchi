use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use zodchi_core::{
    config::Config,
    job::{self, Request},
    util::{parse_iso_ms, sha256_hex, write_json_atomic},
};
use zodchi_flow_engine::{
    gateway::{self, Call, CallError},
    journal::{new_run_id, Journal},
    models::Pick,
};

const FINISHED: &str = "2000-01-01T00:00:00.000Z";
const WEEK_MS: i128 = 7 * 86_400_000;

struct Fixture {
    root: PathBuf,
    cfg: Config,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zodchi-retention-{}", new_run_id()));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = Config {
            root: Some(root.clone()),
            jobs_dir: Some(root.join(".agent-tmp/gateway")),
            home,
            roles_dir: root.join("roles"),
            codex_bin: root.join("no-model-binary"),
            accounts: Vec::new(),
            max_parallel_jobs: 1,
            standalone: true,
        };
        Self { root, cfg }
    }

    fn job_dir(&self, key: &str) -> PathBuf {
        job::job_dir(&self.cfg, key).unwrap()
    }

    fn finish(&self, key: &str, mut job: Value) {
        let dir = self.job_dir(key);
        fs::create_dir_all(&dir).unwrap();
        job["key"] = json!(key);
        job["status"] = json!("succeeded");
        job["finishedAt"] = json!(FINISHED);
        job["result"] = json!({ "data": { "answer": "existing result" } });
        write_json_atomic(&dir.join("final.json"), &job).unwrap();
    }

    fn journal(&self, id: &str) -> Journal {
        Journal::create(
            &self.cfg.home,
            id,
            &json!({"workflow": "research", "runId": id}),
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn completion_cut_reuses_one_submission_then_reclaims_at_the_normal_cutoff() {
    let f = Fixture::new();
    let id = "fixture-cut";
    let step = "write";
    let key = gateway::base_key(id, step, 1);
    let mut journal = f.journal(id);
    let role = json!({"name": "writer", "mode": "expert", "model": "gpt-6.2-sol", "effort": "low"});
    let stored = json!({"role": role, "prompt": "Fixture prompt"});
    let file = format!("requests/{key}.json");
    journal.write_value(&file, &stored).unwrap();
    journal.append(json!({
        "kind": "intent", "effect": "gateway job", "executor": "local-gateway",
        "step": step, "attempt": 1, "key": key, "digest": sha256_hex(stored.to_string()), "request": file,
    })).unwrap();
    let (queued, created) = job::submit(
        &f.cfg,
        &Request {
            key: key.clone(),
            role,
            prompt: "Fixture prompt".into(),
            images: Vec::new(),
            credits: false,
            paid: false,
            resume: None,
            keep_thread: None,
            fingerprint: None,
        },
        false,
    )
    .unwrap();
    assert!(created);
    // Simulate a cut after dispatch, before Flow recorded either submission or result.
    f.finish(&key, queued);
    f.finish("ordinary", json!({}));
    let cutoff = parse_iso_ms(FINISHED).unwrap() + WEEK_MS;
    job::sweep_at(&f.cfg, cutoff);
    assert!(f.job_dir("ordinary").exists());
    job::sweep_at(&f.cfg, cutoff + 1);
    assert!(!f.job_dir("ordinary").exists());
    assert!(f.job_dir(&key).exists());

    let mut other = f.cfg.clone();
    other.home = f.root.join("different-home");
    job::sweep_at(&other, cutoff + 1);
    assert!(f.job_dir(&key).exists());

    let (mut journal, _) = Journal::open(&f.cfg.home, id).unwrap();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    let pick = Pick {
        provider: "codex".into(),
        model: "gpt-6.2-sol".into(),
        effort: "low".into(),
        account: String::new(),
    };
    let call = || Call {
        id,
        step,
        round: 1,
        role: "writer",
        pick: &pick,
        schema: &Value::Null,
        prompt: String::new(),
        writer_workspace: None,
    };
    let reconcile = |journal: &mut Journal| match gateway::ask(journal, &f.cfg, call(), |_| Ok(()))
    {
        Ok(answer) => answer,
        Err(CallError::Stop { at, reason }) => panic!("{at}: {reason}"),
        Err(CallError::Context { bytes }) => panic!("unexpected context size {bytes}"),
    };
    assert_eq!(
        reconcile(&mut journal),
        json!({"answer": "existing result"})
    );
    assert_eq!(journal.events().len(), 2);
    assert_eq!(journal.events()[1]["key"], key);
    assert_eq!(journal.events()[1]["kind"], "done");
    assert_eq!(
        fs::read_dir(f.cfg.jobs_dir.as_ref().unwrap())
            .unwrap()
            .count(),
        1
    );
    job::sweep_at(&f.cfg, cutoff + 1);
    assert!(!f.job_dir(&key).exists());
    assert_eq!(
        reconcile(&mut journal),
        json!({"answer": "existing result"})
    );
    assert_eq!(journal.events().len(), 2);
    assert_eq!(
        fs::read_dir(f.cfg.jobs_dir.as_ref().unwrap())
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn legacy_retention_uses_exact_local_intents_and_fails_closed_on_an_unreadable_journal() {
    let f = Fixture::new();
    let id = "fixture-history";
    let mut journal = f.journal(id);
    let cutoff = parse_iso_ms(FINISHED).unwrap() + WEEK_MS + 1;
    let intent = |step: &str, executor: &str| {
        let key = gateway::base_key(id, step, 1);
        f.finish(&key, json!({}));
        json!({
            "kind": "intent", "effect": "gateway job", "executor": executor,
            "step": step, "attempt": 1, "key": key,
        })
    };
    let local = intent("write", "local-gateway");
    let server = intent("remote", "server");
    let local_key = local["key"].as_str().unwrap().to_owned();
    let server_key = server["key"].as_str().unwrap().to_owned();
    let unrelated = gateway::base_key(id, "unrelated", 1);
    f.finish(&unrelated, json!({}));
    journal.append(local).unwrap();
    journal.append(server).unwrap();
    job::sweep_at(&f.cfg, cutoff);
    assert!(f.job_dir(&local_key).exists());
    assert!(!f.job_dir(&server_key).exists());
    assert!(!f.job_dir(&unrelated).exists());

    // Server tenants must never use local Flow journals as retention authority.
    let mut tenant = f.cfg.clone();
    tenant.root = None;
    tenant.jobs_dir = Some(f.root.join("tenant/jobs"));
    let tenant_job = job::job_dir(&tenant, &local_key).unwrap();
    fs::create_dir_all(&tenant_job).unwrap();
    fs::copy(
        f.job_dir(&local_key).join("final.json"),
        tenant_job.join("final.json"),
    )
    .unwrap();
    job::sweep_at(&tenant, cutoff);
    assert!(!tenant_job.exists());
    assert!(f.job_dir(&local_key).exists());

    let path = journal.file("events.jsonl");
    let events = fs::read(&path).unwrap();
    fs::write(&path, b"{\"kind\":\"done\"").unwrap();
    f.finish("ordinary", json!({}));
    job::sweep_at(&f.cfg, cutoff);
    assert!(f.job_dir(&local_key).exists());
    assert!(!f.job_dir("ordinary").exists());

    fs::write(&path, events).unwrap();
    journal
        .append(json!({"kind": "done", "step": "write", "attempt": 2, "result": {}}))
        .unwrap();
    journal
        .append(
            json!({"kind": "done", "step": "write", "attempt": 1, "key": unrelated, "result": {}}),
        )
        .unwrap();
    job::sweep_at(&f.cfg, cutoff);
    assert!(f.job_dir(&local_key).exists());
    journal
        .append(json!({"kind": "done", "step": "write", "attempt": 1, "result": {}}))
        .unwrap();
    job::sweep_at(&f.cfg, cutoff);
    assert!(!f.job_dir(&local_key).exists());
}

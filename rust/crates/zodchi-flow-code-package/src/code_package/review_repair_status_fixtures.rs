use super::super::review_repair_checks::{rr_apply_fix_step, rr_checks_step, RrCheckKey};
use super::super::review_repair_effects::rr_apply_step;
use super::super::review_repair_episode::{RrApplyKind, RrEpisodeId, RrReceiptId};
use super::super::{sha256_hex, Git, Journal};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "repair-status-test-fixtures")]
use super::super::review_repair_writer::{
    rr_record_writer_binding, rr_scope_reply, rr_writer_binding, RrWriterSource,
};
#[cfg(feature = "repair-status-test-fixtures")]
use super::{rr_fix_reply, rr_fix_wait, RrFixGrant};

pub const ID: &str = "rr-replies";
const REPO: &str = "fixture-repo";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("zodchi-rr-replies-{}-{number}", std::process::id()));
            match fs::create_dir(&root) {
                Ok(()) => return Self(root),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("Cannot create fixture: {error}"),
            }
        }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn done(journal: &mut Journal, step: &str, result: Value) -> RrReceiptId {
    let digest = sha256_hex(result.to_string());
    journal
        .append(json!({
            "kind": "done", "step": step, "round": 1, "attempt": 1, "result": result,
        }))
        .unwrap();
    RrReceiptId {
        seq: journal.events().last().unwrap()["seq"].as_u64().unwrap(),
        digest,
    }
}

pub(super) struct Fixture {
    pub(super) journal: Journal,
    pub(super) episode: RrEpisodeId,
    pub(super) tree: String,
    pub(super) used: u32,
    pub(super) last_fix: Option<RrReceiptId>,
    pub(super) failed: RrReceiptId,
    _root: TempRoot,
}

impl Fixture {
    #[cfg(test)]
    pub(super) fn new(used: u32, protected: bool) -> Self {
        Self::with_run(used, protected, &json!({}))
    }

    fn with_run(used: u32, protected: bool, run: &Value) -> Self {
        let root = TempRoot::new();
        let repo = root.0.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init"]).unwrap();
        git.run(&["config", "--local", "user.name", "Fixture"])
            .unwrap();
        git.run(&["config", "--local", "user.email", "fixture@localhost"])
            .unwrap();
        git.run(&["commit", "--allow-empty", "--no-gpg-sign", "-m", "fixture"])
            .unwrap();
        let parent = git.rev("HEAD").unwrap();
        let before_tree = git.rev("HEAD^{tree}").unwrap();
        fs::write(repo.join("claimed.txt"), b"failed candidate\n").unwrap();
        git.run(&["add", "--", "claimed.txt"]).unwrap();
        let tree = git.run(&["write-tree"]).unwrap().trim().to_string();
        assert_ne!(tree, before_tree);

        let mut journal = Journal::create(&root.0.join("home"), ID, run).unwrap();
        // The reply layer consumes an admitted episode; this is not an admission fixture.
        let apply = done(
            &mut journal,
            &rr_apply_step(1),
            json!({ "tree": before_tree }),
        );
        let last_fix = (used != 0).then(|| {
            done(
                &mut journal,
                &rr_apply_fix_step(1, used),
                json!({ "tree": tree }),
            )
        });
        let step = rr_checks_step(1, used);
        let binding = json!({
            "step": step, "round": 1, "fixesUsed": used, "parent": parent, "tree": tree,
            "apply": { "seq": apply.seq, "digest": apply.digest },
            "fix": last_fix.as_ref().map(|id| json!({ "seq": id.seq, "digest": id.digest })),
        });
        journal
            .append(json!({
                "kind": "rr check bound", "step": step, "round": 1, "attempt": 1,
                "digest": sha256_hex(binding.to_string()), "binding": binding,
            }))
            .unwrap();
        let result = if protected {
            json!({
                "tree": tree, "ok": false, "refused": "protected", "paths": ["claimed.txt"],
                "evidence": [],
            })
        } else {
            journal
                .append(json!({
                    "kind": "intent", "step": step, "round": 1, "attempt": 1,
                    "effect": "run checks", "digest": sha256_hex(&tree), "tree": tree,
                }))
                .unwrap();
            json!({ "tree": tree, "ok": false, "evidence": [{ "exitCode": 1 }] })
        };
        let failed = done(&mut journal, &step, result);
        Self {
            journal,
            episode: RrEpisodeId {
                kind: RrApplyKind::Reviewer,
                round: 1,
                parent,
                before_tree,
                repo_norm: REPO.into(),
                claimed: BTreeMap::from([("claimed.txt".into(), false)]),
                source_step: "decision".into(),
                source_seq: 1,
                intent: RrReceiptId {
                    seq: 2,
                    digest: "a".repeat(64),
                },
                apply,
            },
            tree,
            used,
            last_fix,
            failed,
            _root: root,
        }
    }
}

pub(super) fn check_key<'a>(
    episode: &'a RrEpisodeId,
    tree: &'a str,
    used: u32,
    last_fix: Option<&'a RrReceiptId>,
) -> RrCheckKey<'a> {
    RrCheckKey {
        round: episode.round,
        fixes_used: used,
        parent: &episode.parent,
        tree,
        apply_seq: episode.apply.seq,
        apply_digest: &episode.apply.digest,
        last_fix: last_fix.map(|id| (id.seq, id.digest.as_str())),
    }
}

#[cfg(feature = "repair-status-test-fixtures")]
pub struct StatusFixture {
    pub home: PathBuf,
    pub journal: Journal,
    pub waiting: Value,
    pub receipt: Value,
    _root: TempRoot,
}

#[cfg(feature = "repair-status-test-fixtures")]
impl StatusFixture {
    fn pending() -> Fixture {
        Fixture::with_run(
            0,
            false,
            &json!({
                "workflow": "code-package",
                "version": "1",
                "inputs": {"args": {"label": "fixture", "reviewRepair": true}}
            }),
        )
    }

    fn from_pending(f: Fixture, waiting: Value, receipt: Value) -> Self {
        Self {
            home: f._root.0.join("home"),
            journal: f.journal,
            waiting,
            receipt,
            _root: f._root,
        }
    }

    pub fn fix() -> Self {
        let mut f = Self::pending();
        let key = check_key(&f.episode, &f.tree, f.used, f.last_fix.as_ref());
        let waiting = rr_fix_wait(&mut f.journal, &key, &f.failed).unwrap();
        let receipt = rr_fix_reply(
            &f.journal,
            &waiting,
            &RrFixGrant {
                turns: 2,
                direction: Some("Keep the interface.".into()),
            },
        )
        .unwrap();
        Self::from_pending(f, waiting, receipt)
    }

    pub fn scope() -> Self {
        let mut f = Self::pending();
        let binding = rr_writer_binding(
            &f.journal,
            RrWriterSource::Fix {
                episode: &f.episode,
                number: 1,
                failed_tree: &f.tree,
                failed: &f.failed,
            },
        )
        .unwrap();
        rr_record_writer_binding(&mut f.journal, &binding).unwrap();
        let turn = format!("{} continue 1", binding.step);
        done(&mut f.journal, &turn, json!({"status": "done"}));
        f.journal
            .append(json!({
                "kind": "scope allowed", "step": binding.apply_step, "round": 1,
                "attempt": 1, "files": ["legacy.txt"],
            }))
            .unwrap();
        f.journal
            .append(json!({
                "kind": "waiting", "reason": "rr writer scope", "step": binding.apply_step,
                "round": 1, "attempt": 1, "writerStep": binding.step, "turn": turn,
                "writerAttempt": 1, "bindingDigest": binding.digest, "scope": ["extra.txt"],
            }))
            .unwrap();
        let waiting = f.journal.events().last().unwrap().clone();
        let receipt = rr_scope_reply(&f.journal, &waiting, &waiting["scope"]).unwrap();
        Self::from_pending(f, waiting, receipt)
    }
}

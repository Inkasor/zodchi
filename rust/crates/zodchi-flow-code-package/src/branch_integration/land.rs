//! Publish a checked queue prefix from the target's own worktree.

use super::{
    common_dir, direct_commit,
    runner::{epoch_ref, new_batch, oid, validate_green, Epoch},
    target_tip, Queue,
};
use crate::integrate::field;
use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_core::util::{fail, iso, sha256_hex, write_atomic, GatewayError, Result};
use zodchi_flow_engine::{boundary::cut, git::Git};

pub(crate) fn land(
    git: &Git,
    home: &Path,
    target: &str,
    reference: &str,
    commit: &str,
) -> Result<Value> {
    if !epoch_ref(reference) || !oid(commit) {
        return fail("Queue landing requires an exact epoch ref and full green commit ID.");
    }
    let common = common_dir(git)?;
    let queue = Queue::new(home, &common, target)?;
    let locked = queue.lock_existing()?;
    let mut state = queue.read()?;
    let live = checked_out_tip(git, target)?;
    clean_checkout(git)?;

    if let Some(landed) = state["landed"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|receipt| receipt["result"]["reference"] == reference)
    {
        let result = &landed["result"];
        if result["branch"] != target || result["commit"] != commit || live != commit {
            return fail(
                "The recorded landing does not match the requested commit and live target.",
            );
        }
        return Ok(result.clone());
    }

    let epoch = Epoch::read(&state)?;
    if epoch.reference != reference
        || epoch.expected != Some(commit)
        || direct_commit(git, reference)?.as_deref() != Some(commit)
    {
        return fail("The requested epoch and commit differ from the recorded green queue tip.");
    }
    let base = epoch.base.to_owned();
    let count = epoch.head;
    let intent = state["landIntent"].clone();
    if live != base && (intent.is_null() || live != commit) {
        return fail(format!("Target {target} moved from {base} to {live}."));
    }
    validate_green(git, home, &state, &epoch)?;
    let proof = sha256_hex(state["batch"].to_string());

    let action = if intent.is_null() {
        let action = format!("zodchi: land {:032x}", rand::random::<u128>());
        state["landIntent"] = json!({
            "branch": target, "reference": reference, "base": base, "commit": commit,
            "count": count, "proof": proof, "action": action, "at": iso(),
        });
        locked.save(&state)?;
        cut("branch landing intent");
        action
    } else {
        if intent["branch"] != target
            || intent["reference"] != reference
            || intent["base"] != base
            || intent["commit"] != commit
            || intent["count"] != count
            || intent["proof"] != proof
        {
            return fail("The pending landing intent differs from the requested green prefix.");
        }
        field(&intent, "action")?.to_owned()
    };

    if base != commit {
        if live == base {
            if moved_by_intent(git, target, commit, &action, false)? {
                return fail(
                    "The target moved back to the base after this landing. Inspect its history.",
                );
            }
            let hooks = queue.dir.join("land-hooks");
            write_guard(&hooks)?;
            clean_checkout(git)?;
            if checked_out_tip(git, target)? != base {
                return fail("The target moved before the fast-forward.");
            }
            git.run_env(
                &[
                    "--no-replace-objects",
                    "-c",
                    "core.logAllRefUpdates=true",
                    "-c",
                    "maintenance.auto=false",
                    "--config-env=core.hooksPath=ZODCHI_LAND_HOOKS",
                    "merge",
                    "--ff-only",
                    "--no-edit",
                    "--no-squash",
                    "--no-autostash",
                    "--no-overwrite-ignore",
                    commit,
                ],
                &[
                    ("ZODCHI_LAND_HOOKS", hooks.into_os_string()),
                    ("ZODCHI_LAND_TARGET", target.into()),
                    ("ZODCHI_LAND_BASE", base.as_str().into()),
                    ("ZODCHI_LAND_COMMIT", commit.into()),
                    ("GIT_REFLOG_ACTION", action.as_str().into()),
                    ("GIT_NO_LAZY_FETCH", "1".into()),
                ],
                None,
            )?;
            cut("branch landing ref");
        }
        if !moved_by_intent(git, target, commit, &action, true)? {
            return fail(
                "The target reached the green commit without this landing's recorded fast-forward.",
            );
        }
    }
    if checked_out_tip(git, target)? != commit {
        return fail("The target moved before the landing could be recorded.");
    }
    clean_checkout(git)?;

    let result = json!({
        "status": "landed", "branch": target, "reference": reference, "base": base,
        "commit": commit, "count": count,
    });
    let old_batch = state["batch"].clone();
    let entries = state["entries"]
        .as_array_mut()
        .expect("validated queue entries");
    entries.drain(..count);
    state["batch"] = if entries.is_empty() {
        Value::Null
    } else {
        let mut next = new_batch(commit);
        next["hold"] = old_batch["hold"].clone();
        next["pending"] = old_batch["pending"].clone();
        next
    };
    if state["landed"].is_null() {
        state["landed"] = json!([]);
    }
    let receipt =
        json!({ "result": result, "intent": state["landIntent"], "batch": old_batch, "at": iso() });
    state["landed"]
        .as_array_mut()
        .expect("validated landing history")
        .push(receipt);
    state
        .as_object_mut()
        .expect("validated queue")
        .remove("landIntent");
    // Save the receipt and the next FIFO in one replacement under the admission lock.
    locked.save(&state)?;
    cut("branch landing result");
    Ok(result)
}

fn checked_out_tip(git: &Git, target: &str) -> Result<String> {
    let head = git.run(&["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])?;
    if head.trim_end_matches(['\r', '\n']) != target {
        return fail("Landing requires the specified target branch checked out in this worktree.");
    }
    target_tip(git, target)
}

fn clean_checkout(git: &Git) -> Result<()> {
    if !git
        .run(&[
            "--no-replace-objects",
            "status",
            "--porcelain=v1",
            "-z",
            "-uall",
            "--ignore-submodules=none",
        ])?
        .is_empty()
    {
        return fail("Landing requires a clean target checkout.");
    }
    let dir = git.run(&["rev-parse", "--absolute-git-dir"])?;
    let dir = Path::new(dir.trim_end_matches(['\r', '\n']));
    for name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_START",
    ] {
        if dir.join(name).try_exists()? {
            return fail(
                "Landing requires a target checkout without an in-progress Git operation.",
            );
        }
    }
    Ok(())
}

fn moved_by_intent(
    git: &Git,
    target: &str,
    commit: &str,
    action: &str,
    latest: bool,
) -> Result<bool> {
    let action = format!("{action}: Fast-forward");
    let filter = format!("--grep-reflog={action}");
    let mut args = vec![
        "--no-replace-objects",
        "reflog",
        "show",
        "-1",
        "--format=%H%x09%gs",
    ];
    if !latest {
        args.extend(["--fixed-strings", filter.as_str()]);
    }
    args.extend([target, "--"]);
    Ok(git.run(&args)?.trim_end_matches(['\r', '\n']) == format!("{commit}\t{action}"))
}

// The preflight and Git's merge run separately. The prepared ref transaction
// checks the old OID and the target while Git holds the ref locks, so even an
// independently advanced ancestor of the green tip cannot be fast-forwarded.
fn write_guard(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let hook = dir.join("reference-transaction");
    let script = br#"#!/bin/sh
test "$1" = prepared || exit 0
while read -r old new ref; do
    case "$ref" in
        ORIG_HEAD) test "$new" = "$ZODCHI_LAND_BASE" || exit 1 ;;
        AUTO_MERGE) case "$new" in *[!0]*) exit 1 ;; esac ;;
        HEAD|"$ZODCHI_LAND_TARGET")
            test "$new" = "$ZODCHI_LAND_COMMIT" || exit 1
            if test "$old" != "$ZODCHI_LAND_BASE"; then
                case "$old" in *[!0]*) exit 1 ;; esac
            fi
            test "$(git symbolic-ref --quiet --no-recurse HEAD)" = "$ZODCHI_LAND_TARGET" || exit 1
            test "$(git --no-replace-objects rev-parse --verify --end-of-options "$ref")" = "$ZODCHI_LAND_BASE" || exit 1 ;;
        *) exit 1 ;;
    esac
done
"#;
    if fs::read(&hook).ok().as_deref() != Some(script.as_slice()) {
        write_atomic(&hook, script)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(hook, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

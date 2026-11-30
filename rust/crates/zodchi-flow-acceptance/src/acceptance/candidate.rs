//! Validation for trusted, committed candidate test programs.

/// Use ordinary Windows drive and UNC spellings at the Node boundary.
pub(super) fn node_path(path: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use std::path::{Component, Prefix};
        if let Some(Component::Prefix(prefix)) = path.components().next() {
            let (skip, mut ordinary) = match prefix.kind() {
                Prefix::VerbatimDisk(_) if path.has_root() => (4, Vec::new()),
                Prefix::VerbatimUNC(_, _) => (8, vec![u16::from(b'\\'); 2]),
                _ => return path.to_path_buf(),
            };
            ordinary.extend(path.as_os_str().encode_wide().skip(skip));
            return std::ffi::OsString::from_wide(&ordinary).into();
        }
    }
    path.to_path_buf()
}

use super::plan;
use serde_json::{json, Value};
use std::{fs, io, path::Path};
use zodchi_core::util::{fail, pause, GatewayError, Result};
use zodchi_flow_engine::{boundary, checks, git::Git, video_media as media};

pub(super) fn browser_plan(raw: &Value, repo: &Path) -> Result<Value> {
    let browser = &raw["browser"];
    media::fields(browser, &["node", "executable", "variable"], "browser")?;
    let variable = browser
        .get("variable")
        .map(|v| media::text(v, "browser.variable"))
        .transpose()?
        .unwrap_or(checks::DEFAULT_BROWSER_VARIABLE);
    if !checks::valid_browser_variable(variable) {
        return fail("browser.variable must be a distinct uppercase environment variable name.");
    }
    let node = if let Some(node) = browser.get("node") {
        plan::pin(repo, node, "browser.node")?
    } else {
        media::pin(&fs::canonicalize(plan::from_path("node")?)?)?
    };
    Ok(
        json!({ "node": node, "executable": plan::pin(repo, &browser["executable"], "browser.executable")?, "variable": variable }),
    )
}

pub(super) fn scenario(git: &Git, head: &str, raw: &Value) -> Result<Value> {
    plan::relative(&raw["test"], "scenario.test")?;
    let path = media::text(&raw["test"], "scenario.test")?;
    let entry = git.entry_at(head, path)?;
    if !entry
        .is_some_and(|(mode, kind, _)| kind == "blob" && (mode == "100644" || mode == "100755"))
    {
        return fail("scenario.test must be a regular file in the pinned commit.");
    }
    let frames = match raw.get("frames") {
        Some(value) => plan::list(value, "scenario.frames", 0, 32)?,
        None => &[],
    };
    for (i, frame) in frames.iter().enumerate() {
        plan::relative(frame, "frame")?;
        let name = media::text(frame, "frame")?;
        if name.contains('/') || frames[..i].contains(frame) {
            return fail("Frames must be distinct direct filenames.");
        }
    }
    let mut result = raw.clone();
    result["frames"] = json!(frames);
    result["timeoutSeconds"] = json!(plan::seconds(
        &raw["timeoutSeconds"],
        120,
        1200,
        "timeoutSeconds"
    )?);
    Ok(result)
}

/// Create a private Git checkout with the actual commit as HEAD and only local object reads.
pub(super) fn checkout(repo: &Path, dir: &Path, head: &str, tree: &str) -> Result<()> {
    fs::create_dir(dir)?;
    boundary::cut("acceptance checkout staging");
    let snapshot = Git::new(repo).init_snapshot(dir)?;
    snapshot.run(&[
        "reset",
        "--hard",
        "--quiet",
        "--no-recurse-submodules",
        head,
    ])?;
    check_checkout(dir, head, tree)
}

pub(super) fn publish_checkout(staging: &Path, dir: &Path) -> Result<()> {
    rename_checkout(staging, dir, pause).map_err(|error| {
        GatewayError(format!(
            "Cannot publish candidate checkout from {} to {}: {error}",
            staging.display(),
            dir.display()
        ))
    })
}

const ERROR_SHARING_VIOLATION: i32 = 32;

fn rename_checkout(staging: &Path, dir: &Path, mut wait: impl FnMut(u64)) -> io::Result<()> {
    // The caller holds the run lock. Also check for a destination that appeared
    // outside the workflow, including a dangling link, before every rename.
    let mut delays = [50, 100, 150, 200, 250, 250].into_iter();
    loop {
        match fs::symlink_metadata(dir) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination already exists",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        match fs::rename(staging, dir) {
            // A Windows handle may still be closing after staging was validated.
            Err(error)
                if cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) =>
            {
                let Some(delay) = delays.next() else {
                    return Err(error);
                };
                wait(delay);
            }
            result => return result,
        }
    }
}

/// Generated files must be ignored; tracked modifications and untracked files invalidate evidence.
pub(super) fn check_checkout(dir: &Path, head: &str, tree: &str) -> Result<()> {
    let git = Git::new(dir);
    if git.rev("HEAD^{commit}")? != head
        || git.rev("HEAD^{tree}")? != tree
        || !git.dirty()?.is_empty()
    {
        return fail("The candidate checkout no longer matches its pinned commit and tree.");
    }
    Ok(())
}

pub(super) fn setup(raw: &Value) -> Result<Value> {
    let commands = match raw.get("setup") {
        Some(value) => plan::list(value, "setup", 0, 32)?,
        None => &[],
    };
    for command in commands {
        if media::text(command, "setup command")?.len() > 8192 {
            return fail("A setup command cannot exceed 8192 bytes.");
        }
    }
    if !commands.is_empty() {
        checks::preflight()?;
    }
    Ok(json!(commands))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn node_path_uses_ordinary_drive_and_unc_spellings() {
        let drive_root = r"C:\";
        let drive_driver = format!(r"{drive_root}smoke run\browser-driver.mjs");
        let drive_config = format!(r"{drive_root}smoke run\input.json");
        let verbatim_driver = format!(r"\\?\{drive_driver}");
        let volume = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\input.json";
        for (path, expected) in [
            (verbatim_driver.as_str(), drive_driver.as_str()),
            (
                r"\\?\UNC\server\share\smoke run\input.json",
                r"\\server\share\smoke run\input.json",
            ),
            (drive_config.as_str(), drive_config.as_str()),
            (volume, volume),
        ] {
            assert_eq!(
                node_path(Path::new(path)).as_os_str(),
                std::ffi::OsStr::new(expected)
            );
        }
    }

    #[test]
    fn plans_candidate_browser_variable_names() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut raw = json!({ "browser": { "node": "Cargo.toml", "executable": "Cargo.toml" } });
        assert_eq!(
            browser_plan(&raw, repo).unwrap()["variable"],
            "ZODCHI_ACCEPTANCE_CHROMIUM"
        );

        let rejected = checks::browser_variable_cases()
            .into_iter()
            .filter(|(_, accepted)| !accepted);
        for (variable, _) in rejected {
            raw["browser"]["variable"] = json!(variable);
            let result = browser_plan(&raw, repo);
            assert!(result.is_err(), "{variable:?}: {result:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn checkout_publication_retries_a_windows_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;

        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                checks::remove(&self.0);
            }
        }

        let scratch = Scratch(checks::temp_dir("test", "candidate-publication").unwrap());
        let staging = scratch.0.join("candidate-checkout-staging");
        let published = scratch.0.join("candidate-checkout");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("fixture.mjs"), "fixture").unwrap();
        // Open the directory itself without FILE_SHARE_DELETE to block its rename.
        let mut lock = Some(
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0x3) // FILE_SHARE_READ | FILE_SHARE_WRITE
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(&staging)
                .unwrap(),
        );

        let mut waited_ms = 0;
        let error = rename_checkout(&staging, &published, |delay| waited_ms += delay).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
        assert_eq!(waited_ms, 1_000);
        assert!(staging.is_dir() && !published.exists());

        let conflict = rename_checkout(&staging, &published, |_| {
            fs::create_dir(&published).unwrap();
        })
        .unwrap_err();
        assert_eq!(conflict.kind(), io::ErrorKind::AlreadyExists);
        assert!(staging.join("fixture.mjs").is_file());
        fs::remove_dir(&published).unwrap();

        rename_checkout(&staging, &published, |_| {
            // Release only after a proven failed rename, independent of thread scheduling.
            drop(lock.take().expect("only the first rename should fail"));
        })
        .unwrap();
        assert!(lock.is_none() && !staging.exists());
        assert_eq!(
            fs::read_to_string(published.join("fixture.mjs")).unwrap(),
            "fixture"
        );

        let missing = rename_checkout(&staging, &scratch.0.join("missing"), |_| {
            panic!("missing staging must fail without a retry");
        })
        .unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }
}

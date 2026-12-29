//! A profile in a checkout is not evidence that this user approved its checks.
//! Keep approvals outside the project and outside the temporary fallback store.

use crate::ask::Refusal;
use crate::host::Isolation;
use crate::project::Project;
use crate::scripts::{Packages, Scripts};
use serde_json::{json, Value};
use std::collections::{hash_map::RandomState, BTreeSet};
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use zodchi_disk::{Fault, Kind, Root};
use zodchi_patch::{Digest, RelPath};
use zodchi_profile::Profile;

const REVIEW_CONTEXT: &str = "Even identical checks require review and explicit approval in the same client, project and isolation context as the intended edit. Repeat the review there and grant fresh consent only if you agree.";

/// Pin consent to the real directory, not just its spelling. Reopening it
/// detects displacement while a command was being prepared.
pub(crate) fn identity(root: &Root, isolation: &Isolation) -> Result<Value, Refusal> {
    let key = |folder: &Root| {
        folder
            .stat(Path::new(""))
            .map(|(_, stamp)| (stamp.volume, stamp.file))
    };
    let (volume, file) = key(root).map_err(refused)?;
    let current = zodchi_disk::open(root.path()).map_err(refused)?;
    if key(&current).map_err(refused)? != (volume, file) {
        return Err(Refusal::new(
            "consent",
            "the project folder moved or was replaced",
            REVIEW_CONTEXT,
        ));
    }
    let mode = match isolation {
        Isolation::None => json!("none"),
        Isolation::Host => json!("host"),
        Isolation::Client(path) => json!(["client", path.as_os_str().as_encoded_bytes()]),
    };
    Ok(json!([
        root.path().as_os_str().as_encoded_bytes(),
        volume,
        file.to_string(),
        mode
    ]))
}

pub(crate) struct Review<'a> {
    root: &'a Root,
    id: String,
    checks: Vec<Value>,
    isolation: &'static str,
}

fn refused(fault: Fault) -> Refusal {
    Refusal::new(&fault.place, &fault.reason, &fault.next)
}

/// Also bind the common indirect commands that can change while the profile
/// stays identical. Package scripts are collected separately. This is not a snapshot of
/// all transitive code: only approve projects and installed tools you trust.
fn definitions(argv: &[String], paths: &mut BTreeSet<PathBuf>) {
    let Some((tool, args)) = argv.split_first() else {
        return;
    };
    let local = |name: &str| {
        RelPath::parse(name)
            .ok()
            .map(|path| PathBuf::from(path.as_str()))
    };
    let option = |flag: &str| {
        args.windows(2).find_map(|pair| match pair {
            [key, value] if key == flag => local(value),
            _ => None,
        })
    };
    match tool.as_str() {
        "cargo" => {
            let manifest = option("--manifest-path").unwrap_or_else(|| "Cargo.toml".into());
            paths.insert(manifest.with_file_name("build.rs"));
            paths.insert(manifest);
        }
        "pytest" | "ruff" | "mypy" => {
            let mut folders = vec![PathBuf::new()];
            if tool == "pytest" {
                if let [folder] = args {
                    folders.extend(local(folder));
                }
            }
            for folder in folders {
                for name in [
                    "pyproject.toml",
                    "setup.cfg",
                    "pytest.ini",
                    "conftest.py",
                    "requirements.txt",
                ] {
                    paths.insert(folder.join(name));
                }
            }
        }
        "node" | "dotnet" => {
            for arg in args {
                let script = arg.ends_with(".js") || arg.ends_with(".cjs") || arg.ends_with(".mjs");
                if script || arg.ends_with(".csproj") || arg.ends_with(".sln") {
                    paths.extend(local(arg));
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn review<'a>(
    project: &'a Project,
    isolation: &Isolation,
) -> Result<Review<'a>, Refusal> {
    bind(
        project.root(),
        isolation,
        project.reviewed(),
        &project.definitions.scripts,
    )
}

/// This also works directly on the profile being published: never re-read
/// untrusted project settings to decide what was just approved by --write.
pub(crate) fn prepare<'a, 'p>(
    root: &'a Root,
    isolation: &Isolation,
    selected: impl IntoIterator<Item = (&'p Profile, &'p Digest)>,
) -> Result<Review<'a>, Refusal> {
    let selected: Vec<_> = selected.into_iter().collect();
    let mut packages = Packages::default();
    for (profile, _) in &selected {
        for check in profile.checks() {
            packages.add(root, &check.command.argv)?;
        }
    }
    bind(root, isolation, selected, &packages.read(root)?)
}

fn bind<'a, 'p>(
    root: &'a Root,
    isolation: &Isolation,
    selected: impl IntoIterator<Item = (&'p Profile, &'p Digest)>,
    scripts: &Scripts,
) -> Result<Review<'a>, Refusal> {
    let mut paths = BTreeSet::new();
    let mut profiles = Vec::new();
    let mut checks = Vec::new();
    for (profile, digest) in selected {
        profiles.push(digest.to_string());
        for check in profile.checks() {
            definitions(&check.command.argv, &mut paths);
            let mut command = json!({
                "profile": profile.name(),
                "check": check.name,
                "argv": check.command.argv,
                "timeoutMs": check.command.timeout_ms,
            });
            if let Some(item) = command.as_object_mut().filter(|_| check.compare_defaults) {
                item.insert("compare".into(), json!("defaults"));
                item.insert(
                    "runs".into(),
                    json!("before the edit and after each applied attempt"),
                );
            }
            if let Some(item) = command.as_object_mut().filter(|_| !check.codes.is_empty()) {
                item.insert("codes".into(), json!(check.codes));
            }
            checks.push(command);
        }
    }
    let mut sources = scripts.sources.clone();
    for path in paths {
        let mut bytes = Vec::new();
        match root.read(&path, 1_048_576, &mut bytes) {
            Ok(_) => {
                sources.insert(path, Digest::of(&bytes).to_string());
            }
            Err(fault) if fault.kind == Kind::Missing => {}
            Err(fault) => return Err(refused(fault)),
        }
    }
    let project = identity(root, isolation)?;
    let sources: Vec<_> = sources.into_iter().collect();
    let key = json!(["profile-v1", project, profiles, sources]);
    let id = Digest::of(key.to_string().as_bytes()).to_string();
    let isolation = if *isolation == Isolation::None {
        "none"
    } else {
        "sandbox"
    };
    Ok(Review {
        root,
        id,
        checks,
        isolation,
    })
}

impl Review<'_> {
    /// Revalidate after potentially blocking patch input, before launching anything.
    pub(crate) fn recheck(&self, project: &Project, isolation: &Isolation) -> Result<(), Refusal> {
        if self.id != prepare(project.root(), isolation, project.reviewed())?.id {
            return Err(Refusal::new(
                "consent",
                "the check definitions changed while preparing the edit",
                REVIEW_CONTEXT,
            ));
        }
        Ok(())
    }

    pub(crate) fn ask(&self) -> Value {
        let risk = if self.isolation == "none" {
            "without a sandbox, with the user's rights"
        } else {
            "in the sandbox"
        };
        let next = format!("Show the user the project and all commands in review. They can run arbitrary project code {risk}. {REVIEW_CONTEXT} Ask for consent to use these profiles for future edits only if the user trusts this project. Only on yes run init --trust {} in that same context, then retry the original request.", self.id);
        json!({
            "ok": false,
            "state": "unchanged",
            "place": "consent",
            "reason": "these project checks have no matching local approval",
            "next": next,
            "project": self.root.path().to_string_lossy(),
            "review": self.checks,
            "approval": self.id,
            "isolation": self.isolation,
            "attempts": 0,
            "calls": 0,
        })
    }

    fn name(&self, folder: &Root) -> Result<PathBuf, Refusal> {
        if folder.path().starts_with(self.root.path()) {
            return Err(Refusal::new(
                "consent",
                "the approval folder is inside the project",
                "use a user data folder outside the project",
            ));
        }
        Ok(format!("{}.approved", self.id).into())
    }

    pub(crate) fn allowed(&self, data: &Path) -> Result<bool, Refusal> {
        let folder = match zodchi_disk::open(data) {
            Ok(folder) => folder,
            Err(fault) if fault.kind == Kind::Missing => return Ok(false),
            Err(fault) => return Err(refused(fault)),
        };
        let mut bytes = Vec::new();
        match folder.read(&self.name(&folder)?, self.id.len() as u64, &mut bytes) {
            Ok(_) => Ok(bytes == self.id.as_bytes()),
            Err(fault) if fault.kind == Kind::Missing => Ok(false),
            Err(fault) => Err(refused(fault)),
        }
    }

    pub(crate) fn remember(&self, data: &Path) -> Result<(), Refusal> {
        if self.allowed(data)? {
            return Ok(());
        }
        let folder = crate::world::open_folder(data).map_err(refused)?;
        let name = self.name(&folder)?;
        let spare = format!(".approval-{:016x}", RandomState::new().hash_one(&name));
        let staged = folder.temporary(Path::new(&spare), self.id.as_bytes(), 0o600);
        staged
            .and_then(|file| file.move_new(&name))
            .map_err(refused)?;
        folder.sync(Path::new("")).map_err(refused)
    }

    pub(crate) fn approve(&self, id: &str, data: &Path) -> Result<Value, Refusal> {
        if id != self.id {
            return Err(Refusal::new(
                "consent",
                "the reviewed project, isolation or profiles changed",
                REVIEW_CONTEXT,
            ));
        }
        self.remember(data)?;
        Ok(
            json!({"ok":true, "state":"approved", "next":"The reviewed checks are approved locally. No checks ran. Resume the original request."}),
        )
    }
}

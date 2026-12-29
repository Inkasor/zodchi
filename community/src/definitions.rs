//! Files that govern the checks of any profile in this project. Denials use
//! portable profile keys and, on Windows, the original ordinal spellings.

use crate::ask::Refusal;
use crate::scripts::{Packages, Scripts};
use std::collections::BTreeSet;
use std::path::Path;
use zodchi_disk::Root;
use zodchi_patch::RelPath;
use zodchi_profile::Profile;

/// Only for denials: an uncertain comparison must never grant access.
#[cfg(windows)]
pub(crate) fn ordinal(a: &str, b: &str) -> bool {
    zodchi_disk::ordinal_equal(a, b).unwrap_or(true)
}

pub(crate) fn sensitive(path: &str) -> bool {
    #[cfg(windows)]
    {
        zodchi_patch::closed(path)
            || path.split('/').any(|part| {
                [".env", "id_rsa", "id_ed25519"]
                    .iter()
                    .any(|name| ordinal(part, name))
                    || part
                        .strip_prefix('.')
                        .and_then(|rest| rest.split_once('.'))
                        .is_some_and(|(stem, _)| ordinal(stem, "env"))
                    || part
                        .rsplit_once('.')
                        .is_some_and(|(_, ext)| ordinal(ext, "key") || ordinal(ext, "pem"))
            })
    }
    #[cfg(not(windows))]
    zodchi_patch::closed(path)
}

/// Keep distinct Windows spellings even when they share a portable key.
#[derive(Default)]
pub(crate) struct Denials {
    keys: BTreeSet<String>,
    #[cfg(windows)]
    spellings: BTreeSet<String>,
}

impl Denials {
    pub(crate) fn insert(&mut self, path: &RelPath) {
        self.keys.insert(path.key().to_owned());
        #[cfg(windows)]
        self.spellings.insert(path.as_str().to_owned());
    }

    fn exact(&self, key: &str, raw: &str) -> bool {
        #[cfg(windows)]
        if self.spellings.iter().any(|name| ordinal(raw, name)) {
            return true;
        }
        #[cfg(not(windows))]
        let _ = raw;
        self.keys.contains(key)
    }

    pub(crate) fn under(&self, mut key: &str, mut raw: &str) -> bool {
        while !self.keys.is_empty() {
            if self.exact(key, raw) {
                return true;
            }
            let (Some((parent, _)), Some((original, _))) =
                (key.rsplit_once('/'), raw.rsplit_once('/'))
            else {
                break;
            };
            key = parent;
            raw = original;
        }
        false
    }
}

pub(crate) struct Definitions {
    named: Denials,
    inputs: Denials,
    pub(crate) scripts: Scripts,
}

impl Definitions {
    pub(crate) fn collect<'a>(
        root: &Root,
        profiles: impl Iterator<Item = &'a Profile>,
    ) -> Result<Self, Refusal> {
        let mut packages = Packages::default();
        let mut named = Denials::default();
        let mut inputs = Denials::default();
        for check in profiles.flat_map(Profile::checks) {
            packages.add(root, &check.command.argv)?;
            for path in &check.inputs {
                inputs.insert(path);
            }
            for argument in &check.command.argv {
                if let Some(path) = local(root, "", argument) {
                    named.insert(&path);
                }
            }
        }
        Ok(Self {
            named,
            inputs,
            scripts: packages.read(root)?,
        })
    }

    pub(crate) fn contains(&self, path: &RelPath) -> bool {
        let key = path.key();
        // Only declared inputs also protect descendants, not arguments like `npm --prefix web`.
        self.referenced(path) || conventional(key) || self.inputs.under(key, path.as_str())
    }

    pub(crate) fn referenced(&self, path: &RelPath) -> bool {
        self.named.exact(path.key(), path.as_str())
            || self.scripts.named.exact(path.key(), path.as_str())
    }
}

/// A literal path, an option value or a pytest node ID. Resolve relative
/// components lexically, never following a link or leaving the project.
pub(crate) fn local(root: &Root, folder: &str, argument: &str) -> Option<RelPath> {
    let value = match argument.split_once('=') {
        Some((option, value)) if option.starts_with('-') => value,
        _ => argument,
    };
    let value = value
        .split("::")
        .next()?
        .trim_matches(['\'', '"'])
        .replace('\\', "/");
    let absolute = Path::new(&value);
    let (base, relative) = if absolute.is_absolute() {
        ("", absolute.strip_prefix(root.path()).ok()?.to_str()?)
    } else {
        (folder, value.as_str())
    };
    let mut parts = Vec::new();
    for part in base.split('/').chain(relative.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    RelPath::parse(&parts.join("/")).ok()
}

/// Conventional runners, manifests, locks, configuration and test locations.
/// Match components, not substrings such as `contest` or `inspector`.
fn conventional(key: &str) -> bool {
    let mut parts = key.rsplit('/');
    let name = parts.next().unwrap_or(key);
    if parts.any(|dir| {
        matches!(
            dir,
            "test"
                | "tests"
                | "__tests__"
                | "checks"
                | "cases"
                | "spec"
                | "specs"
                | "e2e"
                | "cypress"
                | ".cargo"
                | ".github"
                | ".husky"
        )
    }) {
        return true;
    }
    let around = |start: &str, end: &str| name.starts_with(start) && name.ends_with(end);
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    matches!(
        name,
        "package.json"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "pnpm-lock.yaml"
            | "pnpm-workspace.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "jsconfig.json"
            | ".npmrc"
            | ".eslintignore"
            | ".eslintrc"
            | ".prettierignore"
            | ".prettierrc"
            | ".yarnrc.yml"
            | "cargo.toml"
            | "cargo.lock"
            | "build.rs"
            | "rust-toolchain"
            | "rust-toolchain.toml"
            | "rustfmt.toml"
            | "clippy.toml"
            | "pyproject.toml"
            | "setup.cfg"
            | "setup.py"
            | "tox.ini"
            | "pytest.ini"
            | "conftest.py"
            | "ruff.toml"
            | ".ruff.toml"
            | "mypy.ini"
            | "pyrightconfig.json"
            | ".pylintrc"
            | "pylintrc"
            | "uv.lock"
            | "poetry.lock"
            | "pipfile"
            | "pipfile.lock"
            | "global.json"
            | "nuget.config"
            | "bsl-analyzer.toml"
            | "makefile"
            | "gnumakefile"
            | "justfile"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "cmakelists.txt"
    ) || matches!(ext, "csproj" | "sln" | "slnx" | "props" | "targets")
        || name.starts_with(".eslintrc.")
        || name.starts_with(".prettierrc.")
        || around("requirements", ".txt")
        || around("tsconfig", ".json")
        || matches!(stem, "test" | "tests" | "check" | "check-page")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
        || stem.ends_with("_test")
        || (ext == "py" && stem.starts_with("test_"))
        || (stem.ends_with(".config") && matches!(ext, "js" | "mjs" | "cjs" | "ts" | "mts" | "cts"))
}

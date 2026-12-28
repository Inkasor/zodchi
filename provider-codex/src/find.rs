use crate::failure;
use std::{
    fs,
    path::{Path, PathBuf},
};
use zodchi_contract::{Failure, FailureKind as K};
use zodchi_disk as disk;

#[derive(Clone, Copy)]
pub enum System {
    Windows { arm64: bool },
    Darwin { arm64: bool },
    Linux { arm64: bool },
}

impl System {
    fn windows(self) -> bool {
        matches!(self, Self::Windows { .. })
    }

    fn executable(self) -> &'static str {
        if self.windows() {
            "codex.exe"
        } else {
            "codex"
        }
    }
}

pub fn candidates(openai: &Path, system: System) -> Vec<PathBuf> {
    let (platform, suffix, arm64) = match system {
        System::Windows { arm64 } => ("win32", "pc-windows-msvc", arm64),
        System::Darwin { arm64 } => ("darwin", "apple-darwin", arm64),
        System::Linux { arm64 } => ("linux", "unknown-linux-musl", arm64),
    };
    let mut paths = Vec::new();
    for (arch, cpu) in [("arm64", "aarch64"), ("x64", "x86_64")] {
        if arch == "arm64" && !arm64 {
            continue;
        }
        let package = format!("codex-{platform}-{arch}/vendor/{cpu}-{suffix}");
        for root in [
            openai.join("codex/node_modules/@openai").join(&package),
            openai.join(&package),
        ] {
            for folder in ["bin", "codex"] {
                paths.push(root.join(folder).join(system.executable()));
            }
        }
    }
    paths
}

fn package_root(target: &Path) -> Option<&Path> {
    if !target.ends_with("@openai/codex/bin/codex.js") {
        return None;
    }
    target.parent()?.parent()?.parent()
}

fn native(target: PathBuf, system: System) -> Option<PathBuf> {
    if system.windows() {
        let extension = target.extension()?;
        if !extension.eq_ignore_ascii_case("exe") {
            return None;
        }
    } else if package_root(&target).is_some() {
        // The npm entry point is a locator, never an executable candidate.
        return None;
    }

    let root = disk::open(target.parent()?).ok()?;
    let source = root.source(Path::new(target.file_name()?)).ok()?;
    let mut header = Vec::new();
    source.read_at(0, 2, &mut header).ok()?;
    let valid = if system.windows() {
        header == b"MZ"
    } else {
        header != b"#!"
    };
    valid.then_some(target)
}

fn verified(path: &Path, system: System) -> Option<PathBuf> {
    native(fs::canonicalize(path).ok()?, system)
}

fn windows_package(dir: &Path) -> Option<PathBuf> {
    let root = disk::open(dir).ok()?;
    let (sort, _) = root.stat(Path::new("codex.cmd")).ok()?;
    matches!(sort, disk::Sort::File).then(|| dir.join("node_modules/@openai"))
}

fn search(path: &[PathBuf], system: System) -> Option<PathBuf> {
    let mut packages = Vec::new();
    for dir in path.iter().filter(|dir| dir.is_absolute()) {
        let entry = dir.join(system.executable());
        if let Ok(target) = fs::canonicalize(entry) {
            if !system.windows() {
                if let Some(root) = package_root(&target) {
                    packages.push(root.to_owned());
                    continue;
                }
            }
            if let Some(found) = native(target, system) {
                return Some(found);
            }
        }
    }

    if system.windows() {
        packages.extend(
            path.iter()
                .filter(|dir| dir.is_absolute())
                .filter_map(|dir| windows_package(dir)),
        );
    }
    packages
        .iter()
        .flat_map(|root| candidates(root, system))
        .find_map(|candidate| verified(&candidate, system))
}

#[allow(clippy::result_large_err)]
pub fn find(explicit: Option<&Path>, path: &[PathBuf], system: System) -> Result<PathBuf, Failure> {
    let found = match explicit {
        Some(program) if program.is_absolute() => verified(program, system),
        Some(_) => None,
        None => search(path, system),
    };
    found.ok_or_else(|| failure(K::Missing, "Codex executable"))
}

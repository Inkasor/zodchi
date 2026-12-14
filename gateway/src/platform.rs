//! Native I/O used by the distributed gateway.
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
pub use std::{fs::rename as replace, thread::sleep as backoff};

pub fn credential(namespace: &str) -> Option<String> {
    keyring::Entry::new(namespace, "api-key")
        .ok()?
        .get_password()
        .ok()
}

/// The curl of the operating system at its fixed place, never one found on PATH.
pub fn curl() -> crate::Res<PathBuf> {
    #[cfg(windows)]
    let places = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| on_drive(root))
        .map(|root| root.join("System32").join("curl.exe"));
    #[cfg(not(windows))]
    let places = ["/usr/bin/curl", "/bin/curl"]
        .iter()
        .copied()
        .map(PathBuf::from);
    places
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| "The system curl was not found".to_string())
}

/// Whether the path is absolute and starts with a drive letter, which rules out UNC paths.
#[cfg(windows)]
fn on_drive(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    path.is_absolute()
        && matches!(
            path.components().next(),
            Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
}

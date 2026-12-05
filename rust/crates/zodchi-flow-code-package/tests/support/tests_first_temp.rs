use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap();
        #[cfg(windows)]
        let root = {
            let text = root.to_string_lossy();
            PathBuf::from(
                text.strip_prefix(r"\\?\UNC\")
                    .map(|path| format!(r"\\{path}"))
                    .unwrap_or_else(|| text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()),
            )
        };
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("zodchi-tests-first-{}-{next}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create preparation fixture: {error}"),
            }
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "Preparation fixture directory retained: {}",
                self.0.display()
            );
            return;
        }
        zodchi_flow_engine::checks::remove(&self.0);
        assert!(
            std::fs::symlink_metadata(&self.0)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            "Preparation fixture cleanup failed: {}",
            self.0.display()
        );
    }
}

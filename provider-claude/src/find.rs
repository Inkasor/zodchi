use crate::failure;
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
};
use zodchi_contract::{Failure, FailureKind as K};

pub fn find(explicit: Option<&Path>, path: &[PathBuf], windows: bool) -> Result<PathBuf, Failure> {
    if let Some(candidate) = explicit {
        return inspect(candidate, windows)?.ok_or_else(|| failure(K::Missing));
    }
    let name = if windows { "claude.exe" } else { "claude" };
    for dir in path.iter().filter(|dir| dir.is_absolute()) {
        if let Some(found) = inspect(&dir.join(name), windows)? {
            return Ok(found);
        }
    }
    Err(failure(K::Missing))
}

fn inspect(path: &Path, windows: bool) -> Result<Option<PathBuf>, Failure> {
    if !path.is_absolute() {
        return Ok(None);
    }
    match native(path, windows) {
        Ok(found) => Ok(found),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(_) => Err(failure(K::Interrupted)),
    }
}

fn extension(path: &Path, expected: &str) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

fn native(path: &Path, windows: bool) -> io::Result<Option<PathBuf>> {
    if windows && !extension(path, "exe") {
        return Ok(None);
    }
    let resolved = fs::canonicalize(path)?;
    if !fs::metadata(&resolved)?.is_file() {
        return Ok(None);
    }
    if windows {
        return Ok(extension(&resolved, "exe").then_some(resolved));
    }
    if extension(&resolved, "js") || extension(&resolved, "mjs") {
        return Ok(None);
    }
    let mut header = [0_u8; 2];
    match File::open(&resolved)?.read_exact(&mut header) {
        Ok(()) => Ok((header != *b"#!").then_some(resolved)),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

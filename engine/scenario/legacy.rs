// Trial run through a scratch folder. Copies the landed cases, adds the proposed ones
// and starts the declared program on them. Also holds path and case name checks.
// Included into the `process` module of `scenario/main.rs` together with `src/process.rs`.

use std::path::PathBuf;
pub(crate) trait TrialDisk {
    fn reset(&self, scratch: &Path) -> io::Result<()>;
    fn check_declaration(&self) -> io::Result<()> {
        Ok(())
    }
    fn list(&self, base: &Path) -> io::Result<Vec<(String, bool)>>;
    fn make_base(&self, scratch: &Path) -> io::Result<()>;
    fn read_case(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn write_case(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn program(&self, path: &Path) -> io::Result<PathBuf>;
}

const INVALID: &str = "invalid z3-cases.txt";

pub(crate) fn case_candidate(name: &str) -> bool {
    let trimmed = name.trim_end_matches(['.', ' ']);
    trimmed
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("case"))
}

pub(crate) fn overlaps(a: &Path, b: &Path) -> bool {
    a.components()
        .zip(b.components())
        .all(|(x, y)| same_part(x.as_os_str(), y.as_os_str()))
}

fn same_part(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

fn device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let bytes = stem.as_bytes();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (bytes.len() == 4
            && (bytes.starts_with(b"COM") || bytes.starts_with(b"LPT"))
            && bytes.get(3).is_some_and(u8::is_ascii_digit))
}

fn safe_path(path: &str) -> bool {
    path.split('/')
        .all(|part| !part.ends_with('.') && !device(part))
}

fn case_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".case") else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !device(stem)
}

fn stem_of(name: &str) -> &str {
    name.strip_suffix(".case").unwrap_or(name)
}

pub(crate) fn try_cases(
    files: &dyn z3::Files,
    disk: &dyn TrialDisk,
    runner: &dyn z3::Process,
    project: &Path,
    scratch: &Path,
    answer: &str,
) -> io::Result<Result<(), String>> {
    if let Err(e) = disk.reset(scratch) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    if disk.check_declaration().is_err() {
        return Ok(Err("cannot read z3-cases.txt".to_owned()));
    }
    let input = match z3::read_trial_inputs(files, answer) {
        Ok(input) => input,
        Err(reason) => return Ok(Err(reason)),
    };
    if !safe_path(&input.root) || !safe_path(&input.program) {
        return Ok(Err(INVALID.to_owned()));
    }
    let mut writes: Vec<(&str, &str)> = Vec::new();
    for (&path, &body) in &input.cases {
        let name = path.strip_prefix("cases/base/").unwrap_or(path);
        if !case_name(name) {
            return Ok(Err(format!(
                "unsafe case filename: {}",
                name.escape_debug()
            )));
        }
        writes.push((name, body));
    }
    let base = project.join(&input.root).join("base");
    let Ok(mut listed) = disk.list(&base) else {
        return Ok(Err("cannot list landed cases".to_owned()));
    };
    listed.sort();
    let mut landed: Vec<String> = Vec::new();
    for (name, regular) in &listed {
        if !case_candidate(name) {
            continue;
        }
        if !case_name(name) {
            return Ok(Err(format!(
                "unsafe case filename: {}",
                name.escape_debug()
            )));
        }
        if !regular || landed.last() == Some(name) {
            return Ok(Err(format!("cannot read case: {}", stem_of(name))));
        }
        landed.push(name.clone());
    }
    disk.make_base(scratch)?;
    let scratch_base = scratch.join("base");
    for name in &landed {
        let Ok(bytes) = disk.read_case(&base.join(name)) else {
            return Ok(Err(format!("cannot read case: {}", stem_of(name))));
        };
        disk.write_case(&scratch_base.join(name), &bytes)?;
    }
    for &(name, body) in &writes {
        disk.write_case(&scratch_base.join(name), body.as_bytes())?;
    }
    let ids: Vec<&str> = landed.iter().map(|name| stem_of(name)).collect();
    let started = match disk.program(&project.join(&input.program)) {
        Ok(exe) => runner.start(exe.as_os_str(), &input.argv(scratch.as_os_str())),
        Err(e) => Err(e),
    };
    Ok(z3::trial_verdict(&input.cases, &ids, started))
}

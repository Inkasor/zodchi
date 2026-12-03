use super::*;

pub(super) fn stopped_excerpt(mut log: File, cwd: &Path, repo: Option<&Path>) -> Option<String> {
    let config = zodchi_core::config::Config::new(Some(cwd)).ok()?;
    let scrubber = crate::input_common::Scrubber::new(&config).ok()?;
    let places =
        crate::input_common::places(&config, &[json!({ "root": cwd }), json!({ "root": repo })]);
    log.rewind().ok()?;
    let mut screened = false;
    let excerpt = read_review_output(log, STOPPED_EXCERPT_LIMIT - 80, |raw| {
        // Control sequences can hide text from both the scrubber and the terminal reader.
        let raw = raw.replace("\r\n", "\n");
        if raw
            .chars()
            .any(|ch| ch == '\u{fffd}' || ch.is_control() && !matches!(ch, '\n' | '\t'))
        {
            return String::new();
        }
        let withheld: Vec<_> = scrubber.input_withholdings(&raw).collect();
        let redacted = crate::input_common::Scrubber::redact_lines(&raw, &withheld);
        let clean = scrubber.text(&redacted, &places);
        screened = !clean.trim().is_empty();
        clean
    })
    .ok()?;
    (screened && excerpt.len() <= STOPPED_EXCERPT_LIMIT).then_some(excerpt)
}

/// Output of a check made fit for a model: the known private folders (`places`: a path and the word that stands for
/// it) replaced in any spelling of the path, and every line that may hold a credential (a password, token, key,
/// secret, cookie or a URL with a user) left out whole.
pub fn sanitize(text: &str, places: &[(String, &str)]) -> String {
    let lines = text.lines().map(|line| {
        if credential_line(line) {
            WITHHELD_LINE
        } else {
            line
        }
    });
    screen_paths(lines, places)
}

pub(crate) fn credential_url(line: &str) -> bool {
    line.match_indices("://").any(|(i, _)| {
        line[i..]
            .split_whitespace()
            .next()
            .is_some_and(|u| u.contains('@'))
    })
}

pub fn credential_line(line: &str) -> bool {
    const MARKERS: [&str; 12] = [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "api-key",
        "authorization",
        "bearer",
        "private key",
        "credential",
        "cookie",
    ];
    let low = line
        .to_ascii_lowercase()
        .replace(LEGACY_WITHHELD_LINE, WITHHELD_LINE);
    credential_url(&low) || MARKERS.iter().any(|m| low.contains(m))
}

pub fn screen_paths<'a>(text: impl Iterator<Item = &'a str>, places: &[(String, &str)]) -> String {
    let mut spellings: Vec<(String, &str)> = Vec::new();
    for (path, word) in places {
        let mut add = |fwd: &str| {
            if fwd.len() < 2 {
                return;
            }
            spellings.push((fwd.to_string(), *word));
            // Git for Windows may use the drive letter as the first folder.
            let bytes = fwd.as_bytes();
            if bytes.len() > 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
                spellings.push((
                    format!("/{}{}", (bytes[0] as char).to_ascii_lowercase(), &fwd[2..]),
                    *word,
                ));
            }
        };
        for path in [Some(path.clone()), resolved_spelling(Path::new(path))]
            .into_iter()
            .flatten()
        {
            let forward = path.replace('\\', "/");
            let forward = forward.trim_end_matches('/');
            add(forward);
            if let Some(path) = forward.strip_prefix("//?/") {
                if let Some(unc) = path.strip_prefix("UNC/") {
                    add(&format!("//{unc}"));
                } else {
                    add(path);
                }
            }
        }
    }
    // The longest first: a folder inside another is named by its own word.
    spellings.sort_by_key(|(f, _)| std::cmp::Reverse(f.len()));
    let mut lines = Vec::new();
    for line in text {
        let mut out = line.to_string();
        for (form, word) in &spellings {
            out = replace_screened_path(&out, form, word);
        }
        lines.push(out);
    }
    lines.join("\n")
}

/// Checkouts may already be removed when their logs reach the reviewer. Their existing parent still resolves
/// aliases such as a Windows short directory name or the macOS system temporary directory.
pub(super) fn resolved_spelling(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    path.ancestors().find_map(|ancestor| {
        let base = fs::canonicalize(ancestor).ok()?;
        let suffix = path.strip_prefix(ancestor).ok()?;
        Some(base.join(suffix).to_string_lossy().into_owned())
    })
}

/// Match paths ignoring ASCII case and mixed path separators. Each folded byte keeps its original offset.
pub(super) fn replace_screened_path(text: &str, needle: &str, with: &str) -> String {
    let low = text.to_ascii_lowercase().replace('\\', "/");
    let n = needle.to_ascii_lowercase();
    let mut out = String::new();
    let mut at = 0;
    while let Some(i) = low[at..].find(&n) {
        out.push_str(&text[at..at + i]);
        out.push_str(with);
        at += i + n.len();
    }
    out.push_str(&text[at..]);
    out
}

/// The end of a log, for the writer that fixes a failure.
pub fn tail(log: &str, max: usize) -> String {
    let text = fs::read(log)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    tail_text(&text, max)
}

pub(super) fn tail_text(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("... ({} bytes before)\n{}", start, &text[start..])
}

/// Read from the beginning so the scrubber sees multiline credentials before anything is clipped for review.
pub fn review_output(log: &Path, budget: usize, clean: impl FnOnce(&str) -> String) -> String {
    File::open(log)
        .and_then(|file| read_review_output(file, budget, clean))
        .unwrap_or_else(|_| "[log unavailable]".into())
}

pub(super) fn read_review_output(
    log: File,
    budget: usize,
    clean: impl FnOnce(&str) -> String,
) -> io::Result<String> {
    let (mut bytes, clipped) = read_prefix(log)?;
    if clipped {
        bytes.truncate(
            bytes
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |i| i + 1),
        );
    }
    let text = clean(&String::from_utf8_lossy(&bytes));
    let excerpt = tail_text(&text, budget);
    Ok(if clipped {
        format!("{excerpt}\n[remaining log omitted]")
    } else {
        excerpt
    })
}

fn read_prefix(log: File) -> io::Result<(Vec<u8>, bool)> {
    const READ_LIMIT: u64 = 128 * 1024;
    let mut bytes = Vec::new();
    log.take(READ_LIMIT + 1).read_to_end(&mut bytes)?;
    let clipped = bytes.len() as u64 > READ_LIMIT;
    Ok((bytes, clipped))
}

impl CheckBatch<'_> {
    /// Read a small, validated prefix for the starting-check diagnostic.
    pub fn read_starting_log(logs_root: &Path, log: &Path) -> Option<String> {
        let file = Self::open_failure_log(logs_root, log)?;
        let mut bytes = Vec::new();
        file.take(8192).read_to_end(&mut bytes).ok()?;
        if bytes.len() == 8192 && !bytes.ends_with(b"\n") {
            bytes.truncate(
                bytes
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |i| i + 1),
            );
        }
        valid_failure_text(bytes)
    }

    pub fn read_failure_log(
        logs_root: &Path,
        log: &Path,
        clean: impl FnOnce(&str) -> String,
    ) -> Option<(String, bool)> {
        let file = Self::open_failure_log(logs_root, log)?;
        let (mut bytes, clipped) = read_prefix(file).ok()?;
        if clipped {
            bytes.truncate(128 * 1024);
            bytes.truncate(
                bytes
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |i| i + 1),
            );
        }
        let text = valid_failure_text(bytes)?;
        Some((clean(&text), clipped))
    }

    pub fn failure_excerpt(
        logs_root: &Path,
        log: &Path,
        budget: usize,
        review: bool,
        clean: impl FnOnce(&str) -> String,
    ) -> Option<String> {
        let file = Self::open_failure_log(logs_root, log)?;
        if review {
            let mut valid = false;
            let excerpt = read_review_output(file, budget, |raw| {
                let Some(text) = valid_failure_text(raw.as_bytes().to_vec()) else {
                    return String::new();
                };
                valid = true;
                clean(&text)
            })
            .ok()?;
            return valid.then_some(excerpt);
        }
        let mut bytes = Vec::new();
        let mut file = file;
        file.read_to_end(&mut bytes).ok()?;
        let text = valid_failure_text(bytes)?;
        Some(tail_text(&clean(&text), budget))
    }

    fn open_failure_log(logs_root: &Path, log: &Path) -> Option<File> {
        use std::path::Component;
        if !logs_root.is_absolute() || !log.is_absolute() {
            return None;
        }
        let relative = log.strip_prefix(logs_root).ok()?;
        let parts: Vec<_> = relative.components().collect();
        let [Component::Normal(batch), Component::Normal(name)] = parts.as_slice() else {
            return None;
        };
        let batch = batch.to_str()?;
        let name = name.to_str()?;
        let normal = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                && s != "."
                && s != ".."
        };
        if !normal(batch) || !normal(name) || !name.ends_with(".log") {
            return None;
        }
        let batch_path = logs_root.join(batch);
        for (path, directory) in [
            (logs_root, true),
            (batch_path.as_path(), true),
            (log, false),
        ] {
            let meta = fs::symlink_metadata(path).ok()?;
            if meta.file_type().is_symlink()
                || (directory && !meta.is_dir())
                || (!directory && !meta.is_file())
            {
                return None;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return None;
                }
            }
        }
        let root = fs::canonicalize(logs_root).ok()?;
        if !fs::canonicalize(&batch_path).ok()?.starts_with(&root)
            || !fs::canonicalize(log).ok()?.starts_with(&root)
        {
            return None;
        }
        let file = File::open(log).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || !single_link(&file, &meta) {
            return None;
        }
        Some(file)
    }
}

fn valid_failure_text(bytes: Vec<u8>) -> Option<String> {
    let text = String::from_utf8(bytes).ok()?.replace("\r\n", "\n");
    if text
        .chars()
        .any(|ch| ch == '\u{fffd}' || ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return None;
    }
    Some(text)
}

#[cfg(unix)]
fn single_link(_file: &File, meta: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() == 1
}

#[cfg(windows)]
fn single_link(file: &File, meta: &Metadata) -> bool {
    use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        creation: [u32; 2],
        access: [u32; 2],
        write: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            info: *mut FileInformation,
        ) -> i32;
    }
    if meta.file_attributes() & 0x400 != 0 {
        return false;
    }
    let mut info = std::mem::MaybeUninit::<FileInformation>::uninit();
    unsafe {
        GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) != 0
            && info.assume_init().links == 1
    }
}

#[cfg(not(any(unix, windows)))]
fn single_link(_file: &File, _meta: &Metadata) -> bool {
    false
}

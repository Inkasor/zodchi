use crate::{
    git::Git,
    review_source::{self, File, DIFF_ARGS},
};
use std::{collections::HashSet, ffi::OsString};
use zodchi_core::util::{GatewayError, Result};

pub struct ReviewNumstat<'a> {
    pub(crate) rows: String,
    pub(crate) git: &'a Git,
    pub(crate) base: &'a str,
    pub(crate) head: &'a str,
}

pub fn read_review_diff<'a>(
    git: &'a Git,
    base: &'a str,
    head: &'a str,
    options: &[&str],
    paths: &[String],
    env: &[(&str, OsString)],
    alignment_error: &str,
) -> Result<(String, String, ReviewNumstat<'a>)> {
    let mut args = DIFF_ARGS.to_vec();
    args.extend_from_slice(options);
    args.extend([base, head, "--"]);
    args.extend(paths.iter().map(String::as_str));
    let patch = git.run_env(&args, env, None)?;
    args.splice(1..1, ["--raw", "--numstat", "-z", "--no-abbrev"]);
    let output = git
        .output(&args, env, None)
        .map_err(|_| GatewayError(alignment_error.into()))?;
    if !output.status.success() {
        return Err(GatewayError(alignment_error.into()));
    }
    let (raw, rows) =
        split_raw_numstat(&output.stdout).ok_or_else(|| GatewayError(alignment_error.into()))?;
    Ok((
        patch,
        raw.to_owned(),
        ReviewNumstat {
            rows: rows.to_owned(),
            git,
            base,
            head,
        },
    ))
}

fn split_raw_numstat(bytes: &[u8]) -> Option<(&str, &str)> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.is_empty() {
        return Some((text, text));
    }
    if !text.ends_with('\0') {
        return None;
    }
    let mut offset = 0;
    while bytes.get(offset) == Some(&b':') {
        let end = offset + bytes[offset..].iter().position(|&byte| byte == 0)?;
        let header = &text[offset..end];
        let mut fields = header.split_ascii_whitespace();
        let old_mode = fields.next()?;
        let new_mode = fields.next()?;
        let old_id = fields.next()?;
        let new_id = fields.next()?;
        let status = fields.next()?;
        if !old_mode.starts_with(':')
            || new_mode.is_empty()
            || old_id.is_empty()
            || new_id.is_empty()
            || status.is_empty()
            || fields.next().is_some()
        {
            return None;
        }
        let count = if status.starts_with('R') || status.starts_with('C') {
            2
        } else {
            1
        };
        offset = end + 1;
        for _ in 0..count {
            let length = bytes[offset..].iter().position(|&byte| byte == 0)?;
            if length == 0 {
                return None;
            }
            offset += length + 1;
        }
    }
    if offset == 0 || offset == bytes.len() {
        return None;
    }
    let mut fields = text[offset..].strip_suffix('\0')?.split('\0');
    while let Some(row) = fields.next() {
        let mut columns = row.splitn(3, '\t');
        let added = columns.next()?;
        let deleted = columns.next()?;
        let path = columns.next()?;
        if added.is_empty() || deleted.is_empty() {
            return None;
        }
        if path.is_empty() && (fields.next()?.is_empty() || fields.next()?.is_empty()) {
            return None;
        }
    }
    Some(text.split_at(offset))
}

pub struct PackageReviewDiff<'a> {
    pub git: &'a Git,
    pub base: &'a str,
    pub seed: &'a str,
    pub candidate: &'a str,
    pub paths: &'a [String],
}

pub type ReviewMaterialAndAddedLines = (String, String, HashSet<(String, usize)>);

impl PackageReviewDiff<'_> {
    pub fn read_material(&self) -> Result<(String, String)> {
        let mut args = DIFF_ARGS.to_vec();
        args.extend(["--no-renames", self.base, self.candidate, "--"]);
        args.extend(self.paths.iter().map(String::as_str));
        let diff = self.git.run(&args)?;
        args.splice(1..1, ["--raw", "-z"]);
        let raw = self.git.run(&args)?;
        Ok((diff, raw))
    }

    pub fn candidate_added_lines(&self) -> Result<HashSet<(String, usize)>> {
        let alignment_error = "The candidate diff cannot be aligned for privacy screening.";
        let (diff, raw, stats) = read_review_diff(
            self.git,
            self.seed,
            self.candidate,
            &["--no-renames"],
            self.paths,
            &[],
            alignment_error,
        )?;
        Self::added_lines(&diff, &raw, &stats)
    }

    pub fn read_material_and_added_lines(&self) -> Result<ReviewMaterialAndAddedLines> {
        if self.base != self.seed {
            let (diff, raw) = self.read_material()?;
            return Ok((diff, raw, self.candidate_added_lines()?));
        }
        let (diff, raw, stats) = read_review_diff(
            self.git,
            self.base,
            self.candidate,
            &["--no-renames"],
            self.paths,
            &[],
            "The candidate diff cannot be aligned for privacy screening.",
        )?;
        let added = Self::added_lines(&diff, &raw, &stats)?;
        Ok((diff, raw, added))
    }

    fn added_lines(
        diff: &str,
        raw: &str,
        stats: &ReviewNumstat<'_>,
    ) -> Result<HashSet<(String, usize)>> {
        let alignment_error = "The candidate diff cannot be aligned for privacy screening.";
        let mut fields = raw.split_terminator('\0');
        let files: Vec<_> = std::iter::from_fn(|| {
            let mut header = fields.next()?.split_ascii_whitespace();
            let path = fields.next()?;
            let regular = matches!(header.next(), Some(":000000" | ":100644" | ":100755"))
                && matches!(header.next(), Some("000000" | "100644" | "100755"));
            Some(File { path, regular })
        })
        .collect();
        let added = review_source::added_candidate_lines(diff, &files, raw, stats)
            .ok_or_else(|| GatewayError(alignment_error.into()))?;
        Ok(added
            .into_iter()
            .map(|(file, line)| (file.to_string(), line))
            .collect())
    }
}

#[cfg(test)]
pub(crate) fn fixture_git(root: &std::path::Path) -> Git {
    Git::new(root)
}

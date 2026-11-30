//! Inventory a workspace, pin the owner's decisions, and create verified archive copies.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::HashSet,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};
use zodchi_core::{
    config::Config,
    util::{fail, iso, sha256_hex, GatewayError, Result},
};
use zodchi_flow_engine::{boundary::Launch, git::Git, input_common, journal::Journal, patch, Exit};

pub const NAME: &str = "workspace-audit";
const VERSION: &str = "1";
const OWNER_STEP: &str = "owner decisions";

// The loaded terms and exclusion patterns stay in memory, never in the journal.
struct SearchSpec {
    terms: Vec<(usize, String)>,
    exclude: Vec<String>,
    max_bytes: u64,
}

impl SearchSpec {
    fn parse(value: &Value, config: &Config) -> Result<Self> {
        let fields = value
            .as_object()
            .ok_or_else(|| GatewayError("args.search must be an object.".into()))?;
        if fields
            .keys()
            .any(|key| !["terms", "exclude", "maxFileMb"].contains(&key.as_str()))
        {
            return fail("args.search contains an unknown field.");
        }
        let source = fields.get("terms").and_then(Value::as_str).ok_or_else(|| {
            GatewayError("args.search.terms must name a terms file or private-words.".into())
        })?;
        let source = if source == "private-words" {
            std::env::var_os("ZODCHI_DENYLIST")
                .map(PathBuf::from)
                .unwrap_or_else(|| config.home.join("private-words.txt"))
        } else {
            absolute(&Value::String(source.to_owned()), "args.search.terms")?
        };
        // Do not include OS errors: they can contain private paths.
        let text = fs::read_to_string(source)
            .map_err(|_| GatewayError("Cannot read the search terms file as UTF-8.".into()))?;
        let max_mb = match fields.get("maxFileMb") {
            None => 8,
            Some(value) => value.as_u64().filter(|n| *n > 0).ok_or_else(|| {
                GatewayError("args.search.maxFileMb must be a positive integer.".into())
            })?,
        };
        let max_bytes = max_mb
            .checked_mul(1024 * 1024)
            .ok_or_else(|| GatewayError("args.search.maxFileMb is too large.".into()))?;
        let mut patterns = Vec::new();
        if let Some(excludes) = fields.get("exclude") {
            for value in excludes
                .as_array()
                .ok_or_else(|| GatewayError("args.search.exclude must be an array.".into()))?
            {
                let pattern = value.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                    GatewayError(
                        "Each search exclusion must be a relative directory or glob.".into(),
                    )
                })?;
                let path = Path::new(pattern);
                if path.is_absolute()
                    || path.components().any(|c| {
                        matches!(
                            c,
                            Component::ParentDir | Component::Prefix(_) | Component::RootDir
                        )
                    })
                {
                    return fail(
                        "Each search exclusion must be relative without parent components.",
                    );
                }
                patterns.push(pattern.replace('\\', "/"));
            }
        }
        Ok(Self {
            terms: indexed_terms(&text),
            exclude: patterns,
            max_bytes,
        })
    }

    fn excluded(&self, relative: &Path) -> bool {
        let path = relative.to_string_lossy().replace('\\', "/");
        self.exclude
            .iter()
            .any(|pattern| glob_matches(pattern, &path))
    }
}

// `*` stays within a component; `**` may cross separators. Called before
// descent, so a directory match excludes all its descendants as well.
fn glob_matches(pattern: &str, path: &str) -> bool {
    fn matches(
        p: &[char],
        path: &[char],
        offset: usize,
        memo: &mut std::collections::HashMap<(usize, usize), bool>,
    ) -> bool {
        let key = (p.len(), offset);
        if let Some(value) = memo.get(&key) {
            return *value;
        }
        let s = &path[offset..];
        let result = match p.first() {
            None => s.is_empty(),
            Some('*') => {
                let recursive = p.get(1) == Some(&'*');
                let rest = &p[if recursive { 2 } else { 1 }..];
                matches(rest, path, offset, memo)
                    || (recursive
                        && rest.first() == Some(&'/')
                        && (offset == 0 || path[offset - 1] == '/')
                        && matches(&rest[1..], path, offset, memo))
                    || (!s.is_empty()
                        && (recursive || s[0] != '/')
                        && matches(p, path, offset + 1, memo))
            }
            Some('?') => !s.is_empty() && s[0] != '/' && matches(&p[1..], path, offset + 1, memo),
            Some(ch) => s.first() == Some(ch) && matches(&p[1..], path, offset + 1, memo),
        };
        memo.insert(key, result);
        result
    }
    matches(
        &pattern.chars().collect::<Vec<_>>(),
        &path.chars().collect::<Vec<_>>(),
        0,
        &mut Default::default(),
    )
}

// Keep the original line index even when a terms file contains empty lines.
fn indexed_terms(text: &str) -> Vec<(usize, String)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let term = line.trim();
            (!term.is_empty()).then(|| (index + 1, term.to_lowercase()))
        })
        .collect()
}

fn term_occurrences<'a>(
    line: &str,
    terms: &'a [(usize, String)],
) -> impl Iterator<Item = usize> + 'a {
    let folded = line.to_lowercase();
    terms
        .iter()
        .map(move |(_, term)| folded.matches(term).count())
}

fn match_line(
    line: &str,
    terms: &[(usize, String)],
    counts: &mut [(usize, Vec<usize>)],
    number: usize,
) {
    for (occurrences, (count, lines)) in term_occurrences(line, terms).zip(counts) {
        if occurrences != 0 {
            *count += occurrences;
            lines.push(number);
        }
    }
}

fn redact_metadata(text: &str, terms: &[(usize, String)]) -> String {
    // A filename extension can change how the preceding sigma lowercases.
    // Redact both lowercase forms in metadata, even across that context.
    let folded = text.to_lowercase().replace('ς', "σ");
    let terms: Vec<_> = terms
        .iter()
        .map(|(index, term)| {
            let folded_term = if term.contains('ς') {
                Cow::Owned(term.replace('ς', "σ"))
            } else {
                Cow::Borrowed(term.as_str())
            };
            (*index, folded_term)
        })
        .collect();
    // Both forms of lowercase sigma have the same byte width.
    let mut folded_offset = 0;
    let mut boundaries = Vec::new();
    for (original, ch) in text.char_indices() {
        boundaries.push((folded_offset, original));
        folded_offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
    }
    boundaries.push((folded.len(), text.len()));

    let mut output = String::new();
    let mut cursor = 0;
    while cursor + 1 < boundaries.len() {
        let (start, original) = boundaries[cursor];
        let (next, next_original) = boundaries[cursor + 1];
        let found = terms.iter().find_map(|(index, term)| {
            folded[start..next]
                .char_indices()
                .map(|(offset, _)| start + offset)
                .find(|&offset| folded[offset..].starts_with(term.as_ref()))
                .map(|offset| (*index, offset + term.len()))
        });
        if let Some((index, end)) = found {
            output.push_str(&format!("[term {index}]"));
            // Round up when the match ends within a lowercase expansion.
            cursor = boundaries.partition_point(|&(offset, _)| offset < end);
        } else {
            output.push_str(&text[original..next_original]);
            cursor += 1;
        }
    }
    output
}

#[derive(Default)]
struct FileHash {
    sha256: Sha256,
    bytes: u64,
}

impl FileHash {
    fn update(&mut self, bytes: &[u8]) {
        self.sha256.update(bytes);
        self.bytes += bytes.len() as u64;
    }

    fn read_remaining(&mut self, reader: &mut impl Read) -> io::Result<()> {
        let mut buf = [0; 65536];
        loop {
            let read = reader.read(&mut buf)?;
            if read == 0 {
                return Ok(());
            }
            self.update(&buf[..read]);
        }
    }

    fn digest(&self) -> String {
        format!("{:x}", self.sha256.clone().finalize())
    }
}

type MatchCounts = Vec<(usize, Vec<usize>)>;

// Discard partial matches after an oversized or non-text line. The caller
// can continue hashing from the same buffered reader.
fn search_reader(
    input: &mut impl BufRead,
    hash: &mut FileHash,
    spec: &SearchSpec,
) -> io::Result<Option<MatchCounts>> {
    let mut reader = input.take(spec.max_bytes.saturating_add(1));
    let mut counts = vec![(0, Vec::new()); spec.terms.len()];
    let mut number = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        hash.update(&line);
        if hash.bytes > spec.max_bytes || line.contains(&0) {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            return Ok(None);
        };
        number += 1;
        match_line(text, &spec.terms, &mut counts, number);
    }
    Ok(Some(counts))
}

// Collect only aggregate matches; neither file contents nor terms are retained
// in the report. The caller supplies paths from the inventory traversal.
struct SearchResults<'a> {
    spec: &'a SearchSpec,
    files: Vec<Value>,
    summary: Vec<(usize, usize)>,
    uninspected: usize,
}

impl<'a> SearchResults<'a> {
    fn new(spec: &'a SearchSpec) -> Self {
        Self {
            spec,
            files: Vec::new(),
            summary: vec![(0, 0); spec.terms.len()],
            uninspected: 0,
        }
    }

    // When search stops before EOF, hand back the buffered stream so an
    // inventory caller can finish the hash without reopening the file.
    fn file(
        &mut self,
        path: &Path,
        relative: &Path,
        hash: &mut FileHash,
    ) -> io::Result<Option<BufReader<fs::File>>> {
        let result = fs::File::open(path).and_then(|file| {
            let mut reader = BufReader::new(file);
            if let Some(counts) = search_reader(&mut reader, hash, self.spec)? {
                self.record(relative, hash, counts);
                Ok(None)
            } else {
                Ok(Some(reader))
            }
        });
        if result.is_err() {
            self.uninspected += 1;
        }
        result
    }

    fn record(&mut self, relative: &Path, hash: &FileHash, counts: MatchCounts) {
        let mut hits = Vec::new();
        for (i, (count, lines)) in counts.into_iter().enumerate() {
            if count > 0 {
                self.summary[i].0 += 1;
                self.summary[i].1 += count;
                hits.push(json!({"index": self.spec.terms[i].0, "count": count, "lines": lines}));
            }
        }
        if !hits.is_empty() {
            let original = relative.to_string_lossy().replace('\\', "/");
            self.files.push(json!({"path": redact_metadata(&original, &self.spec.terms),
                "pathSha256": sha256_hex(&original), "bytes": hash.bytes, "sha256": hash.digest(), "terms": hits}));
        }
    }

    fn into_value(self) -> Value {
        let summary: Vec<Value> = self.spec.terms.iter().zip(self.summary).map(|((index, _), (files, matches))|
            json!({"index": index, "files": files, "matches": matches})).collect();
        json!({"files": self.files, "summary": summary, "uninspected": self.uninspected})
    }
}

pub fn start(raw: &Value, launch: Option<Launch>) -> Result<Exit> {
    match (prepare(raw), launch) {
        (Ok((id, journal)), Some(launch)) => launch(&journal, &id),
        (Ok((id, _)), None) => resume(&id, None, None),
        (Err(error), _) => Ok(Exit {
            code: 2,
            result: json!({ "workflow": NAME, "approved": false, "refused": error.0 }),
        }),
    }
}

fn absolute(value: &Value, field: &str) -> Result<PathBuf> {
    value
        .as_str()
        .map(PathBuf::from)
        .filter(|path| {
            path.is_absolute()
                && path
                    .components()
                    .all(|component| component != Component::ParentDir)
        })
        .ok_or_else(|| {
            GatewayError(format!(
                "{field} needs an absolute path without parent components."
            ))
        })
}

fn linked(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    false
}

fn repo_marker(folder: &Path) -> bool {
    fs::symlink_metadata(folder.join(".git")).is_ok()
}

fn inspect_path(path: &Path) -> Result<()> {
    for part in path.ancestors() {
        match fs::symlink_metadata(part) {
            Ok(meta) if linked(&meta) => {
                return fail("An audit path crosses a link or reparse point.")
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn prepare(raw: &Value) -> Result<(String, Journal)> {
    if raw.as_object().is_none_or(|row| {
        row.keys()
            .any(|key| !["root", "archive", "search"].contains(&key.as_str()))
    }) {
        return fail("workspace-audit accepts root, archive and search.");
    }
    let root = absolute(&raw["root"], "args.root")?;
    inspect_path(&root)?;
    let root = fs::canonicalize(&root)?;
    if !root.is_dir() {
        return fail("args.root must name a directory.");
    }
    let archive = if let Some(value) = raw.get("archive") {
        let location = absolute(value, "args.archive")?;
        inspect_path(&location)?;
        // Require the archive's parent to exist so its identity is known before the owner sees the plan.
        let parent = location.parent().ok_or_else(|| {
            GatewayError("The archive needs an existing parent directory.".into())
        })?;
        let name = location
            .file_name()
            .ok_or_else(|| GatewayError("The archive needs a new directory name.".into()))?;
        let parent = fs::canonicalize(parent)?;
        let location = parent.join(name);
        if location.starts_with(&root)
            || parent.ancestors().any(repo_marker)
            || fs::symlink_metadata(&location).is_ok()
        {
            return fail("The archive must be a new directory outside the audited workspace and any Git repository.");
        }
        Some(location)
    } else {
        None
    };
    let cfg = Config::new(None)?;
    if fs::canonicalize(&cfg.home).is_ok_and(|home| home.starts_with(&root)) {
        return fail("The audit root contains the active Zodchi journal.");
    }
    let search = raw
        .get("search")
        .map(|value| SearchSpec::parse(value, &cfg))
        .transpose()?;
    if let (Some(archive), Some(search)) = (&archive, &search) {
        if let Some(position) =
            term_occurrences(&archive.to_string_lossy(), &search.terms).position(|count| count != 0)
        {
            let index = search.terms[position].0;
            return fail(format!(
                "The archive destination contains a private term at index {index}. Choose a destination without it."
            ));
        }
    }
    let inventory = survey(&root, search.as_ref())?;
    let id = zodchi_flow_engine::journal::new_run_id();
    let run = json!({
        "runId": id, "workflow": NAME, "version": VERSION, "release": env!("CARGO_PKG_VERSION"),
        "createdAt": iso(), "repo": root, "archive": archive,
        "searchRequired": search.is_some(),
        "inputs": { "argsSha256": input_common::args_digest(raw) },
    });
    let journal = Journal::create(&cfg.home, &id, &run)?;
    journal.write_value("inventory.json", &inventory)?;
    Ok((id, journal))
}

fn file_digest(file: &Path) -> Result<String> {
    let mut hash = FileHash::default();
    hash.read_remaining(&mut fs::File::open(file)?)?;
    Ok(hash.digest())
}

fn entries(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(folder)?
        .map(|row| row.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

fn snapshot(
    path: &Path,
    root: &Path,
    search: &mut Option<SearchResults<'_>>,
    search_enabled: bool,
) -> Result<(Value, bool)> {
    let meta = fs::symlink_metadata(path)?;
    let changed = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|time| time.as_millis() as u64);
    if linked(&meta) {
        return Ok((
            json!({"kind": "link", "verdict": "ASK", "changedAtMs": changed}),
            false,
        ));
    }
    if meta.is_file() {
        let mut hash = FileHash::default();
        let results = search
            .as_mut()
            .filter(|r| search_enabled && meta.len() <= r.spec.max_bytes);
        if let Some(results) = results {
            let relative = path.strip_prefix(root).expect("under root");
            if let Some(mut reader) = results.file(path, relative, &mut hash)? {
                hash.read_remaining(&mut reader)?;
            }
        } else {
            hash.read_remaining(&mut fs::File::open(path)?)?;
        }
        return Ok((
            json!({
                "kind": "file", "bytes": hash.bytes, "changedAtMs": changed, "sha256": hash.digest(),
                "verdict": "ASK",
            }),
            true,
        ));
    }
    if !meta.is_dir() {
        return Ok((
            json!({"kind": "special", "verdict": "KEEP", "changedAtMs": changed}),
            false,
        ));
    }
    if repo_marker(path) {
        if let Some(results) = search.as_mut().filter(|_| search_enabled) {
            search_git(path, root, results);
        }
        let git = Git::new(path);
        let state = git
            .run(&[
                "-c",
                "core.fsmonitor=false",
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "--branch",
            ])
            .ok();
        let status = state.as_ref().map(|text| {
            let line = text.lines().next().unwrap_or("");
            search.as_ref().map_or_else(
                || line.to_string(),
                |results| redact_metadata(line, &results.spec.terms),
            )
        });
        let dirty = state.as_ref().map(|text| text.lines().skip(1).count());
        return Ok((
            json!({
                "kind": "git", "verdict": "KEEP", "status": status, "dirtyPaths": dirty, "changedAtMs": changed,
            }),
            false,
        ));
    }
    let mut row = Vec::new();
    let mut bytes = 0u64;
    let mut complete = true;
    for child in entries(path)? {
        let name = child.file_name().and_then(|name| name.to_str());
        let Some(name) = name else {
            complete = false;
            continue;
        };
        let enabled = search_enabled
            && name != ".git"
            && search.as_ref().is_some_and(|r| {
                !r.spec
                    .excluded(child.strip_prefix(root).expect("under root"))
            });
        let (seen, safe) = snapshot(&child, root, search, enabled)?;
        complete &= safe;
        bytes = bytes.saturating_add(seen["bytes"].as_u64().unwrap_or(0));
        row.push(json!({ "name": name, "state": seen }));
    }
    Ok((
        json!({
            "kind": "directory", "bytes": bytes, "changedAtMs": changed, "children": row.len(),
            "sha256": sha256_hex(Value::Array(row).to_string()), "verdict": "ASK",
        }),
        complete,
    ))
}

fn search_git(path: &Path, root: &Path, search: &mut SearchResults<'_>) {
    let Ok(children) = entries(path) else {
        search.uninspected += 1;
        return;
    };
    for child in children {
        let relative = child.strip_prefix(root).expect("under root");
        if child.file_name().is_some_and(|n| n == ".git") || search.spec.excluded(relative) {
            continue;
        }
        match fs::symlink_metadata(&child) {
            Ok(meta) if linked(&meta) => {}
            Ok(meta) if meta.is_dir() => search_git(&child, root, search),
            Ok(meta) if meta.is_file() && meta.len() <= search.spec.max_bytes => {
                let _ = search.file(&child, relative, &mut FileHash::default());
            }
            Err(_) => search.uninspected += 1,
            _ => {}
        }
    }
}

fn survey(root: &Path, spec: Option<&SearchSpec>) -> Result<Value> {
    let mut search = spec.map(SearchResults::new);
    let mut inventory = Vec::new();
    let mut uninspected = 0;
    let outside_repo = !root.ancestors().any(repo_marker);
    for path in entries(root)? {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            uninspected += 1;
            continue;
        };
        let enabled = name != ".git" && spec.is_some_and(|s| !s.excluded(Path::new(name)));
        let (state, open) = snapshot(&path, root, &mut search, enabled)
            .unwrap_or_else(|_| (json!({"kind": "unreadable", "verdict": "ASK"}), false));
        let archivable = outside_repo
            && open
            && state["kind"] == "file"
            && patch::plain(name)
            && !name.contains('/')
            && !name.eq_ignore_ascii_case(".zodchi-audit.json");
        let displayed = spec.map_or_else(|| name.to_owned(), |s| redact_metadata(name, &s.terms));
        let mut item = json!({"path": displayed, "state": state, "archivable": archivable});
        if spec.is_some() {
            item["pathSha256"] = json!(sha256_hex(name));
        }
        inventory.push(item);
    }
    let mut report = json!({"root": root, "items": inventory, "uninspected": uninspected});
    if let Some(results) = search {
        report["search"] = results.into_value();
    }
    Ok(report)
}

pub fn resume(id: &str, given: Option<&Value>, retry: Option<&str>) -> Result<Exit> {
    let (mut journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    if run["workflow"] != NAME
        || run["version"] != VERSION
        || retry.is_some()
        || given.is_some_and(|value| !input_common::args_match(&run["inputs"], value))
    {
        return fail("Resume the workspace audit with its original run ID.");
    }
    let _lock = journal.lock()?;
    journal.load()?;
    if let Some(result) = journal.read_value("result.json") {
        finish_event(&mut journal)?;
        return Ok(Exit {
            code: if result["approved"] == true { 0 } else { 2 },
            result,
        });
    }
    let saved_inventory = journal.read_value("inventory.json");
    // Older runs have no marker and may also have been private searches.
    if saved_inventory.is_none() && run["searchRequired"].as_bool() != Some(false) {
        return fail("The audit inventory is unavailable. Start a new workspace audit with the original arguments.");
    }
    let root = run["repo"]
        .as_str()
        .map(Path::new)
        .ok_or_else(|| GatewayError("The journal has no audit root.".into()))?;
    inspect_path(root)?;
    let inventory = if let Some(value) = saved_inventory {
        value
    } else {
        let rows = survey(root, None)?;
        journal.write_value("inventory.json", &rows)?;
        rows
    };
    let inventory_digest = sha256_hex(inventory.to_string());
    let mut result = json!({
        "runId": id, "workflow": NAME, "version": VERSION, "journal": journal.dir,
        "inventory": journal.file("inventory.json"), "inventorySha256": inventory_digest,
        "items": inventory["items"].as_array().map(Vec::len).unwrap_or(0),
    });
    let Some(archive) = run["archive"].as_str().map(Path::new) else {
        result["approved"] = json!(true);
        result["outcome"] = json!("inventoried");
        journal.write_value("result.json", &result)?;
        finish_event(&mut journal)?;
        return Ok(Exit { code: 0, result });
    };
    let answer = journal
        .events()
        .iter()
        .rev()
        .find(|event| event["step"] == OWNER_STEP && event["ownerAnswer"].is_string())
        .and_then(|event| event["ownerAnswer"].as_str())
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let list = answer.as_ref().and_then(|answer| {
        (answer["inventorySha256"] == inventory_digest
            && answer.as_object().is_some_and(|fields| fields.len() == 2))
        .then(|| answer["copy"].as_array())
        .flatten()
    });
    let rows = inventory["items"]
        .as_array()
        .ok_or_else(|| GatewayError("The inventory has no item list.".into()))?;
    let mut unique = HashSet::new();
    let selected = list.and_then(|list| {
        list.iter()
            .map(|value| {
                let name = value.as_str()?;
                if !unique.insert(name) {
                    return None;
                }
                rows.iter().find(|row| {
                    (if inventory.get("search").is_some() {
                        row["pathSha256"] == name
                    } else {
                        row["path"] == name
                    }) && row["archivable"] == true
                })
            })
            .collect::<Option<Vec<&Value>>>()
    });
    let Some(selected) = selected else {
        let by = if inventory.get("search").is_some() {
            "pathSha256 (search is enabled)"
        } else {
            "name"
        };
        let question = format!(
            "Approve copies by precise inventory item {by}. Reply with a JSON object containing inventorySha256 {:?} and copy, an array of names marked archivable. An empty array keeps everything.",
            inventory_digest
        );
        if journal
            .last_event()
            .is_none_or(|event| event["kind"] != "waiting")
        {
            journal
                .append(json!({ "kind": "waiting", "step": OWNER_STEP, "question": question }))?;
        }
        result["status"] = json!("waiting");
        result["question"] = json!(question);
        result["approved"] = json!(false);
        return Ok(Exit { code: 2, result });
    };
    if root.ancestors().any(repo_marker) {
        return fail(
            "The workspace is now inside a Git repository. The inventory is available for review.",
        );
    }
    let mut receipts = Vec::new();
    if !selected.is_empty() {
        inspect_path(archive)?;
        if archive.ancestors().skip(1).any(repo_marker) {
            return fail("The archive now crosses a Git checkout.");
        }
        if journal.last("intent", "archive", 1).is_none() {
            if fs::symlink_metadata(archive).is_ok() {
                return fail("The approved archive directory already exists.");
            }
            journal.append(json!({ "kind": "intent", "step": "archive", "attempt": 1, "inventorySha256": inventory_digest }))?;
        }
        let marker = archive.join(".zodchi-audit.json");
        let expected = json!({ "runId": id, "inventorySha256": inventory_digest }).to_string();
        match fs::create_dir(archive) {
            Ok(()) => {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&marker)?;
                file.write_all(expected.as_bytes())?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(archive)?;
                let owned = fs::symlink_metadata(&marker)
                    .is_ok_and(|meta| !linked(&meta) && meta.is_file())
                    && fs::read_to_string(&marker).is_ok_and(|value| value == expected);
                if linked(&meta) || !meta.is_dir() || !owned {
                    return fail(
                        "The archive directory lacks this run's verified ownership record.",
                    );
                }
            }
            Err(error) => return Err(error.into()),
        }
        for row in selected {
            let display = row["path"].as_str().expect("inventory name");
            let original = if inventory.get("search").is_some() {
                entries(root)?
                    .into_iter()
                    .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
                    .find(|n| row["pathSha256"] == sha256_hex(n))
            } else {
                Some(display.to_owned())
            };
            let Some(name) = original else {
                receipts.push(json!({"path": display, "status": "skipped", "reason": "The source is unavailable."}));
                continue;
            };
            let sha = row["state"]["sha256"]
                .as_str()
                .expect("inventory fingerprint");
            let source = root.join(&name);
            let target = archive.join(&name);
            let status = match copy_verified(&source, &target, sha) {
                Ok(()) => {
                    if inventory.get("search").is_some() {
                        json!({"path": display, "pathSha256": row["pathSha256"], "sha256": sha, "status": "verified"})
                    } else {
                        json!({"path": display, "copy": target, "sha256": sha, "status": "verified"})
                    }
                }
                Err(error) => {
                    let reason = if inventory.get("search").is_some() {
                        "Copy verification failed."
                    } else {
                        &error.0
                    };
                    json!({"path": display, "status": "skipped", "reason": reason})
                }
            };
            receipts.push(status);
        }
    }
    let verified = receipts
        .iter()
        .filter(|row| row["status"] == "verified")
        .count();
    let all = verified == receipts.len();
    result["outcome"] = json!(if receipts.is_empty() {
        "kept"
    } else if all {
        "copied"
    } else {
        "partial"
    });
    result["approved"] = json!(all);
    result["copies"] = json!(receipts);
    journal.write_value("result.json", &result)?;
    finish_event(&mut journal)?;
    Ok(Exit {
        code: if all { 0 } else { 2 },
        result,
    })
}

fn copy_verified(source: &Path, target: &Path, expect: &str) -> Result<()> {
    let meta = fs::symlink_metadata(source)
        .map_err(|_| GatewayError("The source is unavailable.".into()))?;
    if linked(&meta) || !meta.is_file() || file_digest(source)? != expect {
        return fail("The source changed since inventory.");
    }
    if let Ok(meta) = fs::symlink_metadata(target) {
        return if !linked(&meta) && meta.is_file() && file_digest(target)? == expect {
            Ok(())
        } else {
            fail("The archive item already exists and its contents differ.")
        };
    }
    let temp = target
        .parent()
        .expect("archive parent")
        .join(format!(".copy-{:016x}.tmp", rand::random::<u64>()));
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let copy_path = &temp;
    let checked = (move || -> Result<()> {
        let mut input = fs::File::open(source)?;
        io::copy(&mut input, &mut output)?;
        output.flush()?;
        output.sync_all()?;
        drop(output);
        if file_digest(copy_path)? != expect || file_digest(source)? != expect {
            return fail("The source changed while it was being copied.");
        }
        fs::hard_link(copy_path, target)?;
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    checked
}

fn finish_event(journal: &mut Journal) -> Result<()> {
    if !journal
        .events()
        .iter()
        .any(|event| event["kind"] == "finished")
    {
        journal.append(json!({ "kind": "finished", "step": "result" }))?;
    }
    Ok(())
}

#[cfg(test)]
mod matcher_tests {
    use super::{
        glob_matches, indexed_terms, match_line, redact_metadata, search_reader, FileHash,
        SearchSpec,
    };
    use std::io::BufReader;
    use zodchi_core::util::sha256_hex;

    #[test]
    fn exclusion_globs_respect_directory_boundaries() {
        assert!(glob_matches("excluded", "excluded"));
        assert!(glob_matches("**/cache", "cache"));
        assert!(glob_matches("**/cache", "one/two/cache"));
        assert!(!glob_matches("**/cache", "mycache"));
        assert!(!glob_matches("**/cache", "one/mycache"));
        assert!(glob_matches("dir/?.txt", "dir/я.txt"));
        assert!(!glob_matches("dir/*", "dir/nested/file"));
    }

    #[test]
    fn metadata_redaction_preserves_original_unicode_boundaries() {
        let terms = indexed_terms("\nİ\nneedle\nΟΣ\n");
        assert_eq!(
            redact_metadata("İ-NEedLE-İ-ΟΣ.txt/ΟΣ", &terms),
            "[term 2]-[term 3]-[term 2]-[term 4].txt/[term 4]"
        );
    }

    #[test]
    fn counts_case_insensitive_unicode_matches_with_original_line_indices() {
        let terms = indexed_terms("\u{feff}unused\n\nПРИВЕТ\n");
        let mut counts = vec![(0, Vec::new()); terms.len()];
        match_line("Привет и привет", &terms, &mut counts, 1);
        match_line("ПРИВЕТ", &terms, &mut counts, 3);
        assert_eq!(terms[1].0, 3);
        assert_eq!(counts[1], (3, vec![1, 3]));
    }

    #[test]
    fn streaming_search_rejects_binary_and_oversized_input() {
        let mut spec = SearchSpec {
            terms: indexed_terms("needle\n"),
            exclude: Vec::new(),
            max_bytes: 100,
        };
        let text = b"Needle needle\nother\nNEEDLE";
        let mut hash = FileHash::default();
        let counts = search_reader(&mut BufReader::new(&text[..]), &mut hash, &spec)
            .unwrap()
            .unwrap();
        assert_eq!(counts[0], (3, vec![1, 3]));
        assert_eq!(hash.bytes, text.len() as u64);
        assert_eq!(hash.digest(), sha256_hex(text));

        for (bytes, limit) in [
            (&b"needle\n\0\ntrailing bytes"[..], 100),
            (&b"needle\n\xff\ntrailing bytes"[..], 100),
            (&b"needle\nline exceeds the limit"[..], 10),
        ] {
            spec.max_bytes = limit;
            let mut hash = FileHash::default();
            let mut reader = BufReader::new(bytes);
            assert!(search_reader(&mut reader, &mut hash, &spec)
                .unwrap()
                .is_none());
            hash.read_remaining(&mut reader).unwrap();
            assert_eq!(hash.bytes, bytes.len() as u64);
            assert_eq!(hash.digest(), sha256_hex(bytes));
        }
    }
}

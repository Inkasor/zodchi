//! Role files of the gateway. Lookup, validation and the normalized role JSON.

use crate::Res;
use serde_json::{json, Map, Value};
use std::{
    env,
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
};

const EXPERT_ONLY: &str = "only standard expert requests are supported";
const BAD_MODEL: &str = "invalid provider or missing model";
const BAD_RELEASE: &str = "invalid bundled release.json";
const BAD_QUESTIONS: &str = "questions is a list of 1 to 400 objects";
const MAX_QUESTIONS: usize = 400;
const MAX_QUESTION_BYTES: usize = 1 << 20;
const MAX_ROLE_TEXT_BYTES: usize = 64 << 10;
const EFFORTS: [&str; 7] = ["none", "low", "medium", "high", "xhigh", "max", "ultra"];
const CLAUDE: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];
const CLAUDE_IDS: [&str; 3] = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2"];
const REPO_ROLES: [&[&str]; 2] = [&[".zodchi", "roles"], &[".codex", "gateway"]];
const REPO_FACTS: [&[&str]; 2] = [&[".zodchi"], &[".codex", "gateway"]];
const KEYS: [&str; 15] = [
    "description",
    "extends",
    "kind",
    "mode",
    "model",
    "effort",
    "frame",
    "instructions",
    "outputSchema",
    "schema",
    "timeoutMin",
    "webSearch",
    "fast",
    "sandbox",
    "questions",
];

/// Role files under a trusted root. Bundled roles carry the digests that release.json lists.
struct Source {
    root: PathBuf,
    /// Repository folders below the root, empty for every other source.
    sub: &'static [&'static str],
    digests: Option<Map<String, Value>>,
}

impl Source {
    fn at(root: PathBuf) -> Self {
        Source {
            root,
            sub: &[],
            digests: None,
        }
    }

    fn dir(&self) -> PathBuf {
        self.sub
            .iter()
            .fold(self.root.clone(), |dir, part| dir.join(part))
    }

    /// A role file. Links are refused only for a repository role.
    fn role(&self, file: &str) -> Res<Map<String, Value>> {
        let bytes = if self.sub.is_empty() {
            self.verified(&self.root.join(file), file)?
        } else {
            self.read(file)?
        };
        match serde_json::from_slice(&bytes) {
            Ok(Value::Object(role)) => Ok(role),
            _ => Err(format!("invalid role {file}")),
        }
    }

    /// A file named by a role or the repository. It never leaves the root and never crosses a link.
    fn read(&self, name: &str) -> Res<Vec<u8>> {
        if !relative(name) {
            return Err(format!("unsafe role file path {name}"));
        }
        let mut path = self.root.clone();
        for part in self.sub {
            path.push(part);
            refuse_link(&path)?;
        }
        let mut key = Vec::new();
        for part in Path::new(name).components() {
            if let Component::Normal(part) = part {
                path.push(part);
                refuse_link(&path)?;
                key.push(part.to_string_lossy());
            }
        }
        self.verified(&path, &key.join("/"))
    }

    fn verified(&self, path: &Path, key: &str) -> Res<Vec<u8>> {
        let bytes =
            fs::read(path).map_err(|e| format!("cannot read role file {}: {e}", path.display()))?;
        if let Some(digests) = &self.digests {
            let digest = crate::store::digest(&bytes);
            if digests.get(key).and_then(Value::as_str) != Some(digest.as_str()) {
                return Err(format!(
                    "bundled role file {key} does not match release.json"
                ));
            }
        }
        Ok(bytes)
    }
}

fn simple(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Bundled roles of this version. They are either beside the executable with their own release.json,
/// or in a package whose release.json names this executable as its cli.
fn bundle() -> Res<Option<Source>> {
    let exe = env::current_exe().map_err(|e| format!("cannot locate the gateway: {e}"))?;
    let Some(dir) = exe.parent() else {
        return Ok(None);
    };
    let beside = dir.join("roles");
    if let Some(release) = versioned_release(&beside)? {
        let digests = release
            .get("files")
            .and_then(Value::as_object)
            .ok_or(BAD_RELEASE)?;
        return Ok(Some(Source {
            root: beside,
            sub: &[],
            digests: Some(digests.clone()),
        }));
    }
    let Some(package) = dir.parent() else {
        return Ok(None);
    };
    let Some(release) = versioned_release(package)? else {
        return Ok(None);
    };
    let roles = package.join("roles");
    let named = release
        .get("cli")
        .and_then(Value::as_str)
        .is_some_and(|cli| package.join(cli) == exe);
    if !named || !roles.is_dir() {
        return Ok(None);
    }
    let digests = match release.get("files") {
        None => None,
        Some(files) => Some(files.as_object().ok_or(BAD_RELEASE)?.clone()),
    };
    Ok(Some(Source {
        root: roles,
        sub: &[],
        digests,
    }))
}

/// The release.json of a folder, only when it names this version.
fn versioned_release(dir: &Path) -> Res<Option<Value>> {
    let text = match fs::read(dir.join("release.json")) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read bundled release.json: {e}")),
    };
    let release: Value = serde_json::from_slice(&text).map_err(|_| BAD_RELEASE)?;
    let current = release.get("version").and_then(Value::as_str) == Some(env!("CARGO_PKG_VERSION"));
    Ok(current.then_some(release))
}

#[cfg(windows)]
fn linked(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT covers symlinks and junctions.
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn linked(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn refuse_link(path: &Path) -> Res<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if linked(&meta) => Err(format!("refused a linked role path {}", path.display())),
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(format!("cannot inspect {} ({e})", path.display()))
        }
        _ => Ok(()),
    }
}

/// A downward path of simple names.
fn relative(name: &str) -> bool {
    let mut parts = Path::new(name)
        .components()
        .filter(|part| *part != Component::CurDir)
        .peekable();
    parts.peek().is_some()
        && parts.all(
            |part| matches!(part, Component::Normal(name) if name.to_str().is_some_and(simple)),
        )
}

/// The roles zodchi installed.
fn shared() -> Res<Source> {
    if let Some(dir) = env::var_os("ZODCHI_ROLES").filter(|dir| !dir.is_empty()) {
        let dir = PathBuf::from(dir);
        if !dir.is_absolute() {
            return Err("ZODCHI_ROLES must be an absolute path".into());
        }
        return Ok(Source::at(dir));
    }
    match bundle()? {
        Some(source) => Ok(source),
        None => Ok(Source::at(crate::store::home()?.join("roles"))),
    }
}

/// The source, the role file name and the role name. Repository roles come before shared ones.
fn locate(context: &Path, reference: &str) -> Res<(Source, String, String)> {
    let path = Path::new(reference);
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        let file = path.file_name().and_then(OsStr::to_str);
        let name = path.file_stem().and_then(OsStr::to_str);
        let (Some(file), Some(name)) = (file, name) else {
            return Err(format!("invalid role path {reference}"));
        };
        let dir = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        refuse_link(&dir.join(file))?;
        let source = Source::at(dir.to_path_buf());
        return Ok((source, file.to_owned(), name.to_owned()));
    }
    if !simple(reference) {
        return Err(format!("invalid role name {reference}"));
    }
    let file = format!("{reference}.json");
    for sub in REPO_ROLES {
        let source = Source {
            root: context.to_path_buf(),
            sub,
            digests: None,
        };
        if source
            .dir()
            .join(&file)
            .try_exists()
            .map_err(|e| format!("cannot inspect role {reference} ({e})"))?
        {
            return Ok((source, file, reference.to_owned()));
        }
    }
    Ok((shared()?, file, reference.to_owned()))
}

/// The shared role that a role extends, with its source.
fn extended(own: &Map<String, Value>, file: &Path) -> Res<Option<(Source, Map<String, Value>)>> {
    let Some(extends) = own.get("extends") else {
        return Ok(None);
    };
    let name = extends.as_str().unwrap_or("");
    let invalid = || format!("extends {name} is not an installed shared role");
    if !simple(name) {
        return Err(invalid());
    }
    let source = shared()?;
    let base = format!("{name}.json");
    let path = source.root.join(&base);
    let same = std::path::absolute(&path).ok() == std::path::absolute(file).ok();
    if same || !path.is_file() {
        return Err(invalid());
    }
    let role = source.role(&base)?;
    if role.contains_key("extends") {
        return Err(format!(
            "shared role {name} extends another role, one level only"
        ));
    }
    Ok(Some((source, role)))
}

fn read_text(source: &Source, name: &str, invalid: &str) -> Res<String> {
    String::from_utf8(source.read(name)?).map_err(|_| invalid.into())
}

/// The frame or inline instructions of one role file.
fn layer_text(role: &Map<String, Value>, source: &Source) -> Res<Option<String>> {
    match (role.get("frame"), role.get("instructions")) {
        (Some(_), Some(_)) => Err("a role takes a frame or instructions, not both".into()),
        (Some(frame), None) => {
            let frame = frame
                .as_str()
                .filter(|frame| relative(frame))
                .ok_or("invalid frame")?;
            read_text(source, frame, "frame is not UTF-8").map(Some)
        }
        (None, Some(text)) => Ok(Some(
            text.as_str().ok_or("invalid instructions")?.to_owned(),
        )),
        (None, None) => Ok(None),
    }
}

/// The facts of the repository, from the first of its two places that has them.
fn facts(context: &Path) -> Res<Option<String>> {
    for sub in REPO_FACTS {
        let source = Source {
            root: context.to_path_buf(),
            sub,
            digests: None,
        };
        if source
            .dir()
            .join("facts.md")
            .try_exists()
            .map_err(|e| format!("cannot inspect repository facts ({e})"))?
        {
            return read_text(&source, "facts.md", "repository facts are not UTF-8").map(Some);
        }
    }
    Ok(None)
}

fn check_questions(value: Value) -> Res<Value> {
    let value = match value {
        Value::String(text) => {
            serde_json::from_str::<Value>(&text).map_err(|_| "invalid questions")?
        }
        value => value,
    };
    let list = value
        .as_array()
        .filter(|list| (1..=MAX_QUESTIONS).contains(&list.len()))
        .ok_or(BAD_QUESTIONS)?;
    let mut names: Vec<&str> = Vec::new();
    for item in list {
        let item = item.as_object().ok_or(BAD_QUESTIONS)?;
        let kind = item.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("predicate" | "choice" | "score")) {
            return Err("unsupported question type".into());
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or("question name is required")?;
        if names.contains(&name) {
            return Err(format!("duplicate question {name}"));
        }
        names.push(name);
        let asked = match item.get("instructions") {
            Some(Value::String(text)) => !text.trim().is_empty(),
            Some(Value::Array(parts)) => !parts.is_empty(),
            _ => false,
        };
        if !asked {
            return Err("question instructions are required".into());
        }
        check_rubric(item)?;
    }
    if value.to_string().len() > MAX_QUESTION_BYTES {
        return Err("the questions are larger than 1024 KB".into());
    }
    Ok(value)
}

/// The optional `expect` and `known` fields of a question.
fn check_rubric(item: &Map<String, Value>) -> Res<()> {
    let expect = item.get("expect");
    if let Some(known) = item.get("known") {
        let named = known.as_str().is_some_and(|text| !text.trim().is_empty());
        if !named || expect.is_none() {
            return Err("known names the open task of a question that has expect".into());
        }
    }
    let Some(expect) = expect else {
        return Ok(());
    };
    match item.get("type").and_then(Value::as_str) {
        Some("predicate") if expect.is_boolean() => Ok(()),
        Some("predicate") => Err("expect of a predicate is true or false".into()),
        Some("choice") => check_choice(item.get("choices"), expect),
        _ => Err("expect belongs to a predicate or a choice".into()),
    }
}

/// The expected values are a proper, non-repeating part of the offered ones.
fn check_choice(choices: Option<&Value>, expect: &Value) -> Res<()> {
    let mut offered: Vec<&Value> = Vec::new();
    for choice in choices.and_then(Value::as_array).into_iter().flatten() {
        let value = choice.get("value").unwrap_or(&Value::Null);
        if !offered.contains(&value) {
            offered.push(value);
        }
    }
    let wanted = match expect {
        Value::Array(list) => list.as_slice(),
        one => std::slice::from_ref(one),
    };
    let proper = !wanted.is_empty()
        && wanted.len() < offered.len()
        && wanted.iter().enumerate().all(|(index, value)| {
            value.is_string() && offered.contains(&value) && !wanted[..index].contains(value)
        });
    if !proper {
        return Err("expect of a choice is one of its values or a list of some of them".into());
    }
    Ok(())
}

/// A Claude alias, full model ID or versioned haiku ID.
fn claude_model(model: &str) -> bool {
    CLAUDE.contains(&model)
        || CLAUDE_IDS.contains(&model)
        || model.strip_prefix("claude-haiku-").is_some_and(|version| {
            version
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Claude models serve only the text role of their provider. Codex takes no Claude name.
fn model_fits(model: &str, provider: &str, kind: &str) -> bool {
    let claude = claude_model(model);
    match provider {
        "claude" => claude && kind == "text",
        "codex" => {
            let named_claude = model
                .as_bytes()
                .get(..6)
                .is_some_and(|start| start.eq_ignore_ascii_case(b"claude"));
            !claude && !named_claude
        }
        _ => false,
    }
}

/// Load, validate and normalize a role. Explicit CLI values override the role file.
pub fn load(
    context: &Path,
    reference: &str,
    model: Option<&str>,
    effort: Option<&str>,
    questions: Option<Value>,
    provider: &str,
    paid: bool,
) -> Res<Value> {
    let (source, file, name) = locate(context, reference)?;
    let own = source.role(&file)?;
    let base = extended(&own, &source.dir().join(&file))?;
    let mut role = base
        .as_ref()
        .map(|(_, theirs)| theirs.clone())
        .unwrap_or_default();
    role.extend(own.clone());
    if role.get("mode").and_then(Value::as_str) != Some("expert")
        || role
            .get("fast")
            .is_some_and(|fast| fast.as_bool() != Some(false))
    {
        return Err(EXPERT_ONLY.into());
    }
    if let Some(key) = role.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(format!("unsupported role key {key}"));
    }
    let sandbox = role.get("sandbox").filter(|sandbox| !sandbox.is_null());
    if sandbox.is_some_and(|sandbox| sandbox.as_str() != Some("read-only")) {
        return Err("expert roles run only in the read-only sandbox".into());
    }
    if role
        .get("description")
        .is_some_and(|text| !text.is_string())
    {
        return Err("invalid role description".into());
    }
    let kind = match role.get("kind").filter(|kind| !kind.is_null()) {
        None => "text",
        Some(kind) => kind
            .as_str()
            .filter(|kind| matches!(*kind, "text" | "image" | "decisions"))
            .ok_or("unsupported role kind")?,
    };
    let decisions = kind == "decisions";
    let own_questions = role.get("questions").filter(|value| !value.is_null());
    let questions = match (questions, own_questions) {
        (None, None) if decisions => return Err("decisions require --questions".into()),
        (None, None) => None,
        _ if !decisions => return Err("questions are only for decisions roles".into()),
        (Some(value), _) => Some(check_questions(value)?),
        (None, Some(Value::String(file))) if relative(file) => {
            let origin = match &base {
                Some((shared, _)) if !own.contains_key("questions") => shared,
                _ => &source,
            };
            let value: Value =
                serde_json::from_slice(&origin.read(file)?).map_err(|_| "invalid questions")?;
            Some(check_questions(value)?)
        }
        (None, Some(value)) => Some(check_questions(value.clone())?),
    };
    if paid && !decisions {
        return Err("--paid is only for decisions roles".into());
    }
    if decisions && !paid {
        return Err("decisions are paid by the API key and require --paid".into());
    }
    let model = match (model, role.get("model")) {
        (Some(model), _) => model,
        (None, Some(model)) => model.as_str().ok_or(BAD_MODEL)?,
        (None, None) => return Err(BAD_MODEL.into()),
    };
    let fits = model_fits(model, provider, kind);
    let valid = model.len() <= 64
        && model
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if !fits || !valid {
        return Err(BAD_MODEL.into());
    }
    let effort = match (
        effort,
        role.get("effort").filter(|effort| !effort.is_null()),
    ) {
        (Some(effort), _) => Some(effort),
        (None, Some(effort)) => Some(effort.as_str().ok_or("invalid effort")?),
        (None, None) => None,
    };
    match effort {
        Some(_) if decisions => return Err("a decisions role has no effort".into()),
        Some(effort) if EFFORTS.contains(&effort) => {}
        None if decisions => {}
        _ => return Err("effort is one of none, low, medium, high, xhigh, max, ultra".into()),
    }
    let mut frames = Vec::new();
    if let Some((shared, theirs)) = &base {
        frames.extend(layer_text(theirs, shared)?);
    }
    frames.extend(layer_text(&own, &source)?);
    frames.extend(facts(context)?);
    let instructions = frames
        .iter()
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if instructions.len() > MAX_ROLE_TEXT_BYTES {
        return Err("the frame is larger than 64 KB".into());
    }
    let (layer, origin) = match &base {
        Some((shared, theirs))
            if !own.contains_key("schema") && !own.contains_key("outputSchema") =>
        {
            (theirs, shared)
        }
        _ => (&own, &source),
    };
    let schema = match (layer.get("outputSchema"), layer.get("schema")) {
        (Some(_), Some(_)) => return Err("a role takes outputSchema or schema, not both".into()),
        (Some(schema), None) => schema.clone(),
        (None, Some(file)) => {
            let file = file
                .as_str()
                .filter(|file| relative(file))
                .ok_or("invalid schema")?;
            serde_json::from_slice(&origin.read(file)?)
                .map_err(|_| format!("invalid schema {file}"))?
        }
        (None, None) => Value::Null,
    };
    if !schema.is_null() && kind != "text" {
        return Err("a schema belongs to a text role".into());
    }
    if !schema.is_null() && (!schema.is_object() || schema.to_string().len() > MAX_ROLE_TEXT_BYTES)
    {
        return Err("the schema is a JSON object of at most 64 KB".into());
    }
    let minutes = match role.get("timeoutMin").filter(|value| !value.is_null()) {
        None => Some(30.0),
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        Some(_) => None,
    };
    let minutes = minutes
        .filter(|m| m.is_finite() && *m * 60_000.0 >= 1000.0 && *m <= 60.0)
        .ok_or("the time limit of an expert call is at most 60 minutes")?;
    let timeout = if minutes.fract() == 0.0 {
        json!(minutes as u64)
    } else {
        json!(minutes)
    };
    let web = match role.get("webSearch") {
        None => None,
        Some(web) => Some(web.as_bool().ok_or("webSearch is true or false")?),
    };
    if web == Some(true) && kind != "text" {
        return Err("webSearch true requires a text role".into());
    }
    if sandbox.is_some() && web != Some(true) {
        return Err("sandbox belongs to a work role unless webSearch is true".into());
    }
    let mut out = json!({
        "name": name,
        "kind": kind,
        "mode": "expert",
        "model": model,
        "effort": effort,
        "instructions": instructions,
        "outputSchema": schema,
        "timeoutMin": timeout
    });
    if let Value::Object(map) = &mut out {
        if let Some(web) = web {
            map.insert("webSearch".into(), web.into());
        }
        if role.contains_key("fast") {
            map.insert("fast".into(), false.into());
        }
        if let Some(questions) = questions {
            map.insert("questions".into(), questions);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paid_for_a_text_role() {
        let role = concat!(env!("CARGO_MANIFEST_DIR"), "/../roles/text.json");
        let context = Path::new(env!("CARGO_MANIFEST_DIR"));
        let error = load(context, role, None, None, None, "codex", true).unwrap_err();
        assert_eq!(error, "--paid is only for decisions roles");
    }

    #[test]
    fn confines_ancillary_names() {
        assert!(relative("frames/nested/a.md"));
        let drive = format!("{}:{}a.md", 'C', '\\');
        for name in ["", ".", "../a.md", "a/../../b", "/a.md", drive.as_str()] {
            assert!(!relative(name), "{name}");
        }
    }

    #[test]
    fn accepts_claude_aliases_and_full_ids() {
        for model in [
            "opus",
            "sonnet",
            "haiku",
            "fable",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-fable-5-2",
            // A sample of the numeric form only.
            "claude-haiku-5-1",
        ] {
            assert!(model_fits(model, "claude", "text"), "{model}");
        }
    }

    #[test]
    fn rejects_unrecognised_claude_ids() {
        for model in [
            "claude-opus-9-9",
            "claude-opus",
            "claude-haiku-",
            "claude-haiku-5-",
            "claude-haiku-x-1",
            "claude-haiku-5--1",
            "Claude-opus-5-5",
        ] {
            assert!(!model_fits(model, "claude", "text"), "{model}");
            assert!(!model_fits(model, "codex", "text"), "{model}");
        }
        for model in ["gpt-5", ""] {
            assert!(!model_fits(model, "claude", "text"), "{model}");
        }
    }

    #[test]
    fn keeps_provider_separation() {
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-fable-5-2",
            "claude-haiku-5-1",
            "opus",
            "haiku",
        ] {
            assert!(!model_fits(model, "codex", "text"), "{model}");
        }
        assert!(model_fits("gpt-5", "codex", "text"));
        for kind in ["image", "decisions"] {
            assert!(!model_fits("claude-opus-5-5", "claude", kind), "{kind}");
        }
        assert!(!model_fits("claude-opus-5-5", "other", "text"));
    }

    #[test]
    fn load_refuses_a_wrong_claude_id() {
        let role = concat!(env!("CARGO_MANIFEST_DIR"), "/../roles/text.json");
        let context = Path::new(env!("CARGO_MANIFEST_DIR"));
        let error = |model, provider| {
            load(context, role, Some(model), None, None, provider, false).unwrap_err()
        };
        assert_eq!(error("claude-opus-5-5", "codex"), BAD_MODEL);
        assert_eq!(error("claude-opus-9-9", "claude"), BAD_MODEL);
    }
}

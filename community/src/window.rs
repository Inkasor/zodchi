//! The context window of a model: the built-in one, which the settings of the user can only lower.

use std::path::{Path, PathBuf};
use zodchi_disk::Root;

const READ_LIMIT: u64 = 1_048_576;
const PARSE_LIMIT: usize = 1_048_576;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub tokens: usize,
    /// `built-in` or the settings file that lowered the window.
    pub source: String,
}

/// The folders of the user, as the process of the command names them.
#[derive(Debug, Clone, Copy, Default)]
pub struct Folders<'a> {
    pub home: Option<&'a Path>,
    /// `CLAUDE_CONFIG_DIR`.
    pub claude: Option<&'a Path>,
    /// `CODEX_HOME`.
    pub codex: Option<&'a Path>,
}

/// The window in tokens of `model` for the project.
pub fn resolve(provider: &str, model: &str, project: &Root, folders: Folders<'_>) -> Window {
    let ceiling = zodchi_contract::window(provider, model);
    let setting = match provider {
        "claude" => claude(model, project, folders),
        "codex" => codex(folders),
        _ => None,
    };
    match setting {
        Some((tokens, file)) if tokens < ceiling => Window {
            tokens,
            source: file.display().to_string(),
        },
        _ => Window {
            tokens: ceiling,
            source: "built-in".to_owned(),
        },
    }
}

fn claude(model: &str, project: &Root, folders: Folders<'_>) -> Option<(usize, PathBuf)> {
    for name in ["settings.local.json", "settings.json"] {
        let file = Path::new(".claude").join(name);
        if let Some(tokens) = text(project, &file).and_then(|text| compact(&text, model)) {
            return Some((tokens, project.path().join(file)));
        }
    }
    let folder = user(folders.claude, folders.home, ".claude");
    users(folder, "settings.json", |text| compact(text, model))
}

fn codex(folders: Folders<'_>) -> Option<(usize, PathBuf)> {
    let folder = user(folders.codex, folders.home, ".codex");
    users(folder, "config.toml", top_level)
}

/// The folder that the variable names, or else the folder `name` of the home folder.
fn user(named: Option<&Path>, home: Option<&Path>, name: &str) -> Option<PathBuf> {
    named
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(name)))
}

/// The setting of a file in a folder of the user, with the path of that file.
fn users(
    folder: Option<PathBuf>,
    file: &str,
    setting: impl Fn(&str) -> Option<usize>,
) -> Option<(usize, PathBuf)> {
    let folder = folder?;
    let root = zodchi_disk::open(&folder).ok()?;
    let tokens = setting(&text(&root, Path::new(file))?)?;
    Some((tokens, folder.join(file)))
}

/// The text of a settings file; nothing when it cannot be read within the limit.
fn text(root: &Root, file: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    root.read(file, READ_LIMIT, &mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

/// `modelSettings.<model>.autoCompactWindow` of the settings of Claude.
fn compact(text: &str, model: &str) -> Option<usize> {
    let settings = zodchi_json::parse(text, PARSE_LIMIT).ok()?;
    let settings = settings.get("modelSettings")?.get(model)?;
    let tokens = settings.get("autoCompactWindow")?.as_u64()?;
    usize::try_from(tokens).ok().filter(|&tokens| tokens > 0)
}

/// `model_context_window` among the keys of the settings of Codex before the first table.
fn top_level(text: &str) -> Option<usize> {
    // The end of the multi-line string that the lines are inside of.
    let mut quote = None;
    for line in text.lines() {
        if let Some(mark) = quote {
            if line.contains(mark) {
                quote = None;
            }
            continue;
        }
        let line = line.trim_start();
        if line.starts_with('[') {
            break;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "model_context_window" {
                return integer(value.split('#').next()?.trim());
            }
        }
        let marks = ["\"\"\"", "'''"];
        quote = marks
            .into_iter()
            .find(|mark| line.matches(*mark).count() == 1);
    }
    None
}

/// A positive decimal integer of TOML; an underscore stands only between digits.
fn integer(value: &str) -> Option<usize> {
    let value = value.strip_prefix('+').unwrap_or(value);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if value.starts_with('0') || !value.split('_').all(digits) {
        return None;
    }
    value.replace('_', "").parse().ok()
}

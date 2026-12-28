use crate::host::Folder;
use crate::Case;
use std::path::{Path, PathBuf};
use zodchi_community::window::{resolve, Folders, Window};
use zodchi_disk::{open, open_fleeting, Root};

pub const CASES: &[Case] = &[
    ("community-window-claude", claude),
    ("community-window-codex", codex),
];

const MODEL: &str = "claude-opus-5-6";
const LOCAL: &str = "project/.claude/settings.local.json";
const PROJECT: &str = "project/.claude/settings.json";
const USER: &str = "home/.claude/settings.json";
const CONFIG: &str = "config/settings.json";
const HOME_CODEX: &str = "home/.codex/config.toml";
const NAMED_CODEX: &str = "codex/config.toml";
const FILES: [&str; 6] = [LOCAL, PROJECT, USER, CONFIG, HOME_CODEX, NAMED_CODEX];
const FOLDERS: [&str; 7] = [
    "project",
    "project/.claude",
    "home",
    "home/.claude",
    "home/.codex",
    "config",
    "codex",
];

/// A temporary folder with a project and the folders of a user; all is removed with it.
struct Site {
    root: Root,
    folder: Folder,
}

impl Site {
    fn new() -> Site {
        let folder = Folder::new();
        let root = open_fleeting(&folder.path).unwrap();
        for name in FOLDERS {
            root.make_folder(Path::new(name)).unwrap();
        }
        Site { root, folder }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path.join(name)
    }

    fn remove(&self, name: &str) {
        if let Ok(pin) = self.root.pin(Path::new(name)) {
            self.root.remove(pin).unwrap_or(());
        }
    }

    fn put(&self, name: &str, text: &str) {
        self.remove(name);
        let path = Path::new(name);
        self.root.stage(path, text.as_bytes(), 0o644).unwrap();
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        for name in FILES {
            self.remove(name);
        }
        for name in FOLDERS.iter().rev() {
            self.root.remove_folder(Path::new(name)).unwrap_or(());
        }
    }
}

fn built_in(tokens: usize) -> Window {
    Window {
        tokens,
        source: "built-in".to_owned(),
    }
}

fn lowered(tokens: usize, file: PathBuf) -> Window {
    Window {
        tokens,
        source: file.display().to_string(),
    }
}

fn setting(model: &str, tokens: &str) -> String {
    format!(r#"{{"modelSettings":{{"{model}":{{"autoCompactWindow":{tokens}}}}}}}"#)
}

fn claude() {
    let site = Site::new();
    let project = open(&site.path("project")).unwrap();
    let (home, config) = (site.path("home"), site.path("config"));
    let folders = Folders {
        home: Some(&home),
        ..Folders::default()
    };
    let window = |folders: Folders<'_>| resolve("claude", MODEL, &project, folders);
    let ceiling = built_in(300_000);
    assert_eq!(window(folders), ceiling);
    assert_eq!(window(Folders::default()), ceiling);

    let user = home.join(".claude").join("settings.json");
    site.put(USER, &setting(MODEL, "1000"));
    assert_eq!(window(folders), lowered(1_000, user.clone()));
    let shared = project.path().join(".claude").join("settings.json");
    site.put(PROJECT, &setting(MODEL, "2000"));
    assert_eq!(window(folders), lowered(2_000, shared.clone()));
    let local = project.path().join(".claude").join("settings.local.json");
    site.put(LOCAL, &setting(MODEL, "3000"));
    assert_eq!(window(folders), lowered(3_000, local));

    let values = ["0", "-1", "1.5", "\"5000\"", "null"];
    let mut bad = values.map(|tokens| setting(MODEL, tokens)).to_vec();
    bad.extend(["{", "[]", "{}"].map(str::to_owned));
    bad.push(setting("claude-opus-5", "10"));
    bad.push(setting("CLAUDE-OPUS-5-6", "10"));
    bad.push(setting(MODEL, "10") + &" ".repeat(1_048_576));
    for (number, text) in bad.iter().enumerate() {
        site.put(LOCAL, text);
        let expected = lowered(2_000, shared.clone());
        assert_eq!(window(folders), expected, "bad setting {number}");
    }

    // The first valid setting counts, and it cannot raise the window.
    for tokens in ["300000", "900000"] {
        site.put(LOCAL, &setting(MODEL, tokens));
        assert_eq!(window(folders), ceiling);
    }

    site.remove(LOCAL);
    site.remove(PROJECT);
    site.put(CONFIG, &setting(MODEL, "4000"));
    let named = Folders {
        claude: Some(&config),
        ..folders
    };
    let expected = lowered(4_000, config.join("settings.json"));
    assert_eq!(window(named), expected);
    assert_eq!(window(folders), lowered(1_000, user));
    site.remove(CONFIG);
    assert_eq!(window(named), ceiling);
}

fn codex() {
    let site = Site::new();
    let project = open(&site.path("project")).unwrap();
    let (home, other) = (site.path("home"), site.path("codex"));
    let folders = Folders {
        home: Some(&home),
        ..Folders::default()
    };
    let window = |folders: Folders<'_>| resolve("codex", "gpt-6.1-terra", &project, folders);
    let ceiling = built_in(272_000);
    assert_eq!(window(folders), ceiling);

    let user = home.join(".codex").join("config.toml");
    let valid = "# note\nmodel = \"m\"\nmodel_context_window = 128_000 # note\n[a]\nmodel_context_window = 5\n";
    site.put(HOME_CODEX, valid);
    assert_eq!(window(folders), lowered(128_000, user.clone()));
    let text = "notes = \"\"\"\n[a]\nmodel_context_window = 5\n\"\"\"\nmodel_context_window = 7\n";
    site.put(HOME_CODEX, text);
    assert_eq!(window(folders), lowered(7, user));

    let values = [
        "0", "-5", "1__000", "_100", "100_", "010", "1.5", "\"5000\"", "5000 x", "", "999_999",
    ];
    for value in values {
        site.put(HOME_CODEX, &format!("model_context_window = {value}\n"));
        assert_eq!(window(folders), ceiling, "{value}");
    }
    let scoped = "[a]\nmodel_context_window = 5\n".to_owned();
    let commented = "# model_context_window = 5\n".to_owned();
    let long = "model_context_window = 7\n#".to_owned() + &"a".repeat(1_048_576);
    for (number, text) in [scoped, commented, long].iter().enumerate() {
        site.put(HOME_CODEX, text);
        assert_eq!(window(folders), ceiling, "bad file {number}");
    }

    site.put(HOME_CODEX, "model_context_window = 1000\n");
    site.put(NAMED_CODEX, "model_context_window=4000\n");
    let named = Folders {
        codex: Some(&other),
        ..folders
    };
    let expected = lowered(4_000, other.join("config.toml"));
    assert_eq!(window(named), expected);
    site.remove(NAMED_CODEX);
    assert_eq!(window(named), ceiling);
}

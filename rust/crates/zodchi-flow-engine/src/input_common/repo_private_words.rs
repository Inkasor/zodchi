use super::{private_words, Scrubber};
use crate::git::Git;
use serde_json::{json, Value};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use zodchi_core::config::Config;
use zodchi_core::util::{fail, sha256_hex, Result};

const READ: &str = "Cannot read the selected workflow private-words file.";
const IDENTITY: &str = "Cannot determine the repository identity for workflow private words.";
const POLICY: &str = "Cannot use the operator repository private-words configuration.";
const INVALID: &str = "The workflow private-words binding is invalid.";
const CHANGED: &str = "The selected workflow private-words file changed since admission.";

fn ordinary(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

fn directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if ordinary(&meta) && meta.is_dir() => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        _ => fail(POLICY),
    }
}

fn identity(source: &Git) -> Result<String> {
    let output = source
        .run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .map_err(|_| zodchi_core::util::GatewayError(IDENTITY.into()))?;
    let path_text = output.strip_suffix('\n').unwrap_or(&output);
    let path_text = path_text.strip_suffix('\r').unwrap_or(path_text);
    let path = fs::canonicalize(path_text)
        .map_err(|_| zodchi_core::util::GatewayError(IDENTITY.into()))?;
    let name = path
        .to_str()
        .ok_or_else(|| zodchi_core::util::GatewayError(IDENTITY.into()))?;
    #[cfg(windows)]
    let name = if let Some(rest) = name.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        name.strip_prefix(r"\\?\").unwrap_or(name).to_owned()
    };
    Ok(sha256_hex(name.as_bytes()))
}

fn trusted_home(config: &Config, source: &Git) -> Result<()> {
    let home = fs::canonicalize(&config.home)
        .map_err(|_| zodchi_core::util::GatewayError(POLICY.into()))?;
    let root = fs::canonicalize(&source.root)
        .map_err(|_| zodchi_core::util::GatewayError(POLICY.into()))?;
    if home.starts_with(root) {
        return fail(POLICY);
    }
    Ok(())
}

fn read(path: &Path, strict: bool, optional: bool) -> Result<Option<String>> {
    let metadata = if strict {
        fs::symlink_metadata(path)
    } else {
        fs::metadata(path)
    };
    match metadata {
        Err(e) if optional && e.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() && (!strict || ordinary(&meta)) => {}
        _ => return fail(READ),
    }
    fs::read_to_string(path)
        .map(Some)
        .map_err(|_| zodchi_core::util::GatewayError(READ.into()))
}

fn digest(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

impl Scrubber {
    /// Load the selected list and its private journal binding.
    #[doc(hidden)]
    pub fn for_code_package(
        config: &Config,
        source: &Git,
        binding: Option<&Value>,
    ) -> Result<(Self, Value)> {
        let registry = config.home.join("repo-private-words");
        let fallback = config.home.join("private-words.txt");
        let (selected, saved, strict, optional) = if let Some(binding) = binding {
            let obj = binding
                .as_object()
                .ok_or_else(|| zodchi_core::util::GatewayError(INVALID.into()))?;
            if binding["version"] != 1 {
                return fail(INVALID);
            }
            match binding["source"].as_str() {
                Some("environment") if obj.len() == 4 && digest(&binding["sha256"]) => {
                    let path = binding["path"]
                        .as_str()
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .ok_or_else(|| zodchi_core::util::GatewayError(INVALID.into()))?;
                    (path, binding.clone(), false, false)
                }
                Some("repository")
                    if obj.len() == 4
                        && digest(&binding["sha256"])
                        && digest(&binding["repoKey"]) =>
                {
                    trusted_home(config, source)?;
                    if identity(source)? != binding["repoKey"].as_str().unwrap_or("") {
                        return fail(INVALID);
                    }
                    if !directory(&registry)?
                        || !directory(&registry.join(binding["repoKey"].as_str().unwrap_or("")))?
                    {
                        return fail(READ);
                    }
                    (
                        registry
                            .join(binding["repoKey"].as_str().unwrap_or(""))
                            .join("private-words.txt"),
                        binding.clone(),
                        true,
                        false,
                    )
                }
                Some("fallback")
                    if obj.len() == 3
                        && obj.contains_key("sha256")
                        && (binding["sha256"].is_null() || digest(&binding["sha256"])) =>
                {
                    (
                        fallback,
                        binding.clone(),
                        false,
                        binding["sha256"].is_null(),
                    )
                }
                _ => return fail(INVALID),
            }
        } else if let Some(path) = std::env::var_os("ZODCHI_DENYLIST") {
            if path.is_empty() {
                return fail(READ);
            }
            let path = std::path::absolute(PathBuf::from(path))
                .map_err(|_| zodchi_core::util::GatewayError(READ.into()))?;
            if path.to_str().is_none() {
                return fail(READ);
            }
            let text = read(&path, false, false)?.unwrap_or_default();
            let binding = json!({"version": 1, "source": "environment", "path": path, "sha256": sha256_hex(text.as_bytes())});
            return Ok((
                Self {
                    words: private_words(&text),
                },
                binding,
            ));
        } else if directory(&registry)? {
            trusted_home(config, source)?;
            let key = identity(source)?;
            let slot = registry.join(&key);
            if directory(&slot)? {
                let path = slot.join("private-words.txt");
                let text = read(&path, true, false)?.unwrap_or_default();
                let binding = json!({"version": 1, "source": "repository", "repoKey": key, "sha256": sha256_hex(text.as_bytes())});
                return Ok((
                    Self {
                        words: private_words(&text),
                    },
                    binding,
                ));
            }
            (fallback, Value::Null, false, true)
        } else {
            (fallback, Value::Null, false, true)
        };
        let contents = read(&selected, strict, optional)?;
        let actual = contents.as_ref().map(|text| sha256_hex(text.as_bytes()));
        if binding.is_some() && saved["sha256"] != json!(actual) {
            return fail(CHANGED);
        }
        let saved = if binding.is_some() {
            saved
        } else {
            json!({"version": 1, "source": "fallback", "sha256": actual})
        };
        Ok((
            Self {
                words: private_words(contents.as_deref().unwrap_or("")),
            },
            saved,
        ))
    }
}

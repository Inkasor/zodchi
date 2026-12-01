//! Git, run as a program in the repository of the run. Every call names its arguments exactly (no shell), and an
//! alternate index (`GIT_INDEX_FILE`) keeps the candidate tree and the export away from the user's own index.

use std::cell::Cell;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use zodchi_core::process::command_without_window;
use zodchi_core::util::{fail, GatewayError, Result};

fn git_command() -> Command {
    let command = command_without_window("git");
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        if std::env::var_os("ZODCHI_GIT_CONSOLE").as_deref() != Some(std::ffi::OsStr::new("window"))
        {
            // Avoid a console host per Git start; Git starts its own children detached too.
            command.creation_flags(0x0000_0008);
        }
        command
    };
    command
}

/// With `ZODCHI_GIT_TRACE=<file>`, every git start of the engine appends one JSON line: the zodchi process (pid and
/// its first arguments), the git arguments, the time it took and the engine source line that asked. For measuring
/// only; nothing reads the file.
fn trace(args: &[&str], started: std::time::Instant, at: &std::panic::Location<'_>) {
    let Some(file) = std::env::var_os("ZODCHI_GIT_TRACE") else {
        return;
    };
    let process: Vec<String> = std::env::args().skip(1).take(3).collect();
    let line = serde_json::json!({
        "pid": std::process::id(), "process": process, "git": args.iter().take(4).collect::<Vec<_>>(),
        "ms": started.elapsed().as_millis() as u64, "at": format!("{}:{}", at.file(), at.line()),
    });
    if let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(out, "{line}");
    }
}

fn trace_batch(expression: &str, started: std::time::Instant, at: &std::panic::Location<'_>) {
    let Some(file) = std::env::var_os("ZODCHI_GIT_TRACE") else {
        return;
    };
    let process: Vec<String> = std::env::args().skip(1).take(3).collect();
    let line = serde_json::json!({ "pid": std::process::id(), "process": process, "git": ["cat-file", expression], "via": "batch", "ms": started.elapsed().as_millis() as u64, "at": format!("{}:{}", at.file(), at.line()) });
    if let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(out, "{line}");
    }
}

/// Dispatch records are separate from process starts, including a local hit in the program backend.
fn trace_dispatch(operation: &str, selected: Backend, rejection: Option<&str>) {
    if std::env::var("ZODCHI_GIT_TRACE_DISPATCH").as_deref() != Ok("1") {
        return;
    }
    let Some(file) = std::env::var_os("ZODCHI_GIT_TRACE") else {
        return;
    };
    let backend = match selected {
        Backend::Program => "program",
        Backend::Gix => "gix",
        Backend::Both => "both",
    };
    let line = serde_json::json!({
        "pid": std::process::id(), "via": "dispatch", "operation": operation,
        "backend": backend, "fast_hit": rejection.is_none(), "rejection": rejection,
    });
    if let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(out, "{line}");
    }
}

fn compare_backend<T: std::fmt::Debug + PartialEq>(
    operation: &str,
    answer: T,
    program: Result<T>,
) -> Result<T> {
    match program {
        Ok(program) if answer == program => Ok(program),
        Ok(program) => fail(format!(
            "{operation} backend mismatch: program={program:?}, gix={answer:?}"
        )),
        Err(error) => fail(format!(
            "{operation} backend mismatch: program error={error}, gix={answer:?}"
        )),
    }
}

#[cfg(test)]
mod reader_tests {
    #[cfg(windows)]
    #[test]
    fn validates_verbatim_attributes_path() {
        use super::*;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("attributes-verbatim-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        assert!(root.to_string_lossy().starts_with(r"\\?\"));
        std::fs::write(root.join("attrs"), "*.txt text\n").unwrap();
        Git::validate_attributes_path(&root.join("attrs")).unwrap();
        Git::validate_attributes_path(&root.join("missing/attrs")).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn check_checkout_accepts_verbatim_repository_path() {
        use super::*;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("checkout-verbatim-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        std::fs::write(
            repo.join(".git").join("info").join("attributes"),
            "*.txt text\n",
        )
        .unwrap();
        let tree = git.run(&["write-tree"]).unwrap();
        std::fs::create_dir_all(root.join("check")).unwrap();
        git.checkout_for_checks(tree.trim(), &root.join("check"))
            .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
    #[cfg(unix)]
    #[test]
    fn relative_attributes_preserve_literal_backslash() {
        use super::*;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!(
                "attributes-backslash-{:08x}",
                rand::random::<u32>()
            ));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.attributesFile", r"..\attrs"])
            .unwrap();
        let source = PathBuf::from(git.attributes_file().unwrap());
        let repo_absolute = std::fs::canonicalize(&repo).unwrap();
        assert_eq!(source, repo_absolute.join(r"..\attrs"));
        assert!(source.starts_with(&repo_absolute));
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn tracked_attributes_follow_materialized_tree() {
        use super::*;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("tracked-attributes-{:08x}", rand::random::<u32>()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "core.autocrlf", "false"]).unwrap();
        std::fs::create_dir_all(repo.join("rules")).unwrap();
        git.run(&["config", "core.attributesFile", "rules/../attrs"])
            .unwrap();
        std::fs::write(repo.join("attrs"), "*.txt text eol=lf\n").unwrap();
        std::fs::write(repo.join("file.txt"), b"one\ntwo\n").unwrap();
        git.run(&["add", "attrs", "file.txt"]).unwrap();
        git.run(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "-qm",
            "base",
        ])
        .unwrap();
        std::fs::write(repo.join("attrs"), "*.txt text eol=crlf\n").unwrap();
        git.run(&["add", "attrs"]).unwrap();
        let tree = git.run(&["write-tree"]).unwrap();
        std::fs::write(repo.join("attrs"), "*.txt text eol=lf\n").unwrap();
        let snapshot = root.join("snapshot");
        std::fs::create_dir_all(&snapshot).unwrap();
        git.checkout_for_checks(tree.trim(), &snapshot).unwrap();
        assert_eq!(
            std::fs::read(snapshot.join("file.txt")).unwrap(),
            b"one\r\ntwo\r\n"
        );
        assert!(Git::new(&snapshot)
            .attributes_file()
            .unwrap()
            .ends_with("/attrs"));
        let export = root.join("export");
        git.export(tree.trim(), &export, &root).unwrap();
        assert_eq!(
            std::fs::read(export.join("file.txt")).unwrap(),
            b"one\r\ntwo\r\n"
        );
        git.run(&["update-index", "--force-remove", "attrs"])
            .unwrap();
        let deleted = git.run(&["write-tree"]).unwrap();
        let snapshot = root.join("snapshot-deleted");
        std::fs::create_dir_all(&snapshot).unwrap();
        git.checkout_for_checks(deleted.trim(), &snapshot).unwrap();
        assert_eq!(
            std::fs::read(snapshot.join("file.txt")).unwrap(),
            b"one\ntwo\n"
        );
        let export = root.join("deleted");
        git.export(deleted.trim(), &export, &root).unwrap();
        assert_eq!(
            std::fs::read(export.join("file.txt")).unwrap(),
            b"one\ntwo\n"
        );
        let _ = std::fs::remove_dir_all(root);
    }
    #[cfg(unix)]
    #[test]
    fn linked_attributes_sources_are_rejected() {
        use super::*;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("attributes-link-{:08x}", rand::random::<u32>()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("attrs"), "*.txt text eol=crlf\n").unwrap();
        std::fs::write(outside.join("attributes"), "*.txt text\n").unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("link")).unwrap();
        git.run(&["config", "--local", "core.attributesFile", "link/attrs"])
            .unwrap();
        assert!(git
            .validate_attributes_sources()
            .unwrap_err()
            .to_string()
            .contains("through link"));
        git.run(&["config", "--local", "--unset", "core.attributesFile"])
            .unwrap();
        std::fs::remove_dir_all(repo.join(".git/info")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(".git/info")).unwrap();
        assert!(git
            .validate_attributes_sources()
            .unwrap_err()
            .to_string()
            .contains("through link"));
        let _ = std::fs::remove_dir_all(root);
    }
    use super::*;

    #[test]
    fn candidate_ignores_default_user_attributes() {
        const CHILD: &str = "ZODCHI_DEFAULT_ATTRIBUTES_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("default-attributes-{:08x}", rand::random::<u32>()));
            let config = root.join("xdg/git");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("attributes"), "*.txt text\n").unwrap();
            std::fs::write(root.join("global"), "").unwrap();
            for backend in ["program", "gix", "both"] {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "git::reader_tests::candidate_ignores_default_user_attributes",
                    ])
                    .env(CHILD, root.join(backend))
                    .env("XDG_CONFIG_HOME", root.join("xdg"))
                    .env("GIT_CONFIG_GLOBAL", root.join("global"))
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("ZODCHI_GIT_BACKEND", backend)
                    .status()
                    .unwrap();
                assert!(status.success(), "backend {backend}");
            }
            let _ = std::fs::remove_dir_all(root);
            return;
        }
        let root = PathBuf::from(std::env::var_os(CHILD).unwrap());
        std::fs::create_dir_all(&root).unwrap();
        let git = Git::new(&root);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        std::fs::write(root.join("file.txt"), b"one\r\ntwo\r\n").unwrap();
        let tree = git
            .candidate_tree(parent.trim(), &["file.txt".into()], &[], &root)
            .unwrap();
        let bytes = git.show(&tree, "file.txt").unwrap().unwrap();
        assert_eq!(bytes, b"one\r\ntwo\r\n");
    }

    #[test]
    fn line_endings_follow_local_config() {
        const CHILD: &str = "ZODCHI_EOL_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("eol-home-{:08x}", rand::random::<u32>()));
            std::fs::create_dir_all(&home).unwrap();
            for backend in ["program", "gix", "both"] {
                let child_home = home.join(backend);
                std::fs::create_dir_all(&child_home).unwrap();
                let global = child_home.join("global");
                let attributes = child_home.join("global-attributes");
                std::fs::write(&attributes, "*.txt text eol=crlf\n").unwrap();
                std::fs::write(
                    &global,
                    format!(
                        "[core]\n autocrlf = true\n eol = crlf\n attributesFile = {}\n",
                        attributes.display().to_string().replace('\\', "/")
                    ),
                )
                .unwrap();
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "git::reader_tests::line_endings_follow_local_config",
                        "--nocapture",
                    ])
                    .env(CHILD, &child_home)
                    .env("GIT_CONFIG_GLOBAL", &global)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("ZODCHI_GIT_BACKEND", backend)
                    .status()
                    .unwrap();
                assert!(status.success(), "backend {backend}");
            }
            let _ = std::fs::remove_dir_all(home);
            return;
        }
        let root = PathBuf::from(std::env::var_os(CHILD).unwrap());
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let git = Git::new(&source);
        git.run(&["init", "-q"]).unwrap();
        std::fs::write(source.join("file.txt"), b"one\ntwo\n").unwrap();
        std::fs::write(source.join("tree.dat"), b"one\ntwo\n").unwrap();
        std::fs::write(source.join(".gitattributes"), "*.dat text eol=crlf\n").unwrap();
        git.run(&[
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.attributesFile=/dev/null",
            "add",
            "file.txt",
            "tree.dat",
            ".gitattributes",
        ])
        .unwrap();
        let tree = git.run(&["write-tree"]).unwrap();
        assert_eq!(
            git.line_endings().unwrap(),
            ("false".into(), "native".into())
        );
        for (label, expected) in [
            ("default", &b"one\ntwo\n"[..]),
            ("include", &b"one\r\ntwo\r\n"[..]),
            ("bare", &b"one\r\ntwo\r\n"[..]),
            ("empty", &b"one\ntwo\n"[..]),
            ("local", &b"one\r\ntwo\r\n"[..]),
            ("relative-attributes", &b"one\r\ntwo\r\n"[..]),
            ("info-attributes", &b"one\ntwo\n"[..]),
        ] {
            match label {
                "include" => {
                    std::fs::write(
                        root.join("global"),
                        format!(
                            "[core]\n autocrlf = false\n attributesFile = {}\n",
                            root.join("global-attributes")
                                .display()
                                .to_string()
                                .replace('\\', "/")
                        ),
                    )
                    .unwrap();
                    std::fs::write(source.join("included-config"), "[core]\n autocrlf = true\n")
                        .unwrap();
                    git.run(&["config", "--local", "include.path", "../included-config"])
                        .unwrap();
                }
                "bare" => {
                    git.run(&["config", "--local", "--unset", "include.path"])
                        .unwrap();
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(source.join(".git/config"))
                        .unwrap()
                        .write_all(b"\n[core]\n autocrlf\n")
                        .unwrap();
                }
                "empty" => {
                    git.run(&["config", "--local", "core.autocrlf", ""])
                        .unwrap();
                }
                "local" => {
                    git.run(&["config", "--local", "core.autocrlf", "true"])
                        .unwrap();
                }
                "relative-attributes" => {
                    git.run(&["config", "--local", "core.autocrlf", "false"])
                        .unwrap();
                    std::fs::write(source.join("local-attributes"), "*.txt text eol=crlf\n")
                        .unwrap();
                    git.run(&[
                        "config",
                        "--local",
                        "core.attributesFile",
                        "local-attributes",
                    ])
                    .unwrap();
                }
                "info-attributes" => {
                    std::fs::write(source.join(".git/info/attributes"), "*.txt text eol=lf\n")
                        .unwrap();
                }
                _ => {}
            }
            let snapshot = root.join(format!("snapshot-{label}"));
            std::fs::create_dir_all(&snapshot).unwrap();
            git.checkout_for_checks(tree.trim(), &snapshot).unwrap();
            assert_eq!(std::fs::read(snapshot.join("file.txt")).unwrap(), expected);
            assert_eq!(
                std::fs::read(snapshot.join("tree.dat")).unwrap(),
                b"one\r\ntwo\r\n"
            );
            let export = root.join(format!("export-{label}"));
            git.export(tree.trim(), &export, &root).unwrap();
            assert_eq!(std::fs::read(export.join("file.txt")).unwrap(), expected);
            assert_eq!(
                std::fs::read(export.join("tree.dat")).unwrap(),
                b"one\r\ntwo\r\n"
            );
            let selected = root.join(format!("selected-{label}"));
            git.export_paths(tree.trim(), &selected, &root, Some(&["tree.dat".into()]))
                .unwrap();
            assert_eq!(
                std::fs::read(selected.join("tree.dat")).unwrap(),
                b"one\r\ntwo\r\n"
            );
        }
        // An indexed symlink must never make Git read the target as attributes.
        git.run(&["config", "--local", "--unset", "core.attributesFile"])
            .unwrap();
        std::fs::remove_file(source.join(".git/info/attributes")).unwrap();
        let outside = root.join("outside-attributes");
        std::fs::write(&outside, "*.txt text eol=crlf\n").unwrap();
        let target = outside.to_string_lossy().replace('\\', "/");
        let blob = git
            .run_env(
                &["hash-object", "-w", "--stdin"],
                &[],
                Some(target.as_bytes()),
            )
            .unwrap();
        git.run(&[
            "update-index",
            "--add",
            "--cacheinfo",
            "120000",
            blob.trim(),
            ".gitattributes",
        ])
        .unwrap();
        let linked_tree = git.run(&["write-tree"]).unwrap();
        let snapshot = root.join("snapshot-symlink");
        std::fs::create_dir_all(&snapshot).unwrap();
        git.checkout_for_checks(linked_tree.trim(), &snapshot)
            .unwrap();
        assert_eq!(
            std::fs::read(snapshot.join("file.txt")).unwrap(),
            b"one\ntwo\n"
        );
        let export = root.join("export-symlink");
        git.export(linked_tree.trim(), &export, &root).unwrap();
        assert_eq!(
            std::fs::read(export.join("file.txt")).unwrap(),
            b"one\ntwo\n"
        );
        #[cfg(unix)]
        {
            git.run(&["read-tree", tree.trim()]).unwrap();
            std::fs::remove_file(source.join(".gitattributes")).unwrap();
            std::os::unix::fs::symlink(&outside, source.join(".gitattributes")).unwrap();
            std::fs::write(source.join("file.txt"), b"one\r\ntwo\r\n").unwrap();
            std::fs::write(&outside, "*.txt text\n").unwrap();
            let candidate = git
                .candidate_tree(tree.trim(), &["file.txt".into()], &[], &root)
                .unwrap();
            let blob = git
                .run(&["rev-parse", &format!("{}:file.txt", candidate.trim())])
                .unwrap();
            assert_eq!(
                git.run(&["cat-file", "-p", blob.trim()])
                    .unwrap()
                    .as_bytes(),
                b"one\r\ntwo\r\n"
            );
        }
    }

    #[test]
    fn folded_line_endings_match_separate_reads() {
        let dir = std::env::temp_dir().join(format!("zodchi-eol-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        let config = dir.join(".git/config");
        let original = std::fs::read(&config).unwrap();
        std::fs::write(dir.join(".git/included"), "[core]\n eol = crlf\n").unwrap();
        for (extra, ordinary) in [
            ("", true),
            ("[core]\n autocrlf = true", true),
            ("[core]\n autocrlf = input\n eol = lf", true),
            ("[include]\n path = included", true),
            ("[core]\n autocrlf = true\n autocrlf = false", false),
            ("[core]\n autocrlf", false),
            ("[core]\n autocrlf =", false),
            ("[core]\n autocrlf = invalid", false),
            ("[broken", false),
        ] {
            let mut bytes = original.clone();
            bytes.extend_from_slice(format!("\n{extra}\n").as_bytes());
            std::fs::write(&config, bytes).unwrap();
            assert_eq!(git.ordinary_line_endings().is_some(), ordinary, "{extra}");
            let answer = |folded| git.line_endings_using(folded).map_err(|e| e.to_string());
            assert_eq!(answer(true), answer(false), "{extra}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn group_two_program_oracle_baseline() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-group-two-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q", "--object-format=sha1"]).unwrap();
        let top = git
            .run_env(&["rev-parse", "--show-toplevel"], &[], None)
            .unwrap();
        assert_eq!(
            std::fs::canonicalize(top.trim()).unwrap(),
            std::fs::canonicalize(&dir).unwrap()
        );
        for selected in [Backend::Both, Backend::Gix] {
            assert_eq!(
                git.location_with_backend(&["rev-parse", "--show-toplevel"], selected)
                    .unwrap(),
                top
            );
        }
        assert_eq!(
            git.run_env(&["rev-parse", "--show-object-format"], &[], None)
                .unwrap(),
            "sha1\n"
        );
        assert_eq!(
            git.object_format_with_backend(Backend::Both).unwrap(),
            "sha1\n"
        );
        assert_eq!(
            git.object_format_with_backend(Backend::Gix).unwrap(),
            "sha1\n"
        );
        let objects = git
            .run_env(
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ],
                &[],
                None,
            )
            .unwrap();
        if Path::new(objects.trim()).is_absolute() {
            assert_eq!(
                std::fs::canonicalize(objects.trim()).unwrap(),
                std::fs::canonicalize(dir.join(".git/objects")).unwrap()
            );
        }
        for selected in [Backend::Both, Backend::Gix] {
            assert_eq!(
                git.location_with_backend(
                    &[
                        "rev-parse",
                        "--path-format=absolute",
                        "--git-path",
                        "objects"
                    ],
                    selected
                )
                .unwrap(),
                objects
            );
        }
        git.run(&["config", "user.name", "Local Oracle"]).unwrap();
        assert_eq!(
            git.run_env(&["config", "--get", "user.name"], &[], None)
                .unwrap(),
            "Local Oracle\n"
        );
        assert!(git
            .run_env(&["config", "--get", "zodchiOracle.missing"], &[], None)
            .is_err());
        for selected in [Backend::Program, Backend::Gix, Backend::Both] {
            assert!(!git.is_fork_with_backend(selected).unwrap());
        }
        git.run(&["config", "remote.upstream.skipDefaultUpdate", "true"])
            .unwrap();
        for selected in [Backend::Program, Backend::Gix, Backend::Both] {
            assert!(git.is_fork_with_backend(selected).unwrap());
        }
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn group_two_unix_location_fast_path_oracle() {
        const CHILD: &str = "ZODCHI_LOCATION_ORACLE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("gix-oracle-home-{:08x}", rand::random::<u32>()));
            std::fs::create_dir_all(&home).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args([
                "--exact",
                "git::reader_tests::group_two_unix_location_fast_path_oracle",
                "--nocapture",
            ]);
            for (key, _) in std::env::vars_os() {
                if key
                    .to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
                {
                    child.env_remove(key);
                }
            }
            let status = child
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .env(CHILD, "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(home);
            assert!(status.success());
            return;
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-location-oracle-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let git = Git::new(&dir);
        git.run_env(&["init", "-q", "--object-format=sha1"], &[], None)
            .unwrap();
        let top = ["rev-parse", "--show-toplevel"];
        let objects = [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ];
        for args in [&top[..], &objects[..]] {
            let oracle = git.run_env(args, &[], None).unwrap();
            if args == top || oracle == format!("{}\n", dir.join(".git/objects").display()) {
                assert_eq!(git.location_fast(args).as_deref(), Some(oracle.as_str()));
            } else {
                assert!(git.location_fast(args).is_none());
            }
            for backend in [Backend::Gix, Backend::Both] {
                assert_eq!(git.location_with_backend(args, backend).unwrap(), oracle);
            }
        }
        let trailing = Git::new(&PathBuf::from(format!("{}/", dir.display())));
        assert!(trailing.location_fast(&top).is_none());
        for backend in [Backend::Gix, Backend::Both] {
            assert_eq!(
                trailing.location_with_backend(&top, backend).unwrap(),
                trailing.run_env(&top, &[], None).unwrap()
            );
        }
        let relocated = dir.join("relocated-objects");
        std::fs::rename(dir.join(".git/objects"), &relocated).unwrap();
        std::os::unix::fs::symlink(&relocated, dir.join(".git/objects")).unwrap();
        assert!(git.location_fast(&objects).is_none());
        let oracle = git.run_env(&objects, &[], None).unwrap();
        assert_eq!(
            git.location_with_backend(&objects, Backend::Gix).unwrap(),
            oracle
        );
        assert_eq!(
            git.location_with_backend(&objects, Backend::Both).unwrap(),
            oracle
        );
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn group_two_config_program_oracle_precedence_and_include() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-config-oracle-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        let global = dir.join("global-config");
        let included = dir.join("included-config");
        std::fs::write(
            &global,
            "[user]\n name = Global Oracle\n email = global-fixture\n",
        )
        .unwrap();
        std::fs::write(&included, "[core]\n eol = lf\n").unwrap();
        git.run(&["config", "user.name", "Local Oracle"]).unwrap();
        git.run(&["config", "include.path", included.to_str().unwrap()])
            .unwrap();
        let env = [
            ("GIT_CONFIG_GLOBAL", global.into_os_string()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ];
        let args = [
            "config",
            "--null",
            "--get-regexp",
            r"^(user\.(name|email)|core\.(autocrlf|eol))$",
        ];
        let output = git.run_env(&args, &env, None).unwrap();
        assert!(output.contains("user.name\nGlobal Oracle\0"));
        assert!(output.contains("user.name\nLocal Oracle\0"));
        assert!(
            output.find("user.name\nGlobal Oracle\0") < output.find("user.name\nLocal Oracle\0")
        );
        assert!(output.contains("user.email\nglobal-fixture\0"));
        assert!(output.contains("core.eol\nlf\0"));
        assert!(!output.contains("core.autocrlf"));
        // `--get` returns only the last value, including repeated values in
        // the same source; a missing value is an error, not an empty string.
        git.run(&["config", "--add", "user.name", "Last Local Oracle"])
            .unwrap();
        assert_eq!(
            git.run_env(&["config", "--get", "user.name"], &env, None)
                .unwrap(),
            "Last Local Oracle\n"
        );
        assert_eq!(
            git.run_env(&["config", "--get", "user.email"], &env, None)
                .unwrap(),
            "global-fixture\n"
        );
        assert_eq!(
            git.run_env(&["config", "--get", "core.eol"], &env, None)
                .unwrap(),
            "lf\n"
        );
        assert!(git
            .run_env(&["config", "--get", "core.autocrlf"], &env, None)
            .is_err());
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn group_two_fork_oracle_legacy_remote() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-legacy-remote-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        let remotes = dir.join(".git/remotes");
        std::fs::create_dir_all(&remotes).unwrap();
        std::fs::write(
            remotes.join("upstream"),
            "URL: https://example.invalid/repo\n",
        )
        .unwrap();
        // A legacy remotes file can be used by fetch, but `git remote` does
        // not enumerate it. The fork marker follows the latter operation.
        for selected in [Backend::Program, Backend::Gix, Backend::Both] {
            assert!(!git.is_fork_with_backend(selected).unwrap());
        }
        std::fs::remove_file(remotes.join("upstream")).unwrap();
        for selected in [Backend::Program, Backend::Gix, Backend::Both] {
            assert!(!git.is_fork_with_backend(selected).unwrap());
        }
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn group_two_object_format_empty_git_directory_uses_program() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-empty-git-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let outer = Git::new(&dir);
        outer
            .run_env(&["init", "-q", "--object-format=sha1"], &[], None)
            .unwrap();
        let inner = dir.join("inner");
        std::fs::create_dir_all(inner.join(".git")).unwrap();
        let discovered = gix::discover(&inner).unwrap();
        assert_eq!(
            std::fs::canonicalize(discovered.workdir().unwrap()).unwrap(),
            dir
        );
        assert_ne!(discovered.git_dir(), inner.join(".git"));
        let git = Git::new(&inner);
        let oracle = git.run_env(&["rev-parse", "--show-object-format"], &[], None);
        for selected in [Backend::Gix, Backend::Both] {
            let actual = git.object_format_with_backend(selected);
            match &oracle {
                Ok(expected) => assert_eq!(actual.unwrap(), *expected),
                Err(_) => assert!(actual.is_err()),
            }
        }
        drop(discovered);
        drop(git);
        drop(outer);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn group_two_object_format_falls_back_for_git_files() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!(
                "gix-group-two-layouts-{:08x}",
                rand::random::<u32>()
            ));
        let main = dir.join("main");
        let linked = dir.join("linked");
        let separate = dir.join("separate");
        let gitdir = dir.join("separate-git");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&separate).unwrap();
        let git = Git::new(&main);
        git.run(&["init", "-q"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Oracle",
            "-c",
            "user.email=oracle-fixture",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "fixture",
        ])
        .unwrap();
        git.run(&["worktree", "add", "--detach", linked.to_str().unwrap()])
            .unwrap();
        let separate_git = Git::new(&separate);
        separate_git
            .run(&["init", "-q", "--separate-git-dir", gitdir.to_str().unwrap()])
            .unwrap();
        for path in [&linked, &separate] {
            assert!(path.join(".git").is_file());
            let repo = Git::new(path);
            for args in [
                &["rev-parse", "--show-toplevel"][..],
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ][..],
            ] {
                let oracle = repo.run_env(args, &[], None).unwrap();
                assert_eq!(
                    repo.location_with_backend(args, Backend::Both).unwrap(),
                    oracle
                );
                assert_eq!(
                    repo.location_with_backend(args, Backend::Gix).unwrap(),
                    oracle
                );
            }
            let oracle = repo
                .run_env(&["rev-parse", "--show-object-format"], &[], None)
                .unwrap();
            assert_eq!(
                repo.object_format_with_backend(Backend::Both).unwrap(),
                oracle
            );
            assert_eq!(
                repo.object_format_with_backend(Backend::Gix).unwrap(),
                oracle
            );
        }
        drop(git);
        drop(separate_git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn branch_oracle_unborn_born_and_detached() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-branch-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        for expected_some in [true, true, false] {
            let program = git.branch_program().unwrap();
            assert_eq!(program.is_some(), expected_some);
            let repo = gix::discover(&dir).unwrap();
            let direct = repo.head_name().unwrap().map(|n| {
                String::from_utf8_lossy(n.as_bstr().as_ref())
                    .trim()
                    .to_owned()
            });
            assert_eq!(direct, program);
            assert_eq!(git.branch_with_backend(Backend::Both).unwrap(), program);
            if expected_some && git.run(&["rev-parse", "--verify", "HEAD"]).is_err() {
                git.run(&[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@localhost",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "first",
                ])
                .unwrap();
            } else if expected_some {
                git.run(&["checkout", "--detach", "-q"]).unwrap();
            }
        }
        drop(git);
        // Git may create read-only loose objects on Windows; fixture is under the
        // ignored scratch directory if the platform cannot remove them here.
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn branch_oracle_indirect_and_unborn_symbolic_refs() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-indirect-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["symbolic-ref", "HEAD", "refs/heads/alias"])
            .unwrap();
        git.run(&["symbolic-ref", "refs/heads/alias", "refs/heads/target"])
            .unwrap();
        let direct = || {
            gix::discover(&dir)
                .unwrap()
                .head_name()
                .unwrap()
                .map(|name| {
                    String::from_utf8_lossy(name.as_bstr().as_ref())
                        .trim()
                        .to_owned()
                })
        };
        assert_eq!(direct(), git.branch_program().unwrap());
        assert_eq!(
            git.branch_with_backend(Backend::Both).unwrap(),
            git.branch_program().unwrap()
        );
        git.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "--allow-empty",
            "-qm",
            "first",
        ])
        .unwrap();
        assert_eq!(direct(), git.branch_program().unwrap());
        assert_eq!(
            git.branch_with_backend(Backend::Both).unwrap(),
            git.branch_program().unwrap()
        );
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn blob_hash_oracle_is_read_only() {
        const CHILD: &str = "ZODCHI_BLOB_ORACLE_DIR";
        let Some(dir) = std::env::var_os(CHILD) else {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("gix-blob-{:08x}", rand::random::<u32>()));
            let mut child = Command::new(std::env::current_exe().unwrap());
            for (key, _) in std::env::vars_os() {
                if key
                    .to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
                {
                    child.env_remove(key);
                }
            }
            let status = child
                .args([
                    "--exact",
                    "git::reader_tests::blob_hash_oracle_is_read_only",
                ])
                .env(CHILD, &dir)
                .env("GIT_CONFIG_GLOBAL", dir.join("missing-global"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Blob Oracle")
                .env("GIT_COMMITTER_NAME", "Blob Oracle")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        };
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q", "--object-format=sha1"]).unwrap();
        for bytes in [&b""[..], &b"line\r\nline\n"[..], &b"\0\xff\x80binary"[..]] {
            let expected = git.blob_of_program(bytes).unwrap();
            let direct =
                gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, bytes)
                    .unwrap()
                    .to_string();
            assert_eq!(direct, expected);
            assert_eq!(git.blob_of_local(bytes).unwrap(), expected);
            assert_eq!(
                git.blob_of_with_backend(bytes, Backend::Program).unwrap(),
                expected
            );
            assert_eq!(
                git.blob_of_with_backend(bytes, Backend::Both).unwrap(),
                expected
            );
            assert!(!dir
                .join(".git/objects")
                .join(&expected[..2])
                .join(&expected[2..])
                .exists());
        }
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replacement_probe_oracle_empty_and_populated() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-replace-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        assert!(git.no_replacements(Backend::Both));
        std::fs::write(dir.join("first"), b"first").unwrap();
        git.run(&["add", "--", "first"]).unwrap();
        let first = git.run(&["write-tree"]).unwrap();
        git.run(&["rm", "-q", "-f", "--", "first"]).unwrap();
        std::fs::write(dir.join("second"), b"second").unwrap();
        git.run(&["add", "--", "second"]).unwrap();
        let second = git.run(&["write-tree"]).unwrap();
        git.run(&["rm", "-q", "-f", "--", "second"]).unwrap();
        std::fs::write(dir.join("third"), b"third").unwrap();
        git.run(&["add", "--", "third"]).unwrap();
        let third = git.run(&["write-tree"]).unwrap();
        assert_eq!(
            git.changes_program(first.trim(), second.trim()).unwrap(),
            vec![("D".into(), "first".into()), ("A".into(), "second".into())]
        );
        git.run(&["replace", first.trim(), third.trim()]).unwrap();
        assert!(!git.no_replacements(Backend::Both));
        assert_eq!(git.changes_gix(first.trim(), second.trim()), None);
        let expected = vec![("A".into(), "second".into()), ("D".into(), "third".into())];
        assert_eq!(
            git.changes_program(first.trim(), second.trim()).unwrap(),
            expected
        );
        assert_eq!(
            git.changes_with_backend(first.trim(), second.trim(), Backend::Both)
                .unwrap(),
            expected
        );
        assert_eq!(
            git.branch_with_backend(Backend::Both).unwrap(),
            git.branch_program().unwrap()
        );
        assert_eq!(
            git.blob_of_with_backend(b"replacement\r\n\0", Backend::Both)
                .unwrap(),
            git.blob_of_program(b"replacement\r\n\0").unwrap()
        );
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changes_ambiguous_object_path_falls_back() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-ambiguous-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        let tree = git.run(&["write-tree"]).unwrap();
        let tree = tree.trim();
        std::fs::write(dir.join(tree), b"ambiguous").unwrap();
        assert_eq!(git.changes_gix(tree, tree), None);
        assert!(git.changes_program(tree, tree).is_err());
        assert!(git.changes_with_backend(tree, tree, Backend::Both).is_err());
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn oracle_reports_program_error_and_gix_answer() {
        let error =
            compare_backend("test", 42, Err(GatewayError("spawn failed".into()))).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("spawn failed"));
        assert!(message.contains("42"));
    }

    #[test]
    fn sha256_blob_falls_back_to_program() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-sha256-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        // Older Git versions need not support creating SHA-256 repositories.
        if git.run(&["init", "-q", "--object-format=sha256"]).is_ok() {
            let format = git
                .run_env(&["rev-parse", "--show-object-format"], &[], None)
                .unwrap();
            assert_eq!(
                git.object_format_with_backend(Backend::Both).unwrap(),
                format
            );
            assert_eq!(
                git.object_format_with_backend(Backend::Gix).unwrap(),
                format
            );
            let bytes = b"sha256\r\n\0\xff";
            let expected = git.blob_of_program(bytes).unwrap();
            assert_eq!(expected.len(), 64);
            assert_eq!(
                git.blob_of_with_backend(bytes, Backend::Both).unwrap(),
                expected
            );
            assert_eq!(
                git.blob_of_with_backend(bytes, Backend::Gix).unwrap(),
                expected
            );
        }
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn alternate_store_branch_and_blob_oracle() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-alternate-{:08x}", rand::random::<u32>()));
        let source = dir.join("source");
        let clone = dir.join("clone");
        std::fs::create_dir_all(&source).unwrap();
        let original = Git::new(&source);
        original.run(&["init", "-q"]).unwrap();
        original
            .run(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit",
                "--allow-empty",
                "-qm",
                "first",
            ])
            .unwrap();
        std::fs::create_dir_all(&clone).unwrap();
        let git = Git::new(&clone);
        git.run(&["init", "-q"]).unwrap();
        let objects = std::fs::canonicalize(source.join(".git/objects")).unwrap();
        let objects = objects.to_string_lossy();
        let objects = objects.strip_prefix(r"\\?\").unwrap_or(&objects);
        std::fs::write(
            clone.join(".git/objects/info/alternates"),
            format!("{objects}\n"),
        )
        .unwrap();
        let head = original.run(&["rev-parse", "HEAD"]).unwrap();
        let tree = original.run(&["rev-parse", "HEAD^{tree}"]).unwrap();
        git.run(&["update-ref", "refs/heads/alternate", head.trim()])
            .unwrap();
        git.run(&["symbolic-ref", "HEAD", "refs/heads/alternate"])
            .unwrap();
        assert_eq!(
            git.branch_with_backend(Backend::Both).unwrap(),
            git.branch_program().unwrap()
        );
        for bytes in [&b"alternate\r\n"[..], &b"\0\xff"[..]] {
            assert_eq!(
                git.blob_of_with_backend(bytes, Backend::Both).unwrap(),
                git.blob_of_program(bytes).unwrap()
            );
        }
        assert!(git.no_replacements(Backend::Both));
        assert_eq!(git.changes_gix(tree.trim(), tree.trim()), None);
        assert_eq!(
            git.changes_with_backend(tree.trim(), tree.trim(), Backend::Both)
                .unwrap(),
            Vec::new()
        );
        drop(git);
        drop(original);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changes_oracle_rename_mode_and_delete() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("gix-changes-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        for name in ["delete", "mode", "rename"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        git.run(&["add", "--", "."]).unwrap();
        let before = git.run(&["write-tree"]).unwrap();
        git.run(&["rm", "-q", "-f", "--", "delete"]).unwrap();
        git.run(&["mv", "--", "rename", "renamed"]).unwrap();
        git.run(&["update-index", "--chmod=+x", "--", "mode"])
            .unwrap();
        let after = git.run(&["write-tree"]).unwrap();
        let expected = vec![
            ("D".into(), "delete".into()),
            ("M".into(), "mode".into()),
            ("D".into(), "rename".into()),
            ("A".into(), "renamed".into()),
        ];
        if !std::env::vars_os().any(|(key, _)| {
            key.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
        }) {
            assert_eq!(
                git.changes_gix(before.trim(), after.trim()),
                Some(expected.clone())
            );
        }
        assert_eq!(
            git.changes_with_backend(before.trim(), after.trim(), Backend::Both)
                .unwrap(),
            expected
        );
        assert_eq!(
            git.changes_with_backend(before.trim(), before.trim(), Backend::Both)
                .unwrap(),
            Vec::new()
        );
        drop(git);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `cat-file --batch-command` exists since Git 2.36; older git keeps the one-shot calls, so these tests skip.
    fn batch_command_supported() -> bool {
        let supported = git_command()
            .args(["cat-file", "--batch-command"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !supported {
            eprintln!("skipping: this git has no cat-file --batch-command");
        }
        supported
    }

    #[test]
    fn reader_matches_git_and_sees_moved_refs() {
        if !batch_command_supported() {
            return;
        }
        let dir =
            std::env::temp_dir().join(format!("zodchi-git-reader-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "--allow-empty",
            "-qm",
            "first",
        ])
        .unwrap();
        let first = git.rev("HEAD").unwrap();
        #[cfg(any(windows, target_os = "linux"))]
        let reader_pid = match &*git.reader.lock().unwrap() {
            ReaderState::Running(reader) => reader.child.id(),
            _ => panic!("first revision was not answered by a running reader"),
        };
        git.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "--allow-empty",
            "-qm",
            "second",
        ])
        .unwrap();
        let second = git.rev("HEAD").unwrap();
        #[cfg(any(windows, target_os = "linux"))]
        assert!(
            matches!(&*git.reader.lock().unwrap(), ReaderState::Running(reader) if reader.child.id() == reader_pid)
        );
        assert_ne!(first, second);
        git.run(&["branch", "reader-branch"]).unwrap();
        let tree = format!("{second}^{{tree}}");
        let parent = format!("{second}^1");
        for name in [
            second.as_str(),
            "reader-branch",
            "HEAD",
            tree.as_str(),
            parent.as_str(),
            "missing-name",
            "-missing",
        ] {
            let expected = git.run(&["rev-parse", "--verify", "--quiet", "--end-of-options", name]);
            let expected = expected
                .map(|s| s.trim().to_owned())
                .map_err(|e| e.to_string());
            assert_eq!(git.rev(name).map_err(|e| e.to_string()), expected, "{name}");
        }
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reader_files_modes_and_dead_child() {
        if !batch_command_supported() {
            return;
        }
        let dir =
            std::env::temp_dir().join(format!("zodchi-git-files-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        std::fs::write(dir.join("plain"), b"plain bytes\n").unwrap();
        std::fs::write(dir.join("executable"), b"executable bytes\n").unwrap();
        git.run(&["add", "plain", "executable"]).unwrap();
        git.run(&["update-index", "--chmod=+x", "executable"])
            .unwrap();
        git.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "-qm",
            "files",
        ])
        .unwrap();
        let expected_error = git
            .run(&["ls-tree", "-z", "", "--", "plain"])
            .unwrap_err()
            .to_string();
        assert_eq!(
            git.entry_at("", "plain").unwrap_err().to_string(),
            expected_error
        );
        assert_eq!(
            git.exists_at("", "plain").unwrap_err().to_string(),
            expected_error
        );
        assert_eq!(
            git.show("", "plain").unwrap_err().to_string(),
            expected_error
        );
        for (path, expected) in [
            ("plain", Some("100644")),
            ("executable", Some("100755")),
            ("absent", None),
        ] {
            assert_eq!(
                git.entry_at("HEAD", path).unwrap().map(|e| e.0),
                expected.map(str::to_owned)
            );
        }
        assert_eq!(
            git.show("HEAD", "plain").unwrap(),
            Some(b"plain bytes\n".to_vec())
        );
        assert_eq!(git.show("HEAD", "absent").unwrap(), None);
        #[cfg(any(windows, target_os = "linux"))]
        {
            assert!(git.batch("HEAD:plain", false).is_some());
            assert!(git.batch("HEAD:missing file", false).is_none());
            assert!(matches!(
                &*git.reader.lock().unwrap(),
                ReaderState::Running(_)
            ));
        }
        let before = git.rev(":plain").unwrap();
        std::fs::write(dir.join("plain"), b"updated\n").unwrap();
        git.run(&["add", "plain"]).unwrap();
        assert_ne!(before, git.rev(":plain").unwrap());
        #[cfg(any(windows, target_os = "linux"))]
        {
            let mut state = git.reader.lock().unwrap();
            let ReaderState::Running(reader) = &mut *state else {
                panic!("reader must be running before it is killed")
            };
            reader.child.kill().unwrap();
            reader.child.wait().unwrap();
        }
        assert_eq!(
            git.rev("HEAD").unwrap(),
            git.run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                "HEAD"
            ])
            .unwrap()
            .trim()
        );
        #[cfg(any(windows, target_os = "linux"))]
        assert!(matches!(*git.reader.lock().unwrap(), ReaderState::Failed));
        assert_eq!(
            git.rev("HEAD").unwrap(),
            git.run(&["rev-parse", "HEAD"]).unwrap().trim()
        );
        #[cfg(any(windows, target_os = "linux"))]
        assert!(git.batch("HEAD", false).is_none());
        #[cfg(any(windows, target_os = "linux"))]
        assert!(matches!(*git.reader.lock().unwrap(), ReaderState::Failed));
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn entry_at_treeish_with_colon_matches_ls_tree() {
        let dir =
            std::env::temp_dir().join(format!("zodchi-git-treeish-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        let nested = git
            .run_env(&["hash-object", "-w", "--stdin"], &[], Some(b"nested"))
            .unwrap();
        let root = git
            .run_env(&["hash-object", "-w", "--stdin"], &[], Some(b"root"))
            .unwrap();
        let subtree = git
            .run_env(
                &["mktree"],
                &[],
                Some(format!("100644 blob {}\tfile\n", nested.trim()).as_bytes()),
            )
            .unwrap();
        let tree = git
            .run_env(
                &["mktree"],
                &[],
                Some(
                    format!(
                        "040000 tree {}\tdir\n100644 blob {}\tdir:file\n",
                        subtree.trim(),
                        root.trim()
                    )
                    .as_bytes(),
                ),
            )
            .unwrap();
        let treeish = format!("{}:dir", tree.trim());
        assert_eq!(
            git.entry_at(&treeish, "file").unwrap(),
            Some(("100644".into(), "blob".into(), nested.trim().into()))
        );
        assert_eq!(
            git.show(&treeish, "file").unwrap(),
            Some(b"nested".to_vec())
        );
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reader_sees_blob_replacement_changes() {
        let dir =
            std::env::temp_dir().join(format!("zodchi-git-replace-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        std::fs::write(dir.join("file"), b"original").unwrap();
        git.run(&["add", "file"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "-qm",
            "file",
        ])
        .unwrap();
        let original = git.rev("HEAD:file").unwrap();
        let replacement = git
            .run_env(&["hash-object", "-w", "--stdin"], &[], Some(b"replacement"))
            .unwrap();
        assert_eq!(
            git.show("HEAD", "file").unwrap(),
            Some(b"original".to_vec())
        );
        git.run(&["replace", &original, replacement.trim()])
            .unwrap();
        drop(git);
        let git = Git::new(&dir);
        assert_eq!(
            git.show("HEAD", "file").unwrap(),
            Some(b"replacement".to_vec())
        );
        assert!(matches!(*git.reader.lock().unwrap(), ReaderState::Failed));
        git.run(&["replace", "-d", &original]).unwrap();
        assert_eq!(
            git.show("HEAD", "file").unwrap(),
            Some(b"original".to_vec())
        );
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn entry_at_sees_tree_replacement_changes() {
        let dir = std::env::temp_dir().join(format!(
            "zodchi-git-replace-tree-{:08x}",
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        std::fs::write(dir.join("file"), b"original").unwrap();
        git.run(&["add", "file"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "-qm",
            "file",
        ])
        .unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let blob = git
            .run_env(&["hash-object", "-w", "--stdin"], &[], Some(b"changed"))
            .unwrap();
        let replacement = git
            .run_env(
                &["mktree"],
                &[],
                Some(format!("100755 blob {}\tfile\n", blob.trim()).as_bytes()),
            )
            .unwrap();
        assert_eq!(git.entry_at("HEAD", "file").unwrap().unwrap().0, "100644");
        git.run(&["replace", &tree, replacement.trim()]).unwrap();
        drop(git);
        let git = Git::new(&dir);
        assert_eq!(git.entry_at("HEAD", "file").unwrap().unwrap().0, "100755");
        assert_eq!(git.show("HEAD", "file").unwrap(), Some(b"changed".to_vec()));
        git.run(&["replace", "-d", &tree]).unwrap();
        assert_eq!(git.entry_at("HEAD", "file").unwrap().unwrap().0, "100644");
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Suspend the reader with a request pending, then forcibly terminate its owner.
    #[cfg(windows)]
    #[test]
    fn reader_dies_with_forced_parent_exit() {
        if !batch_command_supported() {
            return;
        }
        use std::os::windows::io::AsRawHandle;
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtSuspendProcess(process: *mut std::ffi::c_void) -> i32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
            fn WaitForSingleObject(handle: *mut std::ffi::c_void, millis: u32) -> u32;
        }
        if let Some(dir) = std::env::var_os("ZODCHI_READER_EXIT_TEST") {
            let dir = PathBuf::from(dir);
            let git = Git::new(&dir);
            git.rev("HEAD").unwrap();
            let mut state = git.reader.lock().unwrap();
            let ReaderState::Running(reader) = &mut *state else {
                panic!("reader did not start")
            };
            assert_eq!(
                unsafe { NtSuspendProcess(reader.child.as_raw_handle() as *mut _) },
                0
            );
            writeln!(reader.input, "info HEAD").unwrap();
            reader.input.flush().unwrap();
            std::fs::write(dir.join("reader-pid"), reader.child.id().to_string()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(30));
            panic!("parent was not terminated");
        }
        let dir =
            std::env::temp_dir().join(format!("zodchi-reader-exit-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "--allow-empty",
            "-qm",
            "first",
        ])
        .unwrap();
        let mut owner = command_without_window(std::env::current_exe().unwrap());
        let mut owner = owner
            .args([
                "--exact",
                "git::reader_tests::reader_dies_with_forced_parent_exit",
                "--nocapture",
            ])
            .env("ZODCHI_READER_EXIT_TEST", &dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let pid = loop {
            if let Ok(pid) = std::fs::read_to_string(dir.join("reader-pid")) {
                break pid.parse::<u32>().unwrap();
            }
            assert!(
                owner.try_wait().unwrap().is_none(),
                "owner exited before reader was ready"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "reader did not become ready"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let handle = unsafe { OpenProcess(0x00100000, 0, pid) }; // SYNCHRONIZE
        assert!(!handle.is_null());
        owner.kill().unwrap();
        owner.wait().unwrap();
        let result = unsafe { WaitForSingleObject(handle, 5000) };
        unsafe {
            CloseHandle(handle);
        }
        assert_eq!(result, 0, "reader survived forced parent exit");
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reader_sees_commit_replacement_changes() {
        let dir = std::env::temp_dir().join(format!(
            "zodchi-git-replace-commit-{:08x}",
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let git = Git::new(&dir);
        git.run(&["init", "-q"]).unwrap();
        for message in ["first", "second", "third"] {
            git.run(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit",
                "--allow-empty",
                "-qm",
                message,
            ])
            .unwrap();
        }
        let head = git.rev("HEAD").unwrap();
        let first = git.rev("HEAD~2").unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let replacement = git
            .run(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit-tree",
                &tree,
                "-p",
                &first,
                "-m",
                "replacement",
            ])
            .unwrap();
        let old_parent = git.rev("HEAD^1").unwrap();
        git.run(&["replace", &head, replacement.trim()]).unwrap();
        drop(git);
        let git = Git::new(&dir);
        assert_ne!(old_parent, first);
        assert_eq!(git.rev("HEAD^1").unwrap(), first);
        git.run(&["replace", "-d", &head]).unwrap();
        assert_eq!(git.rev("HEAD^1").unwrap(), old_parent);
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

pub struct Git {
    pub root: PathBuf,
    reader: Mutex<ReaderState>,
}

enum ReaderState {
    New,
    Failed,
    Running(Batch),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Program,
    Gix,
    Both,
}

fn reuse_settings() -> bool {
    std::env::var("ZODCHI_GIT_CACHE").as_deref() != Ok("0")
}

fn backend() -> Backend {
    match std::env::var("ZODCHI_GIT_BACKEND").as_deref() {
        Ok("gix") => Backend::Gix,
        Ok("both") => Backend::Both,
        _ => Backend::Program,
    }
}

struct Batch {
    child: Child,
    #[cfg(windows)]
    _job: ReaderJob,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    root: PathBuf,
    preview: bool,
    modes: bool,
}

// The job handle is owned only by the engine. Windows closes it even on forced termination.
#[cfg(windows)]
struct ReaderJob(*mut std::ffi::c_void);
#[cfg(windows)]
unsafe impl Send for ReaderJob {}
#[cfg(windows)]
impl Drop for ReaderJob {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
#[cfg(windows)]
#[repr(C)]
struct BasicLimits {
    per_process_time: i64,
    per_job_time: i64,
    flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}
#[cfg(windows)]
#[repr(C)]
struct IoCounters {
    read_ops: u64,
    write_ops: u64,
    other_ops: u64,
    read_bytes: u64,
    write_bytes: u64,
    other_bytes: u64,
}
#[cfg(windows)]
#[repr(C)]
struct ExtendedLimits {
    basic: BasicLimits,
    io: IoCounters,
    process_memory: usize,
    job_memory: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(
        attributes: *mut std::ffi::c_void,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn SetInformationJobObject(
        job: *mut std::ffi::c_void,
        class: i32,
        info: *const std::ffi::c_void,
        len: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: *mut std::ffi::c_void, process: *mut std::ffi::c_void) -> i32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}
#[cfg(windows)]
impl ReaderJob {
    fn attach(child: &Child) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Self(handle);
            let mut limits: ExtendedLimits = std::mem::zeroed();
            limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if SetInformationJobObject(
                handle,
                9,
                &limits as *const _ as *const _,
                std::mem::size_of::<ExtendedLimits>() as u32,
            ) == 0
                || AssignProcessToJobObject(handle, child.as_raw_handle() as *mut _) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

thread_local! {
    static PREVIEW: Cell<bool> = const { Cell::new(false) };
}

impl Git {
    pub fn new(root: &Path) -> Git {
        Git {
            root: root.to_path_buf(),
            reader: Mutex::new(ReaderState::New),
        }
    }

    // None means the caller must use the original command, including for missing or ambiguous objects.
    #[track_caller]
    fn batch(&self, expression: &str, contents: bool) -> Option<(String, String, String, Vec<u8>)> {
        if expression.contains(['\n', '\r', '\0']) {
            return None;
        }
        let started = std::time::Instant::now();
        let mut state = self.reader.lock().ok()?;
        if matches!(&*state, ReaderState::Running(b) if b.root != self.root || b.preview != PREVIEW.get())
        {
            *state = ReaderState::New;
        }
        if matches!(*state, ReaderState::New) {
            // cat-file caches replacement refs. Check once at startup; refs added while
            // this reader is alive are intentionally outside this check's scope.
            if !self.no_replacements(backend()) {
                *state = ReaderState::Failed;
                return None;
            }
            static MODES: OnceLock<bool> = OnceLock::new();
            let modes = *MODES.get_or_init(|| {
                self.output(&["cat-file", "--batch-check=%(objectmode)"], &[], Some(b""))
                    .is_ok_and(|o| o.status.success())
            });
            let format = if modes {
                "--batch-command=%(objectname) %(objecttype) %(objectsize) %(objectmode)"
            } else {
                "--batch-command=%(objectname) %(objecttype) %(objectsize)"
            };
            let mut command = self.command(&[]);
            command
                .args(["cat-file", format])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::process::CommandExt;
                let parent = unsafe { libc::getpid() };
                unsafe {
                    command.pre_exec(move || {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if libc::getppid() != parent {
                            return Err(std::io::Error::other("reader parent exited"));
                        }
                        Ok(())
                    });
                }
            }
            // On platforms without an enforced parent lifetime, retain the one-shot behavior.
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                *state = ReaderState::Failed;
                return None;
            }
            let start = std::time::Instant::now();
            let child = command.spawn();
            trace(&["cat-file", format], start, std::panic::Location::caller());
            *state = match child {
                Ok(mut child) => {
                    #[cfg(windows)]
                    // Before assignment the idle child exits on stdin EOF if its parent dies.
                    let job = match ReaderJob::attach(&child) {
                        Ok(job) => job,
                        Err(_) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            *state = ReaderState::Failed;
                            return None;
                        }
                    };
                    match (child.stdin.take(), child.stdout.take()) {
                        (Some(input), Some(output)) => ReaderState::Running(Batch {
                            child,
                            #[cfg(windows)]
                            _job: job,
                            input,
                            output: BufReader::new(output),
                            root: self.root.clone(),
                            preview: PREVIEW.get(),
                            modes,
                        }),
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            ReaderState::Failed
                        }
                    }
                }
                Err(_) => ReaderState::Failed,
            };
        }
        let ReaderState::Running(reader) = &mut *state else {
            return None;
        };
        // An exited child must not be used even if inherited pipe handles remain open.
        if !matches!(reader.child.try_wait(), Ok(None)) {
            *state = ReaderState::Failed;
            return None;
        }
        let result = (|| -> std::io::Result<_> {
            writeln!(
                reader.input,
                "{} {expression}",
                if contents { "contents" } else { "info" }
            )?;
            reader.input.flush()?;
            let mut header = String::new();
            if reader.output.read_line(&mut header)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            let header = header
                .strip_suffix('\n')
                .ok_or(std::io::ErrorKind::InvalidData)?;
            if header == format!("{expression} missing") {
                return Ok(None);
            }
            let fields: Vec<_> = header.split(' ').collect();
            if fields.len() != if reader.modes { 4 } else { 3 }
                || !fields[0].bytes().all(|b| b.is_ascii_hexdigit())
                || !matches!(fields[1], "blob" | "tree" | "commit" | "tag")
            {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let size: usize = fields[2]
                .parse()
                .map_err(|_| std::io::ErrorKind::InvalidData)?;
            let mode = if reader.modes {
                fields[3].to_owned()
            } else {
                String::new()
            };
            let mut bytes = Vec::new();
            if contents {
                bytes.resize(size, 0);
                reader.output.read_exact(&mut bytes)?;
                let mut newline = [0];
                reader.output.read_exact(&mut newline)?;
                if newline != *b"\n" {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
            }
            Ok(Some((
                fields[0].to_owned(),
                fields[1].to_owned(),
                mode,
                bytes,
            )))
        })();
        match result {
            Ok(Some(answer)) => {
                trace_batch(expression, started, std::panic::Location::caller());
                Some(answer)
            }
            Ok(None) => {
                trace_batch(expression, started, std::panic::Location::caller());
                None
            }
            Err(_) => {
                *state = ReaderState::Failed;
                None
            }
        }
    }

    // A failure or a non-empty result always disables batching, just as the
    // program probe does. Restrict discovery until other layouts are audited.
    #[track_caller]
    fn no_replacements(&self, selected: Backend) -> bool {
        if selected != Backend::Program
            && self.root.join(".git").is_dir()
            && !std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
            })
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if let Ok(refs) = repo.references() {
                    if let Ok(mut iter) = refs.prefixed("refs/replace/") {
                        // A malformed ref is delegated to Git. A valid ref, or an
                        // empty iterator, has a directly comparable answer.
                        let gix_answer = match iter.next() {
                            None => Some(true),
                            Some(Ok(_)) => Some(false),
                            Some(Err(_)) => None,
                        };
                        if let Some(gix_answer) = gix_answer {
                            if selected == Backend::Gix {
                                return gix_answer;
                            }
                            let answer = self.no_replacements_program();
                            assert_eq!(answer, gix_answer, "replacement probe backend mismatch: program={answer:?}, gix={gix_answer:?}");
                            return answer;
                        }
                    }
                }
            }
        }
        self.no_replacements_program()
    }

    #[track_caller]
    fn no_replacements_program(&self) -> bool {
        self.output(
            &["for-each-ref", "--format=%(refname)", "refs/replace/"],
            &[],
            None,
        )
        .is_ok_and(|out| out.status.success() && out.stdout.is_empty())
    }

    /// Use read-only Git settings for the preview's synchronous gates, including commands issued by shared helpers.
    #[doc(hidden)]
    pub fn with_preview<T>(run: impl FnOnce() -> T) -> T {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                PREVIEW.set(self.0);
            }
        }
        let _restore = Restore(PREVIEW.replace(true));
        run()
    }

    fn command(&self, env: &[(&str, OsString)]) -> Command {
        let mut c = git_command();
        c.arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=false"]);
        // Every path the engine passes is a literal file path, never a pattern.
        c.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_LITERAL_PATHSPECS", "1");
        for key in [
            "GIT_INDEX_FILE",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
        ] {
            c.env_remove(key);
        }
        for (k, v) in env {
            c.env(k, v);
        }
        if PREVIEW.get() {
            // Status can otherwise refresh the user's index, and Git can fetch missing objects in partial clones.
            // Use a direct scan instead of starting or calling the repository's filesystem monitor.
            c.env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_NO_LAZY_FETCH", "1")
                .args(["-c", "core.fsmonitor=false"]);
        }
        c
    }

    /// Runs git and returns its output, whatever the exit code.
    #[track_caller]
    pub fn output(
        &self,
        args: &[&str],
        env: &[(&str, OsString)],
        stdin: Option<&[u8]>,
    ) -> Result<Output> {
        let started = std::time::Instant::now();
        let output = self.output_untraced(args, env, stdin);
        trace(args, started, std::panic::Location::caller());
        output
    }

    fn output_untraced(
        &self,
        args: &[&str],
        env: &[(&str, OsString)],
        stdin: Option<&[u8]>,
    ) -> Result<Output> {
        let mut c = self.command(env);
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = c
            .spawn()
            .map_err(|e| GatewayError(format!("git could not start: {e}")))?;
        if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(bytes)?;
        }
        Ok(child.wait_with_output()?)
    }

    /// Runs git and returns its stdout; a non-zero exit is an error that quotes git.
    #[track_caller]
    pub fn run_env(
        &self,
        args: &[&str],
        env: &[(&str, OsString)],
        stdin: Option<&[u8]>,
    ) -> Result<String> {
        let out = self.output(args, env, stdin)?;
        if !out.status.success() {
            return fail(format!(
                "git {} failed ({}): {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[track_caller]
    pub fn run(&self, args: &[&str]) -> Result<String> {
        if args == ["rev-parse", "--show-object-format"] {
            return self.object_format_with_backend(backend());
        }
        if args == ["rev-parse", "--show-toplevel"]
            || args
                == [
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ]
        {
            return self.location_with_backend(args, backend());
        }
        // Config reads and remote/fork lookup remain with Git in this rollout;
        // their complete precedence and remote-name semantics need a separate audit.
        self.run_env(args, &[], None)
    }

    #[track_caller]
    fn location_with_backend(&self, args: &[&str], selected: Backend) -> Result<String> {
        if selected != Backend::Program {
            if let Some(answer) = self.location_fast(args) {
                if selected == Backend::Gix {
                    return Ok(answer);
                }
                return compare_backend(
                    "repository location",
                    answer,
                    self.run_env(args, &[], None),
                );
            }
        }
        self.run_env(args, &[], None)
    }

    fn location_fast(&self, args: &[&str]) -> Option<String> {
        // Git's Windows path spelling and linked/common Git directories need a
        // separate audit. Restrict this fast path to a physical Unix worktree
        // root with a conventional .git directory and ordinary ASCII names.
        #[cfg(unix)]
        if !std::env::vars_os().any(|(key, _)| {
            key.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
        }) && self.root.is_absolute()
            && self.root.join(".git").is_dir()
            && !self.root.join(".git/commondir").exists()
            && std::fs::canonicalize(&self.root)
                .is_ok_and(|path| path.as_os_str() == self.root.as_os_str())
            && self.full_ownership_trust()
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if repo.object_hash() == gix::hash::Kind::Sha1
                    && repo.workdir().is_some_and(|path| path == self.root)
                    && repo.git_dir() == self.root.join(".git")
                {
                    let path = if args == ["rev-parse", "--show-toplevel"] {
                        self.root.clone()
                    } else {
                        self.root.join(".git/objects")
                    };
                    if std::fs::canonicalize(&path).is_ok_and(|canonical| canonical == path) {
                        if let Some(path) = path
                            .to_str()
                            .filter(|path| path.is_ascii() && !path.contains(['\n', '\r']))
                        {
                            let answer = format!("{path}\n");
                            // Older Git versions may echo --path-format instead of
                            // interpreting it. Establish parity with this executable
                            // before using the objects-path result.
                            if args == ["rev-parse", "--show-toplevel"]
                                || self
                                    .run_env(args, &[], None)
                                    .is_ok_and(|output| output == answer)
                            {
                                return Some(answer);
                            }
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        let _ = args;
        None
    }

    fn full_ownership_trust(&self) -> bool {
        [self.root.as_path(), self.root.join(".git").as_path()]
            .iter()
            .all(|path| {
                matches!(
                    gix::sec::Trust::from_path_ownership(path),
                    Ok(gix::sec::Trust::Full)
                )
            })
    }

    #[track_caller]
    fn object_format_with_backend(&self, selected: Backend) -> Result<String> {
        // Only claim SHA-1 for a conventional worktree with no Git environment
        // overrides. Unsupported formats and repository layouts stay with Git.
        if selected != Backend::Program
            && self.root.join(".git").is_dir()
            && self.full_ownership_trust()
            && !std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
            })
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if repo.workdir().is_some_and(|path| path == self.root)
                    && repo.git_dir() == self.root.join(".git")
                    && repo.object_hash() == gix::hash::Kind::Sha1
                {
                    let answer = "sha1\n".to_owned();
                    if selected == Backend::Gix {
                        return Ok(answer);
                    }
                    return compare_backend(
                        "object format",
                        answer,
                        self.run_env(&["rev-parse", "--show-object-format"], &[], None),
                    );
                }
            }
        }
        self.run_env(&["rev-parse", "--show-object-format"], &[], None)
    }

    /// Exit 0 is true, 1 is false, anything else an error.
    #[track_caller]
    pub fn test(&self, args: &[&str]) -> Result<bool> {
        let out = self.output(args, &[], None)?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => fail(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    #[track_caller]
    pub fn rev(&self, what: &str) -> Result<String> {
        // cat-file keeps its index in memory; index expressions must be resolved by a fresh process.
        if !what.contains(':') && !what.chars().any(char::is_whitespace) {
            if let Some((id, _, _, _)) = self.batch(what, false) {
                return Ok(id);
            }
        }
        Ok(self
            .run(&["rev-parse", "--verify", "--quiet", "--end-of-options", what])?
            .trim()
            .to_string())
    }

    /// The branch HEAD names, or None when HEAD is detached.
    #[track_caller]
    pub fn branch(&self) -> Result<Option<String>> {
        self.branch_with_backend(backend())
    }

    #[track_caller]
    fn branch_with_backend(&self, selected: Backend) -> Result<Option<String>> {
        // Restrict this first implementation to ordinary worktrees. Git environment
        // overrides and linked worktrees are left to the program adapter.
        if selected != Backend::Program
            && self.root.join(".git").is_dir()
            && !std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
            })
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if let Ok(name) = repo.head_name() {
                    let answer = name.map(|n| {
                        String::from_utf8_lossy(n.as_bstr().as_ref())
                            .trim()
                            .to_owned()
                    });
                    if selected == Backend::Gix {
                        return Ok(answer);
                    }
                    return compare_backend("branch", answer, self.branch_program());
                }
            }
        }
        self.branch_program()
    }

    #[track_caller]
    fn branch_program(&self) -> Result<Option<String>> {
        let out = self.output(&["symbolic-ref", "-q", "HEAD"], &[], None)?;
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(if out.status.success() && !name.is_empty() {
            Some(name)
        } else {
            None
        })
    }

    /// Every path `git status` lists (both sides of a rename), relative to the repository.
    #[track_caller]
    pub fn dirty(&self) -> Result<Vec<String>> {
        let text = self.run(&["status", "--porcelain=v1", "-z", "-uall"])?;
        let mut out = Vec::new();
        let mut parts = text.split('\0').filter(|s| !s.is_empty());
        while let Some(entry) = parts.next() {
            if entry.len() < 4 {
                continue;
            }
            out.push(entry[3..].to_string());
            if entry.starts_with('R') || entry.starts_with('C') {
                if let Some(from) = parts.next() {
                    out.push(from.to_string());
                }
            }
        }
        Ok(out)
    }

    /// The tree entry of a path in a commit: (mode, type, object id), or None when the commit has no such path. A
    /// commit Git cannot read is an error, never a missing path.
    #[track_caller]
    pub fn entry_at(&self, commit: &str, path: &str) -> Result<Option<(String, String, String)>> {
        if !commit.is_empty()
            && !commit.contains(':')
            && !commit.starts_with('-')
            && !commit.chars().any(char::is_whitespace)
            && !path.starts_with('/')
            && !path.ends_with('/')
            && !path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            if let Some((id, kind, mode, _)) = self.batch(&format!("{commit}:{path}"), false) {
                if matches!(
                    mode.as_str(),
                    "100644" | "100755" | "120000" | "040000" | "160000"
                ) {
                    return Ok(Some((mode, kind, id)));
                }
            }
        }
        let out = self.run(&["ls-tree", "-z", commit, "--", path])?;
        for entry in out.split('\0') {
            let Some((meta, name)) = entry.split_once('\t') else {
                continue;
            };
            if name != path {
                continue;
            }
            let mut f = meta.split(' ');
            if let (Some(mode), Some(kind), Some(id)) = (f.next(), f.next(), f.next()) {
                return Ok(Some((mode.to_string(), kind.to_string(), id.to_string())));
            }
        }
        Ok(None)
    }

    #[track_caller]
    pub fn exists_at(&self, commit: &str, path: &str) -> Result<bool> {
        Ok(self.entry_at(commit, path)?.is_some())
    }

    /// The bytes of a regular file (mode 100644 or 100755) in a commit, or None when the commit has no regular file at
    /// that path. A tracked link (mode 120000) is a blob holding its target, never shown as a file.
    #[track_caller]
    pub fn show(&self, commit: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let Some((mode, kind, id)) = self.entry_at(commit, path)? else {
            return Ok(None);
        };
        if kind != "blob" || !mode.starts_with("100") {
            return Ok(None);
        }
        if !commit.contains(':') {
            if let Some((_, kind, _, bytes)) = self.batch(&id, true) {
                if kind == "blob" {
                    return Ok(Some(bytes));
                }
            }
        }
        let out = self.output(&["cat-file", "blob", &id], &[], None)?;
        if !out.status.success() {
            return fail(format!("git cat-file {commit}:{path} failed"));
        }
        Ok(Some(out.stdout))
    }

    /// The mode of a path in the user's index ("100755", ...), or None when it is not there.
    #[track_caller]
    pub fn index_mode(&self, path: &str) -> Result<Option<String>> {
        let out = self.run(&["ls-files", "-s", "-z", "--", path])?;
        Ok(out
            .split('\0')
            .find(|e| e.split_once('\t').map(|(_, n)| n) == Some(path))
            .and_then(|e| e.split(' ').next())
            .map(String::from))
    }

    #[track_caller]
    pub fn staged_paths(&self, base: &str, paths: &[String]) -> Result<Vec<String>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        let mut args = vec![
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            base,
            "--",
        ];
        args.extend(paths.iter().map(String::as_str));
        Ok(self
            .run(&args)?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(String::from)
            .collect())
    }

    #[track_caller]
    pub fn reset_index_paths(&self, base: &str, paths: &[String]) -> Result<()> {
        if !paths.is_empty() {
            let mut args = vec!["reset", "-q", "--no-refresh", base, "--"];
            args.extend(paths.iter().map(String::as_str));
            self.run(&args)?;
        }
        Ok(())
    }

    /// Whether Git keeps the path as a link (mode 120000) in the commit or in the user's index: with core.symlinks
    /// false the work tree holds the link's target as a plain text file, which is no file of the package.
    #[track_caller]
    pub fn tracked_link(&self, commit: &str, path: &str) -> Result<bool> {
        let in_commit = self
            .entry_at(commit, path)?
            .is_some_and(|(mode, _, _)| mode == "120000");
        Ok(in_commit || self.index_mode(path)?.as_deref() == Some("120000"))
    }

    /// The paths that differ between two tree-ishes, with their status letter (A, M, D, T), renames as add and delete.
    #[track_caller]
    pub fn changes(&self, from: &str, to: &str) -> Result<Vec<(String, String)>> {
        self.changes_with_backend(from, to, backend())
    }

    #[track_caller]
    fn changes_with_backend(
        &self,
        from: &str,
        to: &str,
        selected: Backend,
    ) -> Result<Vec<(String, String)>> {
        if selected != Backend::Program {
            if let Some(answer) = self.changes_gix(from, to) {
                if selected == Backend::Gix {
                    return Ok(answer);
                }
                return compare_backend("changes", answer, self.changes_program(from, to));
            }
        }
        self.changes_program(from, to)
    }

    // Start with flat, ordinary trees addressed by full object IDs. More complex
    // layouts and change types remain with Git until their ordering is audited.
    fn changes_gix(&self, from: &str, to: &str) -> Option<Vec<(String, String)>> {
        if !self.root.join(".git").is_dir()
            || std::env::vars_os().any(|(key, _)| key.to_string_lossy().to_ascii_uppercase().starts_with("GIT_"))
            || [from, to].iter().any(|s| s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            // Git interprets an existing path matching a revision as ambiguous.
            // Treat inaccessible paths as ambiguous too, including dangling symlinks.
            || [from, to].iter().any(|s| match std::fs::symlink_metadata(self.root.join(s)) {
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
                Ok(_) => true,
            })
            || self.root.join(".git/objects/info/alternates").exists()
            || self.root.join(".git/shallow").exists()
        {
            return None;
        }
        let repo = gix::discover(&self.root).ok()?;
        if repo.object_hash() != gix::hash::Kind::Sha1 {
            return None;
        }
        if repo.config_snapshot().string("diff.orderFile").is_some() {
            return None;
        }
        if repo
            .references()
            .ok()?
            .prefixed("refs/replace/")
            .ok()?
            .next()
            .is_some()
        {
            return None;
        }
        let old = repo
            .find_object(gix::ObjectId::from_hex(from.as_bytes()).ok()?)
            .ok()?
            .peel_to_tree()
            .ok()?;
        let new = repo
            .find_object(gix::ObjectId::from_hex(to.as_bytes()).ok()?)
            .ok()?
            .peel_to_tree()
            .ok()?;
        let mut changes = Vec::new();
        let mut unsupported = false;
        let mut diff = old.changes().ok()?;
        diff.options(|opts| {
            opts.track_path().track_rewrites(None);
        });
        diff.for_each_to_obtain_tree(&new, |change| {
            use gix::object::tree::diff::Change;
            let (status, path, mode, old_mode) = match change {
                Change::Addition {
                    location,
                    entry_mode,
                    ..
                } => ("A", location, entry_mode, None),
                Change::Deletion {
                    location,
                    entry_mode,
                    ..
                } => ("D", location, entry_mode, None),
                Change::Modification {
                    location,
                    entry_mode,
                    previous_entry_mode,
                    ..
                } => ("M", location, entry_mode, Some(previous_entry_mode)),
                Change::Rewrite { .. } => {
                    unsupported = true;
                    return Ok(std::ops::ControlFlow::Continue(()));
                }
            };
            let bytes: &[u8] = path.as_ref();
            if mode.is_tree()
                || old_mode.is_some_and(|old| {
                    old.kind() != mode.kind() && !(old.is_blob() && mode.is_blob())
                })
                || bytes.contains(&b'/')
                || !bytes.is_ascii()
            {
                unsupported = true;
            }
            changes.push((
                status.to_owned(),
                String::from_utf8_lossy(bytes).into_owned(),
            ));
            Ok(std::ops::ControlFlow::Continue(()))
        })
        .ok()?;
        if unsupported {
            return None;
        }
        changes.sort_by(|a, b| a.1.cmp(&b.1));
        Some(changes)
    }

    #[track_caller]
    fn changes_program(&self, from: &str, to: &str) -> Result<Vec<(String, String)>> {
        let out = self.run(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            "--ignore-submodules=none",
            from,
            to,
        ])?;
        let mut parts = out.split('\0').filter(|s| !s.is_empty());
        let mut list = Vec::new();
        while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
            list.push((status.to_string(), path.to_string()));
        }
        Ok(list)
    }

    /// Overlay exact candidate entries on the target tree through an alternate index.
    #[doc(hidden)]
    #[track_caller]
    pub fn overlay_tree(
        &self,
        parent: &str,
        candidate: &str,
        paths: &[String],
        scratch: &Path,
    ) -> Result<String> {
        let mut entries = String::new();
        let zero = "0".repeat(parent.len());
        for path in paths {
            match self.entry_at(candidate, path)? {
                Some((mode, kind, blob))
                    if kind == "blob" && matches!(mode.as_str(), "100644" | "100755") =>
                {
                    entries.push_str(&format!("{mode} {blob}\t{path}\0"));
                }
                None => entries.push_str(&format!("0 {zero}\t{path}\0")),
                Some(_) => return fail(format!("Application requires a regular file at {path}.")),
            }
        }
        std::fs::create_dir_all(scratch)?;
        let index = scratch.join(format!("index-{}", rand::random::<u32>()));
        let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
        let tree = self
            .run_env(&["read-tree", parent], &env, None)
            .and_then(|_| {
                self.run_env(
                    &["update-index", "-z", "--index-info"],
                    &env,
                    Some(entries.as_bytes()),
                )
            })
            .and_then(|_| self.run_env(&["write-tree"], &env, None));
        let _ = std::fs::remove_file(index);
        let tree = tree?.trim().to_owned();
        let mut changed: Vec<_> = self
            .changes(parent, &tree)?
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        changed.sort();
        let mut expected = paths.to_vec();
        expected.sort();
        if changed != expected {
            return fail("The combined tree does not change exactly the candidate's paths.");
        }
        Ok(tree)
    }

    /// The pinned candidate is an unsigned, single-parent commit. Copy its metadata and message byte for byte.
    #[doc(hidden)]
    #[track_caller]
    pub fn copy_commit(
        &self,
        candidate: &str,
        base: &str,
        candidate_tree: &str,
        parent: &str,
        tree: &str,
    ) -> Result<String> {
        let original = self.output(&["cat-file", "commit", candidate], &[], None)?;
        let prefix = format!("tree {candidate_tree}\nparent {base}\n");
        let Some(metadata) = original
            .stdout
            .strip_prefix(prefix.as_bytes())
            .filter(|_| original.status.success())
        else {
            return fail("The approved candidate commit could not be read with its original tree and parent.");
        };
        if !metadata.starts_with(b"author ") {
            return fail("The approved candidate is missing its author or has another parent.");
        }
        let mut bytes = format!("tree {tree}\nparent {parent}\n").into_bytes();
        bytes.extend_from_slice(metadata);
        Ok(self
            .run_env(
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                &[],
                Some(&bytes),
            )?
            .trim()
            .to_owned())
    }

    /// The blob id of bytes as they are, without the filters of `git add` (the id a patch is written against).
    #[track_caller]
    pub fn blob_of(&self, bytes: &[u8]) -> Result<String> {
        self.blob_of_with_backend(bytes, backend())
    }

    #[track_caller]
    fn blob_of_with_backend(&self, bytes: &[u8], selected: Backend) -> Result<String> {
        match self.blob_of_local(bytes) {
            Ok(answer) => {
                trace_dispatch("blob_of", selected, None);
                if selected == Backend::Both {
                    compare_backend("blob_of", answer, self.blob_of_program(bytes))
                } else {
                    Ok(answer)
                }
            }
            Err(reason) => {
                trace_dispatch("blob_of", selected, Some(&reason));
                self.blob_of_program(bytes)
            }
        }
    }

    fn blob_of_local(&self, bytes: &[u8]) -> std::result::Result<String, String> {
        // Identities cannot select a repository. Config selectors can, so only admit
        // the disabled system file and an absolute global file known not to exist.
        for (key, value) in std::env::vars_os() {
            let key = key.to_string_lossy().to_ascii_uppercase();
            if !key.starts_with("GIT_") {
                continue;
            }
            match key.as_str() {
                "GIT_AUTHOR_NAME"
                | "GIT_AUTHOR_EMAIL"
                | "GIT_AUTHOR_DATE"
                | "GIT_COMMITTER_NAME"
                | "GIT_COMMITTER_EMAIL"
                | "GIT_COMMITTER_DATE" => continue,
                "GIT_CONFIG_NOSYSTEM" if value == "1" => continue,
                "GIT_CONFIG_GLOBAL" => {
                    let path = Path::new(&value);
                    if path.is_absolute()
                        && std::fs::symlink_metadata(path)
                            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                    {
                        continue;
                    }
                }
                _ => {}
            }
            return Err(format!("environment: {key}"));
        }

        // Discovery can walk out of an empty .git directory. Require the actual
        // worktree and git directory, comparing physical paths for Windows too.
        let root = std::fs::canonicalize(&self.root).map_err(|_| "unresolved worktree")?;
        let git_dir = root.join(".git");
        if !git_dir.is_dir() || !self.full_ownership_trust() {
            return Err("not an owned conventional worktree".into());
        }
        let repo = gix::discover(&root).map_err(|_| "repository discovery failed")?;
        let worktree = repo
            .workdir()
            .and_then(|path| std::fs::canonicalize(path).ok());
        if worktree.as_deref() != Some(root.as_path())
            || std::fs::canonicalize(repo.git_dir()).ok().as_deref() != Some(git_dir.as_path())
        {
            return Err("repository layout mismatch".into());
        }
        let kind = repo.object_hash();
        let config = repo.config_snapshot();
        if kind != gix::hash::Kind::Sha1
            || config.string("extensions.objectFormat").is_some()
            || !config
                .string("core.repositoryFormatVersion")
                .is_some_and(|version| version == "0")
        {
            return Err("not a conventional SHA-1 repository format".into());
        }
        gix::objs::compute_hash(kind, gix::objs::Kind::Blob, bytes)
            .map(|id| id.to_string())
            .map_err(|_| "blob hash failed".into())
    }

    #[track_caller]
    fn blob_of_program(&self, bytes: &[u8]) -> Result<String> {
        Ok(self
            .run_env(
                &["hash-object", "--no-filters", "--stdin"],
                &[],
                Some(bytes),
            )?
            .trim()
            .to_string())
    }

    /// The blob id of a file in the work tree as it is, or None when there is no such file.
    #[track_caller]
    pub fn blob_of_file(&self, rel: &str) -> Result<Option<String>> {
        match std::fs::read(self.root.join(rel)) {
            Ok(bytes) => Ok(Some(self.blob_of(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The tree of `parent` with the claimed paths taken from the work tree as `git add -A` takes them (deleted ones
    /// removed), written through an index of its own; the paths of `exec` keep their executable mode (a renamed
    /// script). The user's index and work tree stay as they are. A tree that differs from the parent anywhere but at
    /// the claimed paths themselves is refused.
    #[track_caller]
    pub fn candidate_tree(
        &self,
        parent: &str,
        paths: &[String],
        exec: &[String],
        scratch: &Path,
    ) -> Result<String> {
        let (setting, _) = self.validated_attributes_sources()?;
        std::fs::create_dir_all(scratch)?;
        let index = scratch.join(format!("index-{}", rand::random::<u32>()));
        let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
        self.run_env(&["read-tree", parent], &env, None)?;
        // A path that is neither in the work tree nor in the parent has nothing to add (git would refuse it).
        let mut present = Vec::new();
        for p in paths {
            if self.root.join(p).exists() || self.exists_at(parent, p)? {
                present.push(p.as_str());
            }
        }
        let configured = self.attributes_file_using(setting.as_deref())?;
        let attributes = format!("core.attributesFile={configured}");
        let mut args = vec!["-c", attributes.as_str(), "add", "-A", "-f", "--"];
        args.extend(present.iter().copied());
        let added = if present.is_empty() {
            Ok(String::new())
        } else {
            self.run_env(&args, &env, None)
        };
        let mut chmod = vec!["update-index", "--chmod=+x", "--"];
        chmod.extend(
            exec.iter()
                .filter(|p| paths.contains(p) && self.root.join(p).is_file())
                .map(String::as_str),
        );
        let moded = added.and_then(|_| {
            if chmod.len() > 3 {
                self.run_env(&chmod, &env, None)
            } else {
                Ok(String::new())
            }
        });
        let tree = moded.and_then(|_| self.run_env(&["write-tree"], &env, None));
        let _ = std::fs::remove_file(&index);
        let tree = tree?.trim().to_string();
        // Claims compare without case, as the claim files keep them.
        let stray: Vec<String> = self
            .changes(parent, &tree)?
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| !paths.iter().any(|c| c.to_lowercase() == p.to_lowercase()))
            .collect();
        if !stray.is_empty() {
            return fail(format!(
                "the candidate tree changes paths that are not claimed files: {}",
                stray.join(", ")
            ));
        }
        Ok(tree)
    }

    /// Writes the files of `tree` into `dir` (which must not exist yet), through an index of its own.
    #[track_caller]
    pub fn export(&self, tree: &str, dir: &Path, scratch: &Path) -> Result<()> {
        self.export_paths(tree, dir, scratch, None)
    }

    #[track_caller]
    pub fn export_paths(
        &self,
        tree: &str,
        dir: &Path,
        scratch: &Path,
        paths: Option<&[String]>,
    ) -> Result<()> {
        let (setting, _) = self.validated_attributes_sources()?;
        std::fs::create_dir_all(dir)?;
        let index = scratch.join(format!("index-{}", rand::random::<u32>()));
        // Attribute lookup must use the exported tree's index, not the source worktree.
        // In the empty export worktree Git falls back to the index for .gitattributes,
        // even when only a subset of paths is checked out.
        let worktree = std::fs::canonicalize(dir)?;
        let env = [
            ("GIT_INDEX_FILE", index.clone().into_os_string()),
            ("GIT_ATTR_NOSYSTEM", "1".into()),
            ("GIT_WORK_TREE", worktree.into_os_string()),
        ];
        let prefix = format!("--prefix={}/", dir.display().to_string().replace('\\', "/"));
        let (autocrlf, eol) = self.line_endings()?;
        let autocrlf_arg = format!("core.autocrlf={autocrlf}");
        let eol_arg = format!("core.eol={eol}");
        let tree_attributes = scratch.join(format!("attributes-{}", rand::random::<u32>()));
        let source = self.attributes_for_tree(tree, &tree_attributes, setting.as_deref())?;
        let attributes_arg = format!("core.attributesFile={}", source.display());
        let mut checkout = vec![
            "-c",
            autocrlf_arg.as_str(),
            "-c",
            eol_arg.as_str(),
            "-c",
            attributes_arg.as_str(),
            "checkout-index",
            "-f",
            &prefix,
        ];
        match paths {
            Some(paths) => {
                if paths.is_empty() {
                    return Ok(());
                }
                checkout.push("--");
                checkout.extend(paths.iter().map(String::as_str));
            }
            None => checkout.push("-a"),
        }
        let done = self
            .run_env(&["read-tree", tree], &env, None)
            .and_then(|_| self.run_env(&checkout, &env, None));
        let _ = std::fs::remove_file(&index);
        let _ = std::fs::remove_file(&tree_attributes);
        done.map(|_| ())
    }

    /// Give checks their own index, HEAD, and work tree for the exact candidate. Only object reads borrow the
    /// source repository. The snapshot keeps the fork marker for the publish guard.
    #[track_caller]
    pub fn checkout_for_checks(&self, tree: &str, dir: &Path) -> Result<()> {
        self.materialize_snapshot(dir, tree, |snapshot| {
            let head = snapshot.run(&[
                "-c",
                "user.name=Zodchi",
                "-c",
                "user.email=flow@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                tree,
                "-m",
                "Flow verification snapshot",
            ])?;
            snapshot.run_env(
                &[
                    "reset",
                    "--hard",
                    "--quiet",
                    "--no-recurse-submodules",
                    head.trim(),
                ],
                &[("GIT_ATTR_NOSYSTEM", "1".into())],
                None,
            )?;
            Ok(())
        })
    }

    #[track_caller]
    pub fn init_snapshot(&self, dir: &Path) -> Result<Git> {
        let (snapshot, _) = self.init_snapshot_with_setting(dir)?;
        Ok(snapshot)
    }

    /// Scope the source setting to initialization, tree preparation and the final config write.
    pub fn materialize_snapshot(
        &self,
        dir: &Path,
        tree: &str,
        checkout: impl FnOnce(&Git) -> Result<()>,
    ) -> Result<()> {
        let (snapshot, setting) = self.init_snapshot_with_setting(dir)?;
        self.prepare_snapshot_attributes_using(&snapshot, tree, setting.as_deref())?;
        checkout(&snapshot)?;
        self.finish_snapshot_attributes_using(&snapshot, setting.as_deref())
    }

    fn init_snapshot_with_setting(&self, dir: &Path) -> Result<(Git, Option<String>)> {
        let (setting, info) = self.validated_attributes_sources()?;
        let format = self.run(&["rev-parse", "--show-object-format"])?;
        let objects = self.run(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ])?;
        let snapshot = Git::new(dir);
        snapshot.run(&[
            "init",
            "--quiet",
            "--template=",
            "--object-format",
            format.trim(),
        ])?;
        let (autocrlf, eol) = self.line_endings()?;
        snapshot.run(&["config", "--local", "core.autocrlf", &autocrlf])?;
        snapshot.run(&["config", "--local", "core.eol", &eol])?;
        snapshot.run(&[
            "config",
            "--local",
            "core.attributesFile",
            &self.attributes_file_using(setting.as_deref())?,
        ])?;
        let info = if setting.is_some() {
            info
        } else {
            self.info_attributes_path()?
        };
        match std::fs::symlink_metadata(&info) {
            Ok(meta) if meta.is_file() => {
                std::fs::create_dir_all(dir.join(".git").join("info"))?;
                std::fs::copy(&info, dir.join(".git").join("info").join("attributes"))?;
            }
            Ok(_) => {
                return fail(format!(
                    "Cannot copy non-regular attributes file {}.",
                    info.display()
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        std::fs::write(
            dir.join(".git")
                .join("objects")
                .join("info")
                .join("alternates"),
            objects,
        )?;
        self.copy_fork_marker(&snapshot)?;
        Ok((snapshot, setting))
    }

    fn ordinary_line_endings(&self) -> Option<(String, String)> {
        let out = self
            .output(
                &[
                    "config",
                    "--local",
                    "--includes",
                    "--null",
                    "--get-regexp",
                    r"^core\.(autocrlf|eol)$",
                ],
                &[],
                None,
            )
            .ok()?;
        if !out.stderr.is_empty() {
            return None;
        }
        match out.status.code() {
            Some(1) if out.stdout.is_empty() => return Some(("false".into(), "native".into())),
            Some(0) => {}
            _ => return None,
        }
        let records = std::str::from_utf8(&out.stdout).ok()?.strip_suffix('\0')?;
        let mut autocrlf = None;
        let mut eol = None;
        for record in records.split('\0') {
            let (key, value) = record.split_once('\n')?;
            match (key, value) {
                ("core.autocrlf", "true" | "false" | "input") if autocrlf.is_none() => {
                    autocrlf = Some(value);
                }
                ("core.eol", "native" | "lf" | "crlf") if eol.is_none() => eol = Some(value),
                _ => return None,
            }
        }
        Some((
            autocrlf.unwrap_or("false").into(),
            eol.unwrap_or("native").into(),
        ))
    }

    // `native` is Git's default when core.eol is unset. Set it explicitly to
    // mask a global value, including in snapshots initialized by Git itself.
    fn line_endings(&self) -> Result<(String, String)> {
        self.line_endings_using(reuse_settings())
    }

    fn line_endings_using(&self, folded: bool) -> Result<(String, String)> {
        if folded {
            if let Some(settings) = self.ordinary_line_endings() {
                return Ok(settings);
            }
        }
        let read = |key: &str, default: &str, boolean: bool| -> Result<String> {
            let mut args = vec!["config", "--local", "--includes"];
            if boolean {
                args.push("--bool");
            }
            args.extend(["--get", key]);
            let out = self.output(&args, &[], None)?;
            match out.status.code() {
                Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned()),
                Some(1) => Ok(default.to_owned()),
                _ => fail(format!(
                    "cannot read local Git configuration {key}: {}",
                    String::from_utf8_lossy(&out.stderr)
                )),
            }
        };
        let raw = read("core.autocrlf", "false", false)?;
        let autocrlf = if raw.eq_ignore_ascii_case("input") {
            "input".to_owned()
        } else {
            read("core.autocrlf", "false", true)?
        };
        Ok((autocrlf, read("core.eol", "native", false)?))
    }

    /// Repository-only attributes configuration, anchored to the original worktree.
    pub fn attributes_file(&self) -> Result<String> {
        let setting = self.attributes_setting()?;
        self.resolve_attributes_file(&setting)
    }

    fn attributes_file_using(&self, setting: Option<&str>) -> Result<String> {
        match setting {
            Some(value) => self.resolve_attributes_file(value),
            None => self.attributes_file(),
        }
    }

    fn attributes_setting(&self) -> Result<String> {
        let out = self.output(
            &[
                "config",
                "--local",
                "--includes",
                "--path",
                "--get",
                "core.attributesFile",
            ],
            &[],
            None,
        )?;
        match out.status.code() {
            Some(1) => Ok("/dev/null".into()),
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_owned()),
            _ => fail(format!(
                "cannot read local Git configuration core.attributesFile: {}",
                String::from_utf8_lossy(&out.stderr)
            )),
        }
    }

    fn resolve_attributes_file(&self, value: &str) -> Result<String> {
        // Git accepts this sentinel on Windows too, although Rust treats
        // its leading slash as rooted without a drive, not absolute.
        if value == "/dev/null" {
            return Ok(value.to_owned());
        }
        let path = Path::new(value);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            let root = self.run(&["rev-parse", "--show-toplevel"])?;
            let root = Path::new(root.trim());
            Self::validate_attributes_path(&root.join(path))?;
            let mut relative = PathBuf::new();
            for part in path.components() {
                match part {
                    std::path::Component::CurDir => {}
                    std::path::Component::ParentDir => {
                        if !relative.pop() {
                            return fail("Relative attributes file leaves the repository.");
                        }
                    }
                    std::path::Component::Normal(part) => relative.push(part),
                    _ => return fail("Invalid relative attributes file path."),
                }
            }
            root.join(relative)
        };
        let value = absolute.to_string_lossy();
        #[cfg(windows)]
        let value = value.replace('\\', "/");
        #[cfg(not(windows))]
        let value = value.into_owned();
        Ok(value)
    }

    // A tracked configured source belongs to the materialized tree, even when
    // that tree deletes it. Untracked sources retain their live lookup.
    fn attributes_for_tree(
        &self,
        tree: &str,
        destination: &Path,
        setting: Option<&str>,
    ) -> Result<PathBuf> {
        let configured = PathBuf::from(self.attributes_file_using(setting)?);
        let root = self.run(&["rev-parse", "--show-toplevel"])?;
        let Ok(relative) = configured.strip_prefix(Path::new(root.trim())) else {
            return Ok(configured);
        };
        let Some(path) = relative.to_str() else {
            return Ok(configured);
        };
        let ignore_case =
            self.output(&["config", "--bool", "--get", "core.ignorecase"], &[], None)?;
        let ignore_case = ignore_case.status.success()
            && String::from_utf8_lossy(&ignore_case.stdout).trim() == "true";
        let lookup = |tree: &str| -> Result<Option<String>> {
            if self.exists_at(tree, path)? {
                return Ok(Some(path.to_owned()));
            }
            if !ignore_case {
                return Ok(None);
            }
            let out = self.output(&["ls-tree", "-r", "-z", "--name-only", tree], &[], None)?;
            if !out.status.success() {
                return fail(format!("cannot list attributes source in {tree}"));
            }
            Ok(String::from_utf8_lossy(&out.stdout)
                .split('\0')
                .find(|name| name.to_lowercase() == path.replace('\\', "/").to_lowercase())
                .map(str::to_owned))
        };
        let tree_path = lookup(tree)?;
        let head = self.output(&["rev-parse", "--verify", "HEAD"], &[], None)?;
        let tracked = tree_path.is_some() || (head.status.success() && lookup("HEAD")?.is_some());
        if !tracked {
            return Ok(configured);
        }
        if let Some(tree_path) = tree_path {
            let Some((mode, kind, _)) = self.entry_at(tree, &tree_path)? else {
                return fail("Tracked attributes source disappeared from tree.");
            };
            if kind != "blob" || !mode.starts_with("100") {
                return fail(format!(
                    "Cannot read non-regular tracked attributes file {path}."
                ));
            }
            if let Some(bytes) = self.show(tree, &tree_path)? {
                std::fs::write(destination, bytes)?;
            }
        }
        Ok(destination.to_path_buf())
    }

    pub fn prepare_snapshot_attributes(&self, snapshot: &Git, tree: &str) -> Result<()> {
        self.prepare_snapshot_attributes_using(snapshot, tree, None)
    }

    fn prepare_snapshot_attributes_using(
        &self,
        snapshot: &Git,
        tree: &str,
        setting: Option<&str>,
    ) -> Result<()> {
        // Keep this inside .git so reset cannot overwrite it before conversion.
        let destination = snapshot.root.join(".git").join("zodchi-attributes");
        let source = self.attributes_for_tree(tree, &destination, setting)?;
        if source == destination {
            // A relative config survives moving the newly created snapshot.
            snapshot.run(&[
                "config",
                "--local",
                "core.attributesFile",
                ".git/zodchi-attributes",
            ])?;
        }
        Ok(())
    }

    pub fn finish_snapshot_attributes(&self, snapshot: &Git) -> Result<()> {
        self.finish_snapshot_attributes_using(snapshot, None)
    }

    fn finish_snapshot_attributes_using(
        &self,
        snapshot: &Git,
        setting: Option<&str>,
    ) -> Result<()> {
        let current = snapshot.attributes_file()?;
        let snapshot_root = snapshot.run(&["rev-parse", "--show-toplevel"])?;
        if Path::new(&current) == Path::new(snapshot_root.trim()).join(".git/zodchi-attributes") {
            let configured = self.attributes_file_using(setting)?;
            let root = self.run(&["rev-parse", "--show-toplevel"])?;
            let Ok(relative) = Path::new(&configured).strip_prefix(Path::new(root.trim())) else {
                return fail("Tracked attributes source is outside the repository.");
            };
            snapshot.run(&[
                "config",
                "--local",
                "core.attributesFile",
                &relative.to_string_lossy(),
            ])?;
        }
        Ok(())
    }

    /// Refuse linked attributes sources before handing their paths to Git.
    fn info_attributes_path(&self) -> Result<PathBuf> {
        // info belongs to the common directory, including for linked worktrees.
        // Do not ask rev-parse for the attributes path: it resolves symlinks.
        let common = self.run(&["rev-parse", "--git-common-dir"])?;
        let common = Path::new(common.trim());
        // Verbatim Windows paths do not accept forward slashes passed to the OS.
        Ok(if common.is_absolute() {
            common.to_path_buf()
        } else {
            self.root.join(common)
        }
        .join("info")
        .join("attributes"))
    }

    pub fn validate_attributes_sources(&self) -> Result<()> {
        self.validated_attributes_sources().map(|_| ())
    }

    fn validated_attributes_sources(&self) -> Result<(Option<String>, PathBuf)> {
        let setting = self.attributes_setting()?;
        let configured = self.resolve_attributes_file(&setting)?;
        let info = self.info_attributes_path()?;
        for path in [Path::new(&configured), info.as_path()] {
            Self::validate_attributes_path(path)?;
        }
        Ok((reuse_settings().then_some(setting), info))
    }

    pub fn validate_attributes_path(path: &Path) -> Result<()> {
        // /dev/null is the sentinel used to suppress user-global attributes.
        if path == Path::new("/dev/null") {
            return Ok(());
        }
        let mut current = PathBuf::new();
        for part in path.components() {
            current.push(part);
            // A Windows prefix alone (especially `\\?\`) is not a
            // filesystem path. Probe it only after the root is appended.
            if matches!(part, std::path::Component::Prefix(_)) {
                continue;
            }
            match std::fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return fail(format!(
                        "Cannot read attributes through link {}.",
                        current.display()
                    ))
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    #[doc(hidden)]
    #[track_caller]
    pub fn is_fork(&self) -> Result<bool> {
        self.is_fork_with_backend(backend())
    }

    fn is_fork_with_backend(&self, _selected: Backend) -> Result<bool> {
        // Git also reads legacy remotes and untrusted configuration. Until the
        // complete remote-name semantics can be reproduced, use its answer.
        Ok(self
            .run(&["remote"])?
            .lines()
            .any(|name| name == "upstream"))
    }

    pub(crate) fn copy_fork_marker(&self, target: &Git) -> Result<()> {
        if self.is_fork()? {
            // The publish guard reads this name. A URL or refspec would grant the export an actual remote.
            target.run(&[
                "config",
                "--local",
                "remote.upstream.skipDefaultUpdate",
                "true",
            ])?;
        }
        Ok(())
    }
}

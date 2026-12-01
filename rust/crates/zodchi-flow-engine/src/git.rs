//! Git, run as a program in the repository of the run. Every call names its arguments exactly (no shell), and an
//! alternate index (`GIT_INDEX_FILE`) keeps the candidate tree and the export away from the user's own index.

mod layout;
mod materialize;
mod objects;
mod observation;
mod process;
mod refs;
mod tree_writes;

use self::process::*;

use std::cell::Cell;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use zodchi_core::process::command_without_window;
use zodchi_core::util::{fail, GatewayError, Result};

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

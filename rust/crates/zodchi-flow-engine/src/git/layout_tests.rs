use super::{Backend, Git};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        let dir = root.join(format!(
            "zodchi-flow-bound-layout-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn init(&self, name: &str, bare: bool) -> Git {
        let dir = self.0.join(name);
        fs::create_dir(&dir).unwrap();
        let git = Git::new(&dir);
        let mut args = vec!["init", "--quiet", "--template=", "--object-format=sha1"];
        if bare {
            args.push("--bare");
        }
        program(&git, &args);
        git
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        crate::checks::remove(&self.0);
    }
}

fn program(git: &Git, args: &[&str]) -> String {
    git.run_env(args, &[], None).unwrap()
}

#[test]
fn bound_layout_uses_the_linked_worktrees_common_directory() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("empty-hooks")).unwrap();
    let main = fixture.init("main", false);
    program(
        &main,
        &[
            "-c",
            "user.name=Layout Test",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=../empty-hooks",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "Layout fixture",
        ],
    );
    program(
        &main,
        &[
            "-c",
            "core.hooksPath=../empty-hooks",
            "worktree",
            "add",
            "--quiet",
            "--detach",
            "../linked",
            "HEAD",
        ],
    );

    let linked = Git::new(&fixture.0.join("linked"));
    let gitfile = linked.root.join(".git");
    assert!(gitfile.is_file());
    let layout = linked
        .try_bind_snapshot_layout(Backend::Program)
        .expect("the combined query must bind a linked worktree");
    let common = program(&linked, &["rev-parse", "--git-common-dir"]);
    let bound_common = layout.common_dir();
    assert_eq!(bound_common, linked.root.join(common.trim()));
    assert_ne!(bound_common, gitfile);
    assert_eq!(
        bound_common.canonicalize().unwrap(),
        main.root.join(".git").canonicalize().unwrap()
    );
    assert_eq!(
        layout.top_level(),
        program(&linked, &["rev-parse", "--show-toplevel"])
    );
    assert_eq!(
        layout.object_format(),
        program(&linked, &["rev-parse", "--show-object-format"])
    );
    assert_eq!(
        layout.objects(),
        program(
            &linked,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects"
            ],
        )
    );
}

#[test]
fn snapshot_layout_rebinds_after_a_rename_and_root_change() {
    let fixture = Fixture::new();
    let mut git = fixture.init("before", false);
    let old_top = {
        let layout = git
            .try_bind_snapshot_layout(Backend::Program)
            .expect("bind the original worktree");
        layout.top_level().to_owned()
    };

    let new_root = fixture.0.join("after");
    fs::rename(&git.root, &new_root).unwrap();
    git.root = new_root;
    let layout = git
        .try_bind_snapshot_layout(Backend::Program)
        .expect("bind the renamed worktree");
    assert_ne!(layout.top_level(), old_top);
    assert_eq!(
        layout.top_level(),
        program(&git, &["rev-parse", "--show-toplevel"])
    );
    assert_eq!(
        Path::new(layout.top_level().trim()).canonicalize().unwrap(),
        git.root.canonicalize().unwrap()
    );
}

#[test]
fn snapshot_layout_does_not_bind_without_a_worktree() {
    let fixture = Fixture::new();
    let bare = fixture.init("bare", true);
    assert!(bare
        .run_env(&["rev-parse", "--show-toplevel"], &[], None)
        .is_err());
    assert!(bare.try_bind_snapshot_layout(Backend::Program).is_none());
}

use crate::{
    git::Git,
    review_diff::fixture_git,
    review_source::{added_candidate_lines, read_review_diff, File, PackageReviewDiff, DIFF_ARGS},
};
use std::{
    collections::HashSet,
    fs,
    io::ErrorKind,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

const ALIGNMENT: &str = "Fixture review diff cannot be aligned.";

struct Fixture {
    root: PathBuf,
    git: Git,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "zodchi-review-diff-{}-{serial}",
                std::process::id()
            ));
            match fs::create_dir(&root) {
                Ok(()) => break root,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create review diff fixture: {error}"),
            }
        };
        let git = fixture_git(&root);
        let fixture = Self { root, git };
        fixture.run(&["init", "-q", "--template=", "-b", "main"]);
        for (key, value) in [
            ("user.name", "Review Diff Fixture"),
            ("user.email", "fixture@localhost"),
            ("core.hooksPath", ".git/fixture-hooks"),
            ("core.autocrlf", "false"),
            ("core.filemode", "false"),
            ("commit.gpgsign", "false"),
            ("diff.context", "3"),
            ("diff.interHunkContext", "0"),
        ] {
            fixture.run(&["config", "--local", key, value]);
        }
        fixture.write(".gitattributes", b"* -text !filter !diff\n*.bin -diff\n");
        fixture
    }

    fn run(&self, args: &[&str]) -> String {
        self.git.run_env(args, &[], None).unwrap()
    }

    fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.root.join(path), bytes).unwrap();
    }

    fn stage(&self) {
        self.run(&["add", "-f", "-A", "--"]);
    }

    fn commit(&self, message: &str) -> String {
        self.run(&["commit", "-qm", message]);
        self.run(&["rev-parse", "HEAD"]).trim().to_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn program_view(
    git: &Git,
    view: &str,
    base: &str,
    head: &str,
    options: &[&str],
    paths: &[String],
) -> Vec<u8> {
    let mut args = DIFF_ARGS.to_vec();
    args.splice(1..1, [view, "-z", "--no-abbrev"]);
    args.extend_from_slice(options);
    args.extend([base, head, "--"]);
    args.extend(paths.iter().map(String::as_str));
    let output = git.output(&args, &[], None).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn combined_views_equal_separate_git_views() {
    let repo = Fixture::new();
    repo.write("old.txt", b"rename this unique content\n");
    repo.write("delete.txt", b"remove this other content\n");
    repo.write("mode.txt", b"mode only\n");
    repo.write("payload.bin", b"\0before");
    repo.write("empty-old.txt", b"");
    repo.stage();
    let base = repo.commit("base");

    repo.run(&["mv", "--", "old.txt", "renamed.txt"]);
    repo.run(&["rm", "--", "delete.txt", "empty-old.txt"]);
    repo.write("payload.bin", b"\0after");
    repo.write("empty-new.txt", b"");
    repo.stage();
    repo.run(&["update-index", "--chmod=+x", "--", "mode.txt"]);
    let head = repo.commit("head");

    let paths = [
        "renamed.txt",
        "mode.txt",
        "old.txt",
        "delete.txt",
        "payload.bin",
        "empty-old.txt",
        "empty-new.txt",
    ]
    .map(String::from);
    let options = ["--find-renames", "--no-rename-empty"];
    let (_, raw, stats) =
        read_review_diff(&repo.git, &base, &head, &options, &paths, &[], ALIGNMENT).unwrap();
    assert_eq!(
        raw.as_bytes(),
        program_view(&repo.git, "--raw", &base, &head, &options, &paths).as_slice()
    );
    assert_eq!(
        stats.rows.as_bytes(),
        program_view(&repo.git, "--numstat", &base, &head, &options, &paths).as_slice()
    );
    assert!(raw.contains(" R100\0old.txt\0renamed.txt\0"));
    assert!(raw.contains(" D\0delete.txt\0"));
    assert!(raw.contains(" D\0empty-old.txt\0"));
    assert!(raw.contains(" A\0empty-new.txt\0"));
    assert!(raw.contains(":100644 100755 "));
    assert!(stats.rows.contains("0\t0\t\0old.txt\0renamed.txt\0"));
    assert!(stats.rows.contains("-\t-\tpayload.bin\0"));
    assert!(stats.rows.contains("0\t0\tempty-new.txt\0"));

    let (patch, raw, stats) =
        read_review_diff(&repo.git, &head, &head, &options, &paths, &[], ALIGNMENT).unwrap();
    assert!(patch.is_empty() && raw.is_empty() && stats.rows.is_empty());
}

fn has_patch_line(patch: &str, prefix: char, content: &str) -> bool {
    patch
        .lines()
        .any(|line| line.strip_prefix(prefix) == Some(content))
}

#[test]
fn added_line_attribution_uses_seed_not_material_base() {
    const PATH: &str = "source.rs";
    const DELETED: &str = "password = \"fixture-only-deleted\";";
    const CONTEXT: &str = "password = \"fixture-only-context\";";
    const ADDED: &str = "password = \"fixture-only-added\";";

    let repo = Fixture::new();
    repo.write(PATH, format!("{DELETED}\nstart\nbefore seed\nend\n"));
    repo.stage();
    let base = repo.commit("base");

    repo.write(PATH, format!("{DELETED}\nstart\n{CONTEXT}\nend\n"));
    repo.stage();
    let seed = repo.commit("seed");
    assert_ne!(base, seed);

    repo.write(PATH, format!("start\n{CONTEXT}\n{ADDED}\nend\n"));
    repo.stage();
    let candidate = repo.commit("candidate");
    let paths = [PATH.to_owned()];
    let comparison = PackageReviewDiff {
        git: &repo.git,
        base: &base,
        seed: &seed,
        candidate: &candidate,
        paths: &paths,
    };
    let (material, _) = comparison.read_material().unwrap();
    assert!(has_patch_line(&material, '-', DELETED));
    assert!(has_patch_line(&material, '+', CONTEXT));
    assert!(has_patch_line(&material, '+', ADDED));
    assert_eq!(
        comparison.candidate_added_lines().unwrap(),
        HashSet::from([(PATH.to_owned(), 3)])
    );

    let (seed_patch, seed_raw, seed_stats) = read_review_diff(
        &repo.git,
        &seed,
        &candidate,
        &["--no-renames"],
        &paths,
        &[],
        ALIGNMENT,
    )
    .unwrap();
    assert!(has_patch_line(&seed_patch, '-', DELETED));
    assert!(has_patch_line(&seed_patch, ' ', CONTEXT));
    assert!(has_patch_line(&seed_patch, '+', ADDED));
    let files = [File {
        path: PATH,
        regular: true,
    }];
    assert!(added_candidate_lines(&material, &files, &seed_raw, &seed_stats).is_none());

    let base_relative = PackageReviewDiff {
        seed: &base,
        ..comparison
    };
    assert_eq!(
        base_relative.candidate_added_lines().unwrap(),
        HashSet::from([(PATH.to_owned(), 2), (PATH.to_owned(), 3)])
    );
}

use std::{fs, path::Path};

fn assert_under(path: &Path, limit: u64) {
    let bytes = fs::metadata(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .len();
    assert!(
        bytes < limit,
        "{}: {bytes} bytes; expected fewer than {limit}",
        path.display()
    );
}

#[test]
fn runner_and_both_children_fit_the_split() {
    let wave = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("wave");
    assert_under(&wave.join("run.rs"), 120_000);
    let child = wave.join("run");
    assert_under(&child.join("execution.rs"), 60_000);
    assert_under(&child.join("projection.rs"), 60_000);
}

use super::inspect;
use serde_json::{json, Value};
use std::io::{self, Cursor, Read};

const COMMAND: &str = "cargo test --offline --test a --test b selected";
const ZERO: &str = "running 0 tests\n\n\
    test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.00s\n";
const PASS: &str = "running 1 test\n\
    test selected ... ok\n\n\
    test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
const IGNORED: &str = "running 1 test\n\
    test selected ... ignored\n\n\
    test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";

fn row(command: &str, code: Value, note: &str) -> Value {
    json!({
        "command": command,
        "source": "project.levels.package",
        "exitCode": code,
        "ms": 42,
        "note": note,
    })
}

#[test]
fn counts_execution_across_the_whole_command() {
    for output in [format!("{ZERO}{PASS}"), format!("{PASS}{ZERO}")] {
        let mut receipt = row(COMMAND, json!(0), "");
        let original = receipt.clone();
        inspect(&mut receipt, || Ok(Cursor::new(output.as_bytes())));
        assert_eq!(receipt, original);
    }

    for (output, ignored, filtered) in [
        (format!("{ZERO}{ZERO}").replace('\n', "\r\n"), 0, 2),
        (format!("{ZERO}{IGNORED}"), 1, 1),
    ] {
        let mut receipt = row(COMMAND, json!(0), "");
        inspect(&mut receipt, || Ok(Cursor::new(output.as_bytes())));
        let mut expected = row(COMMAND, json!(1), "Cargo test ran zero tests.");
        expected["processExitCode"] = json!(0);
        expected["rustTests"] = json!({
            "status": "zero",
            "suites": 2,
            "executed": 0,
            "ignored": ignored,
            "filteredOut": filtered,
        });
        assert_eq!(receipt, expected);
    }
}

#[test]
fn leaves_other_commands_and_real_process_failures_untouched() {
    let cases = [
        row("printf 'cargo test; running 0 tests\\n'", json!(0), ""),
        row("cargo clippy --workspace -- -D warnings", json!(0), ""),
        row("cargo build --tests", json!(0), ""),
        row("cargo test --test a --no-run", json!(0), ""),
        row("cargo test --test a -- --list", json!(0), ""),
        row("cargo test --test a -- --format=json", json!(0), ""),
        row("cargo test --test a && exit 0", json!(0), ""),
        row(COMMAND, json!(101), ""),
        row(COMMAND, json!(3221225794_i64), ""),
        row(COMMAND, Value::Null, "stopped at its time limit of 3 s"),
        row(COMMAND, Value::Null, "the log could not be created"),
    ];
    for original in cases {
        let mut receipt = original.clone();
        inspect::<Cursor<&[u8]>>(&mut receipt, || panic!("must not read the log"));
        assert_eq!(receipt, original);
    }
}

fn assert_unavailable(receipt: &Value, command: &str) {
    let mut expected = row(
        command,
        json!(1),
        "Cargo test has no complete libtest evidence.",
    );
    expected["processExitCode"] = json!(0);
    expected["rustTests"] = json!({"status": "unavailable"});
    assert_eq!(receipt, &expected);
}

#[test]
fn requires_complete_structural_evidence_including_after_a_pass() {
    let command = "cargo +stable test --locked --manifest-path fixture.toml --lib -- selected";
    for output in [
        "Finished build\n".into(),
        "note: running 0 tests\n".into(),
        ZERO.lines().last().unwrap().into(),
        format!("{PASS}running 1 test\n"),
        PASS.replace("running 1 test", "running 2 tests"),
        PASS.trim_end().into(),
    ] {
        let mut receipt = row(command, json!(0), "");
        inspect(&mut receipt, || Ok(Cursor::new(output.as_bytes())));
        assert_unavailable(&receipt, command);
    }

    let mut receipt = row(command, json!(0), "");
    inspect::<Cursor<&[u8]>>(&mut receipt, || Err(io::ErrorKind::NotFound.into()));
    assert_unavailable(&receipt, command);
}

#[test]
fn bounds_reads_on_an_unterminated_evidence_search() {
    const BYTES: usize = 16 * 1024 * 1024 + 1;
    const CALLS: usize = 4098;

    #[derive(Default)]
    struct Meter {
        bytes: usize,
        calls: usize,
    }

    impl Read for Meter {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            assert!(
                self.calls <= CALLS,
                "read calls: rows {}, actual {}, budget {CALLS}",
                self.bytes,
                self.calls
            );
            let next = self.bytes + buffer.len();
            assert!(
                next <= BYTES,
                "read bytes: rows {}, actual {next}, budget {BYTES}",
                self.bytes
            );
            buffer.fill(b'\n');
            self.bytes = next;
            Ok(buffer.len())
        }
    }

    let mut meter = Meter::default();
    let mut receipt = row(COMMAND, json!(0), "");
    inspect(&mut receipt, || Ok(&mut meter));
    assert!(meter.bytes > 0);
    assert_unavailable(&receipt, COMMAND);
}

#[test]
fn skip_value_is_not_an_option_or_option_terminator() {
    for argv in [
        "--skip -- --list",
        "--skip -- -qh",
        "--skip --skip --list",
        "--skip=-- --list",
    ] {
        let cmd = format!("cargo test --lib -- {argv}");
        let expected = row(&cmd, json!(0), "");
        let mut receipt = expected.clone();
        inspect::<Cursor<&[u8]>>(&mut receipt, || panic!("listing/help reads no log: {argv}"));
        assert_eq!(receipt, expected);
    }
    for argv in [
        "--skip --list",
        "--skip -qh",
        "--skip filtered -- -qh",
        "-- --list",
    ] {
        let cmd = format!("cargo test --lib -- {argv}");
        let mut receipt = row(&cmd, json!(0), "");
        inspect(&mut receipt, || Ok(Cursor::new(ZERO.as_bytes())));
        assert_eq!(receipt["rustTests"]["status"], "zero", "{argv}");
        assert_eq!(receipt["exitCode"], 1, "{argv}");
    }
}

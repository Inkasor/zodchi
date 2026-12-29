//! Scenarios of the text patch: the pure placement and the whole command.

use crate::command::{applied, arguments, scripted, Site};
use crate::Case;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use zodchi_community::ask::Refusal;
use zodchi_community::command::{execute, parse, printed, start, Command, Mode, Process};
use zodchi_community::edits::{Change, Changed};
use zodchi_community::hunks::{apply, draft};

pub const CASES: &[Case] = &[
    ("community-hunks-one", one),
    ("community-hunks-many", many),
    ("community-hunks-endings", endings),
    ("community-hunks-place", place),
    ("community-hunks-refused", forms),
    ("community-hunks-atomic", atomic),
    ("community-hunks-command", command),
    ("community-hunks-unread", unread),
    ("community-hunks-letters", letters),
    ("community-hunks-rollback", rollback),
    ("community-hunks-draft", drafting),
    ("community-hunks-draft-limits", limits),
];

/// The text of the file of a new site.
const OLD: &str = "retry a\nkeep\n";
const FIX: &str = "*** Update File: a.txt\n-retry a\n+fixed\n";
const HEAD: &str = "*** Update File: a.txt\n";

fn placed(patch: &str, files: &[(&str, &str)]) -> Result<Vec<Changed>, Refusal> {
    let files: Vec<(&str, String)> = files
        .iter()
        .map(|&(path, text)| (path, text.to_owned()))
        .collect();
    apply(patch, &files)
}

fn only(patch: &str, old: &str) -> Changed {
    let mut changed = placed(patch, &[("a.txt", old)]).unwrap();
    assert_eq!(changed.len(), 1);
    changed.remove(0)
}

fn change(old_start: usize, new_start: usize, removed: &[&str], added: &[&str]) -> Change {
    Change {
        old_start,
        new_start,
        removed: removed.iter().map(|&line| line.to_owned()).collect(),
        added: added.iter().map(|&line| line.to_owned()).collect(),
    }
}

fn one() {
    let old = "one\ntwo\n\nthree\n";
    let body = "*** Update File: a.txt\n@@\n two\n\n-three\n+four\n";
    let marked = format!("\n \n*** Begin Patch\n{body}*** End Patch\n\n");
    let padded = format!("\n{body}\n\n");
    for patch in [marked.as_str(), padded.as_str(), body] {
        let file = only(patch, old);
        assert_eq!(file.path, "a.txt");
        assert_eq!(file.old, old);
        assert_eq!(file.new, "one\ntwo\n\nfour\n");
        assert_eq!(file.changes, [change(4, 4, &["three"], &["four"])]);
        assert_eq!((file.added(), file.removed()), (1, 1));
    }
}

fn many() {
    let patch = concat!(
        "*** Begin Patch\n",
        "*** Update File: a.txt\n@@\n a1\n+x\n+y\n@@\n-a4\n+z\n",
        "*** Update File: b.txt\n b1\n-b2\n",
        "*** End Patch\n",
    );
    let files = [("a.txt", "a1\na2\na3\na4\na5\n"), ("b.txt", "b1\nb2\n")];
    let changed = placed(patch, &files).unwrap();
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0].new, "a1\nx\ny\na2\na3\nz\na5\n");
    let first = change(2, 2, &[], &["x", "y"]);
    let second = change(4, 6, &["a4"], &["z"]);
    assert_eq!(changed[0].changes, [first, second]);
    assert_eq!(changed[1].path, "b.txt");
    assert_eq!(changed[1].new, "b1\n");
    assert_eq!(changed[1].changes, [change(2, 2, &["b2"], &[])]);
}

fn endings() {
    let cases = [
        (
            "one\r\ntwo\r\nthree\r\n",
            " one\r\n-two\r\n+2\r\n",
            "one\r\n2\r\nthree\r\n",
        ),
        ("one\r\ntwo\r\n", "-two\n+2\n", "one\r\n2\r\n"),
        ("one\ntwo", " one\n-two\n+2\n", "one\n2"),
        ("one\ntwo", " two\n+three\n", "one\ntwo\nthree"),
        ("one\r\ntwo", "-two\n", "one"),
        ("\u{feff}one\ntwo\n", "-one\n+1\n", "\u{feff}1\ntwo\n"),
    ];
    for (old, body, new) in cases {
        let file = only(&format!("{HEAD}{body}"), old);
        assert_eq!(file.new, new, "{old:?}");
        assert_eq!(file.old, old);
    }
}

fn place() {
    let old = "fn a() {\n    go();\n}\nfn b() {\n    go();\n}\n";
    let new = "fn a() {\n    go();\n}\nfn b() {\n    stop();\n}\n";
    let chosen = [
        "@@  fn b() {  \n-    go();\n+    stop();\n",
        " fn b() {\n-    go();\n+    stop();\n",
    ];
    for body in chosen {
        let file = only(&format!("{HEAD}{body}"), old);
        assert_eq!(file.new, new, "{body}");
        assert_eq!(
            file.changes,
            [change(5, 5, &["    go();"], &["    stop();"])]
        );
    }
    let wrong = [
        (
            "-    go();\n+x\n",
            "a.txt section 1 (-    go();)",
            "more than once",
        ),
        (
            "-    run();\n+x\n",
            "a.txt section 1 (-    run();)",
            "not found",
        ),
        ("-go();\n+x\n", "a.txt section 1 (-go();)", "not found"),
        (
            "@@ fn z() {\n-    go();\n+x\n",
            "a.txt section 1 (-    go();)",
            "after @@",
        ),
        (
            "-fn b() {\n+x\n@@\n-fn a() {\n+y\n",
            "a.txt section 2 (-fn a() {)",
            "not found",
        ),
    ];
    for (body, place, reason) in wrong {
        let refused = placed(&format!("{HEAD}{body}"), &[("a.txt", old)]).unwrap_err();
        assert_eq!(refused.place, place);
        assert!(refused.reason.contains(reason), "{}", refused.reason);
        assert!(
            refused.next.contains("add context lines"),
            "{}",
            refused.next
        );
    }
}

fn forms() {
    let only_update = "only *** Update File";
    let wrong = [
        (
            "*** Update File: a.txt\n one\n",
            "a.txt section 1 ( one)",
            "no + or -",
        ),
        (
            "*** Update File: a.txt\n+new\n",
            "a.txt section 1 (+new)",
            "no context and no old lines",
        ),
        ("*** Add File: c.txt\n+new\n", "patch line 1", only_update),
        ("*** Delete File: a.txt\n", "patch line 1", only_update),
        (
            "*** Update File: a.txt\n*** Move to: c.txt\n-one\n+1\n",
            "patch line 2",
            only_update,
        ),
        (
            "*** Update File: c.txt\n-one\n+1\n",
            "c.txt",
            "does not allow",
        ),
        (
            "*** Update File: a.txt\n-one\n+1\n*** Update File: a.txt\n-two\n+2\n",
            "patch line 4",
            "twice",
        ),
        (
            "*** Update File: a.txt\nnonsense\n",
            "patch line 2",
            "must start with",
        ),
        ("*** Update File: a.txt\n-one\n+\0\n", "patch line 3", "NUL"),
        ("nonsense\n", "patch line 1", "expected"),
        ("*** Update File: a.txt\n", "a.txt", "no section"),
        (
            "*** Update File: a.txt\n-one\n+one\n",
            "patch",
            "changes nothing",
        ),
        ("", "patch", "no *** Update File"),
        (
            "*** Begin Patch\n*** End Patch\n",
            "patch",
            "no *** Update File",
        ),
    ];
    for (patch, place, reason) in wrong {
        let refused = placed(patch, &[("a.txt", "one\ntwo\n")]).unwrap_err();
        assert_eq!(refused.place, place, "{patch:?}");
        assert!(refused.reason.contains(reason), "{}", refused.reason);
        assert!(!refused.next.is_empty());
    }
}

fn atomic() {
    let site = Site::new("eof");
    let cancel = AtomicBool::new(false);
    let input = format!("{FIX}@@\n-absent\n+x\n");
    let task = site.task(Mode::Patch);
    let (answer, code) = execute(&task, &mut input.as_bytes(), &cancel, |_| {
        unreachable!("an unplaced section needs no setup")
    });
    assert_eq!(code, 1);
    assert!(answer["place"] == "a.txt section 2 (-absent)", "{answer}");
    assert!(answer["state"] == "unchanged", "{answer}");
    assert!(answer
        .get("draft")
        .or(answer.get("draft_omitted"))
        .is_none());
    assert_eq!(site.text(), OLD);
}

fn command() {
    let list = arguments(&["patch", "--project", "dir"]);
    let Ok(Command::Run(task)) = parse(&list) else {
        panic!("patch is a command");
    };
    assert!(matches!(task.mode, Mode::Patch));
    assert_eq!(task.project, PathBuf::from("dir"));
    for list in [&["patch", "x"][..], &["patch", "--files", "a.txt"]] {
        assert!(parse(&arguments(list)).is_err(), "{list:?}");
    }
    let process = Process {
        variables: Vec::new(),
        program: PathBuf::new(),
        temporary: PathBuf::new(),
    };
    let cancel = AtomicBool::new(false);
    let help = arguments(&["--help"]);
    let (help, code) = start(&help, &process, &mut "".as_bytes(), &cancel);
    assert_eq!(code, 0);
    assert!(help.contains("patch [--project DIR]"), "{help}");

    let (site, asked) = (Site::new("eof"), Cell::new(0));
    let refused = |input: &[u8], place: &str, reason: &str| {
        let mut input = input;
        let task = site.task(Mode::Patch);
        let (answer, code) = execute(&task, &mut input, &cancel, |_| {
            unreachable!("a refused patch needs no setup")
        });
        assert_eq!(code, 1);
        assert!(answer["place"] == place, "{answer}");
        let told = answer["reason"].as_str().unwrap();
        assert!(told.contains(reason), "{answer}");
        assert!(answer["state"] == "unchanged", "{answer}");
        assert!(answer["attempts"] == 0, "{answer}");
        assert!(answer["spent"]["calls"] == 0, "{answer}");
        assert!(answer
            .get("draft")
            .or(answer.get("draft_omitted"))
            .is_none());
        assert_eq!(site.text(), OLD);
        answer
    };
    // A later unsupported deletion must not retain the earlier update.
    site.put("project/b.txt", "keep me\n");
    let mixed = format!("{FIX}*** Delete File: b.txt\n");
    refused(mixed.as_bytes(), "patch line 4", "only *** Update File");
    assert_eq!(site.read("b.txt"), "keep me\n");
    refused(&[0xff], "input", "not UTF-8");
    refused(&vec![b' '; 1_048_577], "input", "longer than 1 MiB");
    let strange = b"*** Update File: c.txt\n-a\n+b\n";
    let answer = refused(strange, "c.txt", "does not allow");
    let next = "edit only files of one profile and send the whole patch again";
    assert!(answer["next"] == next, "{answer}");
    let lost = b"*** Update File: a.txt\n-retry a\n+fixed ???\n";
    let answer = refused(lost, "input", "lost its letters");
    let next = answer["next"].as_str().unwrap();
    assert!(next.contains("$OutputEncoding to UTF-8"), "{next}");
    // The profile is known here.
    assert!(answer["not_run"][0] == "test", "{answer}");

    // The run of question marks stands elsewhere in the whole file.
    site.put("project/a.txt", "retry a\nkeep\nwhy ???\n");
    let input = concat!(
        "\u{feff}*** Begin Patch\n",
        "*** Update File: a.txt\n-retry a\n+fixed ???\n keep\n",
        "*** End Patch\n",
    );
    let setup = scripted(&site, &[], &asked);
    let task = site.task(Mode::Patch);
    let (answer, code) = execute(&task, &mut input.as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), "fixed ???\nkeep\nwhy ???\n");
    assert_eq!(asked.get(), 0);
    assert!(answer["ok"] == true);
    assert!(answer["route"] == "direct");
    assert!(answer["model"].is_null());
    assert!(answer["attempts"] == 0, "{answer}");
    assert!(answer["spent"]["calls"] == 0, "{answer}");
    assert!(answer["spent"]["cached"] == 0, "{answer}");
    assert!(answer["not_run"].as_array().unwrap().is_empty());
    assert!(answer["files"][0]["path"] == "a.txt");
    assert!(answer["files"][0]["added"] == 1);
    assert!(answer["files"][0]["removed"] == 1);
    assert!(answer["checks"][0] == "test");
    let diff = "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-retry a\n+fixed ???";
    assert!(answer["diff"] == diff, "{answer}");
    applied(&printed(&answer));
    assert!(answer["state"] == "changed", "{answer}");
    assert!(answer
        .get("draft")
        .or(answer.get("draft_omitted"))
        .is_none());
}

/// The place, the reason and the next step of a patch that is refused before any setup.
fn turned_down(site: &Site, input: &str) -> [String; 3] {
    let task = site.task(Mode::Patch);
    let cancel = AtomicBool::new(false);
    let (answer, code) = execute(&task, &mut input.as_bytes(), &cancel, |_| {
        unreachable!("a refused patch needs no setup")
    });
    assert_eq!(code, 1, "{answer}");
    assert!(answer["state"] == "unchanged", "{answer}");
    ["place", "reason", "next"].map(|key| answer[key].as_str().unwrap().to_owned())
}

/// A file that the profile allows but that cannot be read is refused with its own reason.
fn unread() {
    let long = format!("{}.txt", "a".repeat(240));
    let site = Site::new("eof");
    let program = crate::host::runner().0;
    let check = crate::host::check("test", &[&program, "--child", "eof"], 60_000, &[]);
    site.put(
        "project/big.txt",
        &format!("old\n{}", "x\n".repeat(600_000)),
    );
    site.put("project/zero.txt", "old\n\0\n");
    for allowed in [
        r#""files":["big.txt","zero.txt","gone.txt"]"#,
        r#""folders":["."]"#,
    ] {
        site.put(
            "project/.zodchi/profiles/site.json",
            &format!(r#"{{"version":1,"name":"site",{allowed},"checks":[{check}]}}"#),
        );
        for (path, reason) in [
            ("big.txt", "the file is larger than 1 MiB"),
            ("zero.txt", "the file is binary: not UTF-8 or with NUL"),
            ("gone.txt", "the file does not exist"),
            (long.as_str(), "the path exceeds 240 UTF-16 units"),
        ] {
            let patch = format!("*** Update File: {path}\n-old\n+new\n");
            let [place, told, next] = turned_down(&site, &patch);
            assert_eq!((place.as_str(), told.as_str()), (path, reason));
            assert!(next.contains("send the whole patch again"), "{next}");
            assert!(!next.contains("--files"), "{next}");
        }
    }
}

/// Windows PowerShell 5.1 turns letters into question marks also in paths and old lines; one
/// letter that came through proves that none was lost.
fn letters() {
    let site = Site::new("eof");
    let old = "А = 1;\nx = y ? 1 : 2;\n";
    site.put("project/a.txt", old);
    let lost = [
        (
            "*** Update File: ??????/???.bsl\n-a\n+b\n",
            "??????/???.bsl",
        ),
        ("*** Update File: a.txt\n-? = 1;\n+? = 2;\n", "-? = 1;"),
        (
            "*** Update File: a.txt\n ? = 1;\n-x = y ? 1 : 2;\n+x = 3;\n",
            " ? = 1;",
        ),
    ];
    for (patch, line) in lost {
        let [place, told, next] = turned_down(&site, patch);
        assert_eq!(place, "input");
        assert!(told.contains(line), "{told}");
        assert!(next.contains("$OutputEncoding to UTF-8"), "{next}");
    }
    // A question mark of the code itself is no lost letter.
    let [_, told, _] = turned_down(&site, "*** Update File: a.txt\n-x = z ? 1 : 2;\n+x = 3;\n");
    assert_eq!(told, "the place is not found");
    let [place, _, _] = turned_down(&site, "*** Update File: b.txt\n-x ? y\n+x\n");
    assert_eq!(place, "b.txt");
    assert_eq!(site.text(), old);

    let task = site.task(Mode::Patch);
    let (asked, cancel) = (Cell::new(0), AtomicBool::new(false));
    let patch = "*** Update File: a.txt\n-А = 1;\n+А = \"Готово???\";\n+Б = \"???\";\n";
    let setup = scripted(&site, &[], &asked);
    let (answer, code) = execute(&task, &mut patch.as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let new = "А = \"Готово???\";\nБ = \"???\";\nx = y ? 1 : 2;\n";
    assert_eq!(site.text(), new);
}

fn rollback() {
    let (site, asked) = (Site::new("loud"), Cell::new(0));
    site.checks(&[
        ("test", "loud", 60_000),
        ("late", "eof", 60_000),
        ("early", "eof", 60_000),
    ]);
    let cancel = AtomicBool::new(false);
    let setup = scripted(&site, &[], &asked);
    let task = site.task(Mode::Patch);
    let (answer, code) = execute(&task, &mut FIX.as_bytes(), &cancel, setup);
    assert_eq!(code, 1);
    assert_eq!(site.text(), OLD);
    assert_eq!(asked.get(), 0);
    assert!(answer["ok"] == false);
    assert!(answer["route"] == "direct");
    assert!(answer["place"] == "test", "{answer}");
    assert!(!answer["reason"].as_str().unwrap().is_empty());
    let next = "the files are put back; correct the named failure and send the whole patch again";
    assert!(answer["next"] == next, "{answer}");
    assert!(answer["attempts"] == 0, "{answer}");
    assert!(answer["spent"]["calls"] == 0, "{answer}");
    // The failed check is in neither list; the later ones keep the order of the profile.
    assert!(answer["checks"].as_array().unwrap().is_empty(), "{answer}");
    assert!(answer["not_run"][0] == "late", "{answer}");
    assert!(answer["not_run"][1] == "early", "{answer}");
    assert!(answer["not_run"][2].is_null(), "{answer}");
    assert!(answer["state"] == "unchanged", "{answer}");
    assert!(answer
        .get("draft")
        .or(answer.get("draft_omitted"))
        .is_none());
}

/// The draft of the edit that the patch makes, proven to make it again.
fn redone(patch: &str, files: &[(&str, &str)]) -> String {
    let changed = placed(patch, files).unwrap();
    let text = draft(&changed).unwrap();
    let news = |list: Vec<Changed>| {
        let pairs = list.into_iter().map(|file| (file.path, file.new));
        pairs.collect::<Vec<_>>()
    };
    assert_eq!(news(placed(&text, files).unwrap()), news(changed), "{text}");
    assert!(text.starts_with("*** Begin Patch\n"), "{text}");
    assert!(text.ends_with("*** End Patch\n"), "{text}");
    text
}

fn edited(old: &str, new: &str, changes: Vec<Change>) -> Changed {
    Changed {
        path: "a.txt".to_owned(),
        old: old.to_owned(),
        new: new.to_owned(),
        changes,
    }
}

fn drafting() {
    let two = redone(
        "*** Update File: b.txt\n-b2\n*** Update File: a.txt\n-a1\n+z\n",
        &[("b.txt", "b1\nb2\n"), ("a.txt", "a1\n")],
    );
    let expected = concat!(
        "*** Begin Patch\n",
        "*** Update File: b.txt\n@@\n b1\n-b2\n",
        "*** Update File: a.txt\n@@\n-a1\n+z\n",
        "*** End Patch\n",
    );
    assert_eq!(two, expected);

    let long = "a1\na2\na3\na4\na5\na6\na7\na8\na9\na10\na11\na12\n";
    for (second, sections) in [("a9", 1), ("a10", 2)] {
        let patch = format!("{HEAD}-a2\n+x\n@@\n-{second}\n+y\n");
        let text = redone(&patch, &[("a.txt", long)]);
        assert_eq!(text.matches("@@\n").count(), sections, "{text}");
        assert!(text.contains(" a5\n"), "{text}");
    }

    let cases = [
        ("one\ntwo\n", "+zero\n one\n"),
        ("one\ntwo\n", " two\n+three\n"),
        ("one\ntwo\nthree\n", "-two\n"),
        ("one\n\ntwo\n\n", "-two\n+2\n"),
        ("one\r\ntwo\r\nthree\r\n", "-two\n+2\n"),
        ("one\ntwo", " two\n+three\n"),
        ("one\r\ntwo", "-two\n"),
        ("\u{feff}one\ntwo\n", "-one\n+1\n"),
    ];
    for (old, body) in cases {
        redone(&format!("{HEAD}{body}"), &[("a.txt", old)]);
    }

    // Only the whole file tells one of many equal lines.
    let old = "same\n".repeat(12);
    let new = format!("{}other\n{}", "same\n".repeat(6), "same\n".repeat(5));
    let changes = vec![change(7, 7, &["same"], &["other"])];
    let text = draft(&[edited(&old, &new, changes)]).unwrap();
    assert_eq!(text.matches("\n same").count(), 11, "{text}");
}

fn limits() {
    let grown = |count: usize| {
        let new = format!("keep\n{}", "x\n".repeat(count));
        let changes = vec![change(2, 2, &[], &vec!["x"; count])];
        edited("keep\n", &new, changes)
    };
    assert_eq!(draft(&[grown(395)]).unwrap().lines().count(), 400);
    let long = Err("the draft is longer than 400 lines");
    assert_eq!(draft(&[grown(396)]), long);

    // Assembled at run time so that no scanner finds a secret in this source.
    let body = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
    let token = format!("ghp_{body}");
    let held = format!("keep\n{token}\n");
    let added = vec![change(2, 2, &[], &[&token])];
    let beside = vec![change(1, 1, &["keep"], &["new"])];
    let secrets = [
        edited("keep\n", &held, added),
        edited(&held, &format!("new\n{token}\n"), beside),
    ];
    for file in secrets {
        let reason = draft(&[file]).unwrap_err();
        assert!(reason.contains("secret"), "{reason}");
        assert!(!reason.contains(body), "{reason}");
    }

    // The new text is not what the changes give.
    let changes = vec![change(1, 1, &["one"], &["two"])];
    let wrong = edited("one\n", "three\n", changes);
    let unproven = Err("the draft does not give back the edit");
    assert_eq!(draft(&[wrong]), unproven);
    assert_eq!(draft(&[]), unproven);
}

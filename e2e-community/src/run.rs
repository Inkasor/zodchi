use crate::Case;
use std::collections::{BTreeMap, VecDeque};
use zodchi_community::ask::{large_modules, parted, prepare, Prepared, Refusal};
use zodchi_community::edits::{apply, Changed};
use zodchi_community::run::{
    delegate, diff, patch, Calls, Limits, Outcome, Reply, Report, Route, World,
};

pub const CASES: &[Case] = &[
    ("community-first", first),
    ("community-return", returned),
    ("community-repeat", repeat),
    ("community-exhausted", exhausted),
    ("community-payment", payment),
    ("community-unavailable", unavailable),
    ("community-stop", stops),
    ("community-secret", secret),
    ("community-files", files),
    ("community-files-stop", files_stop),
    ("community-draft-last", draft_last),
    ("community-routines-edit", routine_edit),
    ("community-edit-mark", mark),
    ("community-edit-endings", endings),
];

const ATTEMPTS: Limits = Limits { attempts: 3 };
const OWN: &str =
    "the files are put back; do the task yourself from the named failure and send it through patch";
const CORRECT: &str =
    "the files are put back; correct the named failure and send the whole patch again";
const PAYMENT: &str =
    "do not run do again; tell the user that a call may have been paid and ask how to go on";
const UNSTARTED: &str =
    "nothing is wrong with the edit; install what the reason names and do not repeat before that";
const INSPECT: &str = "stop and look at each named file before any other step";
/// The sum of this many replies of `reply`.
fn sum(count: usize) -> Option<Calls> {
    let times = u64::try_from(count).unwrap();
    Some(Calls {
        count,
        input: 10 * times,
        cached: Some(4 * times),
        output: 5 * times,
    })
}
const A: &str = "retry a\nkeep\n";
const B: &str = "retry b\nkeep\n";
const GOOD: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":1,"lines":["fixed a"]},{"file":"b.txt","start":1,"end":1,"lines":["fixed b","more"]}]}"#;
const OTHER: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":1,"lines":["other"]}]}"#;
const THIRD: &str = r#"{"edits":[{"file":"b.txt","start":1,"end":1,"lines":["third"]}]}"#;
const MORE: &str = r#"{"edits":[],"files":["c.txt"]}"#;
const AGAIN: &str = "The files are again as they were shown first; answer with the whole JSON.";
/// Written apart from the product.
const SENTENCE: &str = "Before answering, check the shown files for every place that reads, shows, limits or rounds values you set and every use of names you remove or rename, and include all necessary changes there in your edits.";
const DRAFTED: &str = "the files are put back; take the draft from the field draft, correct the named failure and send it through patch";
/// The drafts of the edits of `GOOD`, `OTHER` and `THIRD`.
const GOOD_DRAFT: &str = concat!(
    "*** Begin Patch\n",
    "*** Update File: a.txt\n@@\n-retry a\n+fixed a\n keep\n",
    "*** Update File: b.txt\n@@\n-retry b\n+fixed b\n+more\n keep\n",
    "*** End Patch\n",
);
const OTHER_DRAFT: &str =
    "*** Begin Patch\n*** Update File: a.txt\n@@\n-retry a\n+other\n keep\n*** End Patch\n";
const THIRD_DRAFT: &str =
    "*** Begin Patch\n*** Update File: b.txt\n@@\n-retry b\n+third\n keep\n*** End Patch\n";

/// The field of a report that has this draft.
fn drafted(text: &str) -> Option<Result<String, &'static str>> {
    Some(Ok(text.to_owned()))
}

/// A world in memory that records what was asked of it.
#[derive(Default)]
struct Fake {
    replies: VecDeque<Result<Reply, String>>,
    outcomes: VecDeque<Outcome>,
    prompts: Vec<String>,
    log: Vec<&'static str>,
    disk: BTreeMap<String, String>,
    cancel_at: Option<usize>,
    cancel_in_check: bool,
    broken_write: bool,
    /// The file that a restore cannot put back.
    stuck: Option<&'static str>,
    residual: Vec<Changed>,
}

impl World for Fake {
    fn ask(&mut self, text: &str) -> Result<Reply, String> {
        self.prompts.push(text.to_owned());
        self.log.push("ask");
        self.replies.pop_front().expect("no reply is left")
    }

    fn write(&mut self, files: &[Changed]) -> Result<(), String> {
        self.log.push("write");
        for file in files {
            self.disk.insert(file.path.clone(), file.new.clone());
            if self.broken_write {
                return Err("the disk is full".to_owned());
            }
        }
        Ok(())
    }

    fn restore(&mut self, files: &[Changed]) -> Result<(), String> {
        self.log.push("restore");
        for file in files {
            if self.stuck == Some(file.path.as_str()) {
                self.residual.push(file.clone());
            } else {
                self.disk.insert(file.path.clone(), file.old.clone());
            }
        }
        match self.stuck {
            Some(path) => Err(format!("Not restored: {path}")),
            None => Ok(()),
        }
    }

    fn residual(&mut self) -> &[Changed] {
        &self.residual
    }

    fn check(&mut self, ran: &mut Vec<String>) -> Outcome {
        self.log.push("check");
        if self.cancel_in_check {
            self.cancel_at = Some(0);
        }
        let outcome = self.outcomes.pop_front().expect("no outcome is left");
        match &outcome {
            Outcome::Passed => ran.extend(["build".to_owned(), "test".to_owned()]),
            Outcome::Failed { .. } => ran.push("build".to_owned()),
            Outcome::Unstarted(_) => {}
        }
        outcome
    }

    fn cancelled(&mut self) -> bool {
        self.cancel_at
            .is_some_and(|calls| self.prompts.len() >= calls)
    }
}

fn original() -> BTreeMap<String, String> {
    [("a.txt", A), ("b.txt", B)]
        .map(|(path, text)| (path.to_owned(), text.to_owned()))
        .into()
}

fn fake(replies: Vec<Result<Reply, String>>, outcomes: Vec<Outcome>) -> Fake {
    Fake {
        replies: replies.into(),
        outcomes: outcomes.into(),
        disk: original(),
        ..Fake::default()
    }
}

fn reply(text: &str) -> Result<Reply, String> {
    Ok(Reply {
        text: text.to_owned(),
        input: 10,
        output: 5,
        cached: Some(4),
        spent: Some(2),
    })
}

fn failed(output: &str) -> Outcome {
    Outcome::Failed {
        name: "test".to_owned(),
        output: output.to_owned(),
        finished: true,
    }
}

fn prepared() -> Prepared {
    prepare("retry", &[], &[("a.txt", A), ("b.txt", B)]).unwrap()
}

fn run(world: &mut Fake) -> Report {
    delegate(world, &prepared(), ATTEMPTS)
}

/// The run did not pass: the place is named and nothing stays changed.
fn stopped<'a>(world: &Fake, report: &'a Report, place: &str) -> &'a Refusal {
    let refusal = report.failure.as_ref().unwrap();
    assert_eq!(refusal.place, place, "{refusal:?}");
    assert!(!refusal.reason.is_empty() && !refusal.next.is_empty());
    assert!(report.changed.is_empty());
    assert_eq!(report.state, "unchanged");
    assert_eq!(world.disk, original());
    refusal
}

fn first() {
    let mut world = fake(vec![reply(GOOD)], vec![Outcome::Passed]);
    let report = run(&mut world);
    assert_eq!(report.failure, None);
    assert_eq!((report.route, report.attempts), (Route::Delegated, 1));
    assert_eq!(report.state, "changed");
    assert_eq!(report.spent, sum(1));
    let changed = report.changed.iter();
    let counts: Vec<_> = changed
        .map(|file| (file.path.as_str(), file.added(), file.removed()))
        .collect();
    assert_eq!(counts, [("a.txt", 1, 1), ("b.txt", 2, 1)]);
    let shown = concat!(
        "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-retry a\n+fixed a\n",
        "--- a/b.txt\n+++ b/b.txt\n@@ -1,1 +1,2 @@\n-retry b\n+fixed b\n+more",
    );
    assert_eq!(diff(&report.changed, 60), shown);
    assert_eq!(report.checks, ["build", "test"]);
    assert_eq!(world.log, ["ask", "write", "check"]);
    assert_eq!(world.disk["a.txt"], "fixed a\nkeep\n");
    assert_eq!(world.disk["b.txt"], "fixed b\nmore\nkeep\n");
}

fn returned() {
    let outcomes = vec![failed("left 1"), Outcome::Passed];
    let mut world = fake(vec![reply(GOOD), reply(OTHER)], outcomes);
    let prepared = prepared();
    let report = delegate(&mut world, &prepared, ATTEMPTS);
    assert_eq!(report.failure, None);
    assert_eq!((report.attempts, report.spent), (2, sum(2)));
    let steps = ["ask", "write", "check", "restore", "ask", "write", "check"];
    assert_eq!(world.log, steps);
    assert_eq!(world.prompts[0], prepared.text);
    // The whole return: no task, file or previous answer.
    let back = format!(
        "It failed at test: left 1\ncorrect the edit so that this check passes\n{AGAIN}\n{SENTENCE}"
    );
    assert_eq!(world.prompts[1], back);
    // The first request and the return carry the sentence, each once.
    for prompt in &world.prompts {
        assert_eq!(prompt.matches(SENTENCE).count(), 1, "{prompt}");
    }
    // Only the passes of the last attempt.
    assert_eq!(report.checks, ["build", "test"]);
    assert_eq!(report.failed, None);
    assert_eq!(world.disk["a.txt"], "other\nkeep\n");
    assert_eq!(world.disk["b.txt"], B);

    // One call that does not say its cached tokens leaves their sum unknown.
    let silent = reply(GOOD).map(|reply| Reply {
        cached: None,
        ..reply
    });
    let outcomes = vec![failed("left 1"), Outcome::Passed];
    let mut world = fake(vec![silent, reply(OTHER)], outcomes);
    let report = run(&mut world);
    assert_eq!(report.failure, None);
    let spent = report.spent.unwrap();
    assert_eq!((spent.count, spent.input, spent.cached), (2, 20, None));
}

fn repeat() {
    // The same answer again is not applied a second time.
    let replies = vec![reply(GOOD), reply(GOOD), reply(OTHER)];
    let mut world = fake(replies, vec![failed("left 1")]);
    let report = run(&mut world);
    let refusal = stopped(&world, &report, "repeat");
    assert!(refusal.reason.contains("failed at test: left 1"));
    assert_eq!(refusal.next, DRAFTED);
    assert_eq!(report.draft, drafted(GOOD_DRAFT));
    assert_eq!((world.prompts.len(), report.attempts), (2, 2));
    assert_eq!(report.spent, sum(2));
    assert!(report.checks.is_empty() && report.failed.is_none());
    assert_eq!(world.log, ["ask", "write", "check", "restore", "ask"]);

    // Another answer that fails at the same place for the same reason.
    let replies = vec![reply(GOOD), reply(OTHER), reply(THIRD)];
    let outcomes = vec![failed("left 1"), failed("left 1")];
    let mut world = fake(replies, outcomes);
    let report = run(&mut world);
    let refusal = stopped(&world, &report, "test");
    assert_eq!(refusal.reason, "left 1");
    assert_eq!(refusal.next, DRAFTED);
    assert_eq!(report.draft, drafted(OTHER_DRAFT));
    assert_eq!((world.prompts.len(), report.attempts), (2, 2));
    assert_eq!(report.spent, sum(2));
    assert_eq!(report.checks, ["build"]);
    assert_eq!(report.failed.as_deref(), Some("test"));
    let steps = [
        "ask", "write", "check", "restore", "ask", "write", "check", "restore",
    ];
    assert_eq!(world.log, steps);
}

fn exhausted() {
    let replies = vec![reply(GOOD), reply(OTHER), reply(THIRD)];
    let outcomes = vec![failed("left 1"), failed("left 2"), failed("left 3")];
    let mut world = fake(replies, outcomes);
    let report = run(&mut world);
    let refusal = stopped(&world, &report, "test");
    assert_eq!(refusal.reason, "left 3");
    assert_eq!(refusal.next, format!("the attempts ran out: {DRAFTED}"));
    assert_eq!(report.draft, drafted(THIRD_DRAFT));
    assert_eq!((world.prompts.len(), report.attempts), (3, 3));
    assert_eq!(report.spent, sum(3));
    assert_eq!(report.checks, ["build"]);
    assert_eq!(report.failed.as_deref(), Some("test"));
    let restores = world.log.iter().filter(|step| **step == "restore");
    assert_eq!(restores.count(), 3);

    // The lead's own patch is told to correct the failure and to send all of it again.
    let mut world = fake(vec![], vec![failed("left 1")]);
    let own = Changed {
        path: "a.txt".to_owned(),
        old: A.to_owned(),
        new: "other\nkeep\n".to_owned(),
        changes: Vec::new(),
    };
    let report = patch(&mut world, vec![own]);
    assert_eq!(stopped(&world, &report, "test").next, CORRECT);
    assert_eq!(report.draft, None);
    assert_eq!(world.log, ["write", "check", "restore"]);

    // A return longer than the model takes is not sent.
    let long = "x".repeat(1_048_576);
    let mut world = fake(vec![reply(GOOD), reply(OTHER)], vec![failed(&long)]);
    let report = run(&mut world);
    stopped(&world, &report, "files");
    assert_eq!(world.prompts.len(), 1);
    assert_eq!(report.draft, drafted(GOOD_DRAFT));
}

fn payment() {
    let unpaid = reply(GOOD).map(|reply| Reply {
        spent: None,
        ..reply
    });
    let mut world = fake(vec![unpaid, reply(OTHER)], vec![]);
    let report = run(&mut world);
    assert_eq!(stopped(&world, &report, "payment").next, PAYMENT);
    assert_eq!(world.log, ["ask"]);
    assert_eq!((report.attempts, report.spent), (1, None));
}

fn unavailable() {
    let outcomes = vec![Outcome::Unstarted("no sandbox".to_owned())];
    let mut world = fake(vec![reply(GOOD), reply(OTHER)], outcomes);
    let report = run(&mut world);
    let refusal = stopped(&world, &report, "check");
    assert_eq!(refusal.reason, "no sandbox");
    assert_eq!(refusal.next, UNSTARTED);
    assert_eq!(report.draft, drafted(GOOD_DRAFT));
    assert_eq!(world.log, ["ask", "write", "check", "restore"]);
    assert_eq!(report.attempts, 1);
    assert!(report.checks.is_empty() && report.failed.is_none());

    // A check that its time limit stopped did not finish.
    let late = Outcome::Failed {
        name: "test".to_owned(),
        output: "late".to_owned(),
        finished: false,
    };
    let mut world = fake(vec![reply(GOOD)], vec![late]);
    let report = run(&mut world);
    let refusal = stopped(&world, &report, "test");
    assert_eq!(
        refusal.next,
        "the check timed out; inspect the check before retrying, without repeating the model call"
    );
    assert_eq!((report.attempts, report.spent), (1, sum(1)));
    assert_eq!(world.log, ["ask", "write", "check", "restore"]);
    assert_eq!(report.draft, drafted(GOOD_DRAFT));
    assert_eq!(report.checks, ["build"]);
    assert_eq!(report.failed, None);

    // A failed restore names only what still holds the edit, and its advice comes first.
    for (stuck, left) in [("b.txt", &["b.txt"][..]), ("c.txt", &[][..])] {
        let outcomes = vec![Outcome::Unstarted("no sandbox".to_owned())];
        let mut world = fake(vec![reply(GOOD)], outcomes);
        world.stuck = Some(stuck);
        let report = run(&mut world);
        assert_eq!(report.state, "partly restored");
        assert_eq!(report.draft, None);
        let held = report.changed.iter().map(|file| file.path.as_str());
        assert_eq!(held.collect::<Vec<_>>(), left);
        let refusal = report.failure.unwrap();
        assert_eq!(refusal.place, "restore");
        let reason = format!("Not restored: {stuck}; after: no sandbox");
        assert_eq!(refusal.reason, reason);
        assert_eq!(refusal.next, INSPECT);
        assert_eq!(world.disk["a.txt"], A);
        let kept = if left.is_empty() {
            B
        } else {
            "fixed b\nmore\nkeep\n"
        };
        assert_eq!(world.disk["b.txt"], kept);
    }
}

fn stops() {
    for (at, steps) in [(0, &[][..]), (1, &["ask"][..])] {
        let mut world = fake(vec![reply(GOOD)], vec![]);
        world.cancel_at = Some(at);
        let report = run(&mut world);
        stopped(&world, &report, "cancelled");
        assert_eq!(world.log, steps);
        assert_eq!((report.attempts, report.spent), (at, sum(at)));
    }
    let mut world = fake(vec![reply(GOOD)], vec![Outcome::Passed]);
    world.cancel_in_check = true;
    let report = run(&mut world);
    stopped(&world, &report, "cancelled");
    assert_eq!(world.log, ["ask", "write", "check", "restore"]);

    let mut world = fake(vec![reply(GOOD)], vec![]);
    world.broken_write = true;
    let report = run(&mut world);
    stopped(&world, &report, "write");
    assert_eq!(world.log, ["ask", "write", "restore"]);

    let mut world = fake(vec![Err("timeout".to_owned())], vec![]);
    let report = run(&mut world);
    assert_eq!(stopped(&world, &report, "model").reason, "timeout");
    // A failed call is counted and says nothing about the cache.
    let spent = report.spent.unwrap();
    assert_eq!((report.attempts, spent.count, spent.cached), (1, 1, None));

    let mut world = fake(vec![reply(r#"{"edits":[]}"#), reply(GOOD)], vec![]);
    let report = run(&mut world);
    let blocked = stopped(&world, &report, "answer");
    assert!(blocked.reason.contains("blocked"));
    assert_eq!(world.log, ["ask"]);

    let replies = vec![reply("no-json-here"), reply(GOOD)];
    let mut world = fake(replies, vec![Outcome::Passed]);
    let report = run(&mut world);
    assert_eq!(report.failure, None);
    assert_eq!(report.attempts, 2);
    assert_eq!(world.log, ["ask", "ask", "write", "check"]);
    compact(&world.prompts[1], "no-json-here");
}

/// The return of a malformed answer replays nothing that was sent or received before.
fn compact(back: &str, answer: &str) {
    assert!(back.starts_with("It failed at answer"), "{back}");
    let end = format!("{AGAIN}\n{SENTENCE}");
    assert!(back.ends_with(&end), "{back}");
    for replayed in ["Task:", "=== ", "1|retry", answer] {
        assert!(!back.contains(replayed), "{back}");
    }
}

/// Assembled at run time so that no scanner finds a secret in this source.
pub(crate) fn token() -> String {
    let kind = "PRIVATE";
    let body = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
    format!(
        "-----BEGIN {kind} KEY-----\n{body}\n-----END {kind} KEY-----\nghp_{body}\nAKIA{}\npassword = \"{body}\"",
        "Q3ZXCVBNMLKJHGF2"
    )
}

fn secret() {
    let token = token();
    // The secret stands far from every line that the request speaks of.
    let held = format!("retry\n{}{token}\n", "keep\n".repeat(50));
    let asked = format!("retry {token}");
    for (request, text) in [("retry", held.as_str()), (asked.as_str(), "retry\n")] {
        let mut world = fake(vec![reply(GOOD)], vec![]);
        let refused = prepare(request, &[], &[("a.txt", text)])
            .map(|prepared| delegate(&mut world, &prepared, ATTEMPTS))
            .unwrap_err();
        assert!(refused.reason.contains("secret"));
        assert!(world.prompts.is_empty());
    }
    let mut world = fake(vec![reply(GOOD), reply(OTHER)], vec![failed(&token)]);
    let report = run(&mut world);
    stopped(&world, &report, "return");
    assert_eq!(world.prompts.len(), 1);
}

/// An answer with files ends the request: nothing is written and nothing more is asked.
fn files() {
    let mut world = fake(vec![reply(MORE), reply(GOOD)], vec![]);
    let report = run(&mut world);
    let refusal = stopped(&world, &report, "files");
    let reason = "the model needs files that it was not shown: c.txt";
    assert_eq!(refusal.reason, reason);
    let next = "run do again with --files a.txt b.txt c.txt";
    assert_eq!(refusal.next, next);
    assert_eq!(world.log, ["ask"]);
    assert_eq!((report.attempts, report.spent), (1, sum(1)));
    assert!(report.checks.is_empty());
    assert_eq!(report.draft, None);

    // After a return too, every asked name joins the shown ones.
    let more = r#"{"edits":[],"files":["c.txt","src/d.txt"]}"#;
    let replies = vec![reply(GOOD), reply(more), reply(OTHER)];
    let mut world = fake(replies, vec![failed("left 1")]);
    let report = run(&mut world);
    let refusal = stopped(&world, &report, "files");
    assert!(refusal.reason.ends_with(": c.txt, src/d.txt"));
    let next = "run do again with --files a.txt b.txt c.txt src/d.txt";
    assert_eq!(refusal.next, next);
    assert_eq!(world.log, ["ask", "write", "check", "restore", "ask"]);
    assert_eq!((report.attempts, report.spent), (2, sum(2)));
    assert!(report.checks.is_empty() && report.failed.is_none());
    assert_eq!(report.draft, drafted(GOOD_DRAFT));
}

/// The last placed edit stays, whatever ends the run after it.
fn draft_last() {
    let unpaid = reply(OTHER).map(|reply| Reply {
        spent: None,
        ..reply
    });
    let lasts = [
        (reply(r#"{"edits":[]}"#), "answer"),
        (reply(MORE), "files"),
        (Err("timeout".to_owned()), "model"),
        (unpaid, "payment"),
    ];
    for (last, place) in lasts {
        let mut world = fake(vec![reply(GOOD), last], vec![failed("left 1")]);
        let report = run(&mut world);
        let refusal = stopped(&world, &report, place);
        assert_ne!(refusal.next, DRAFTED);
        if place == "payment" {
            assert_eq!(refusal.next, PAYMENT);
        }
        assert_eq!(report.draft, drafted(GOOD_DRAFT), "{place}");
    }

    // A malformed last answer keeps the earlier edit.
    let replies = vec![reply(GOOD), reply("no-json-here")];
    let mut world = fake(replies, vec![failed("left 1")]);
    let report = delegate(&mut world, &prepared(), Limits { attempts: 2 });
    let refusal = stopped(&world, &report, "answer");
    assert_eq!(refusal.next, format!("the attempts ran out: {DRAFTED}"));
    assert_eq!(report.draft, drafted(GOOD_DRAFT));

    // An edit too long for a draft leaves the advice as it was and says why.
    let lines = vec![r#""x""#; 400].join(",");
    let long = format!(r#"{{"edits":[{{"file":"a.txt","start":1,"end":1,"lines":[{lines}]}}]}}"#);
    let mut world = fake(vec![reply(&long), reply(&long)], vec![failed("left 1")]);
    let report = run(&mut world);
    assert_eq!(stopped(&world, &report, "repeat").next, OWN);
    let omitted = Err("the draft is longer than 400 lines");
    assert_eq!(report.draft, Some(omitted));

    // A passed run has none, also after a failed check.
    let outcomes = vec![failed("left 1"), Outcome::Passed];
    let mut world = fake(vec![reply(GOOD), reply(OTHER)], outcomes);
    let report = run(&mut world);
    assert_eq!((report.failure, report.draft), (None, None));
}

const MODULE: &str = "m/Module.bsl";

/// The lines of a large module with a BOM and mixed line ends; its first routine is shown,
/// so that lines 1 to 5, 14 and 15 are whole.
fn module_lines() -> Vec<String> {
    let long = format!("    // {}\r\n", "x".repeat(70_000));
    [
        "\u{feff}// Шапка\r\n",
        "\r\n",
        "Процедура Главная()\r\n",
        "    Х = 1;\n",
        "КонецПроцедуры\r\n",
        "\n",
        "Процедура Скрытая()\r\n",
        &long,
        "КонецПроцедуры\r\n",
        "\r\n",
        "Процедура Зовущая()\n",
        "    Главная();\r\n",
        "КонецПроцедуры\r\n",
        "\r\n",
        "Хвост = 1;\r\n",
    ]
    .map(str::to_owned)
    .into()
}

fn edit(start: usize, end: usize, lines: &str) -> String {
    format!(r#"{{"file":"{MODULE}","start":{start},"end":{end},"lines":{lines}}}"#)
}

/// An edit of what was not shown goes back with its lines named; insertions next to shown
/// lines and the rest of the bytes, the BOM included, come through.
fn routine_edit() {
    let mut lines = module_lines();
    let module = lines.concat();
    let whole = prepare("retry", &[], &[(MODULE, module.as_str())]).unwrap();
    let prepared = parted(&whole, &large_modules(&whole), &[main_routine()], None).unwrap();
    for part in [
        "... lines 6 to 13 are not shown\n",
        "line 12 in Зовущая: Главная();\n",
        "each with its line: Скрытая 7, ",
    ] {
        assert!(prepared.text.contains(part), "{part}: {}", prepared.text);
    }
    let edits = [
        edit(1, 0, r#"["// Новое"]"#),
        edit(4, 4, r#"["    Х = 2;"]"#),
        edit(6, 5, r#"["// после"]"#),
        edit(14, 13, r#"["// перед хвостом"]"#),
        edit(16, 15, r#"["// конец"]"#),
    ];
    let good = answer_of(&edits.join(","));
    // From the end, so that the earlier places stay.
    lines.push("// конец\r\n".to_owned());
    lines.insert(13, "// перед хвостом\r\n".to_owned());
    lines.insert(5, "// после\r\n".to_owned());
    lines[3] = "    Х = 2;\n".to_owned();
    lines[0] = "\u{feff}// Новое\r\n// Шапка\r\n".to_owned();
    let expected = lines.concat();
    for (start, end, new, reason) in [
        (12, 12, r#"["x"]"#, "lines 12 are not shown whole"),
        (7, 7, r#"["x"]"#, "lines 7 are not shown whole"),
        (5, 14, r#"["x"]"#, "lines 6 to 13 are not shown whole"),
        (8, 8, "[]", "lines 8 are not shown whole"),
        (10, 9, r#"["x"]"#, "the place before line 10 is not next"),
    ] {
        let hidden = answer_of(&edit(start, end, new));
        let replies = vec![reply(&hidden), reply(&good)];
        let mut world = fake(replies, vec![Outcome::Passed]);
        let report = delegate(&mut world, &prepared, ATTEMPTS);
        assert_eq!(report.failure, None, "{reason}");
        assert_eq!((report.attempts, report.spent), (2, sum(2)));
        assert_eq!(world.log, ["ask", "ask", "write", "check"]);
        assert_eq!(world.prompts[0], prepared.text);
        compact(&world.prompts[1], &hidden);
        let named = format!("{MODULE}: {reason}");
        assert!(world.prompts[1].contains(&named), "{}", world.prompts[1]);
        assert_eq!(report.changed[0].old, module);
        assert_eq!(report.changed[0].new, expected);
        assert_eq!(world.disk[MODULE], expected);
    }
}

/// Lines that an edit repeats keep their own endings, also when others appear between them.
fn endings() {
    let old = "a\nb\r\nc\nd\r\n";
    let prepared = prepare("retry", &[], &[(MODULE, old)]).unwrap();
    for (lines, new) in [
        (r#"["a","B","c","d"]"#, "a\nB\r\nc\nd\r\n"),
        (r#"["a","b","x","c","d"]"#, "a\nb\r\nx\r\nc\nd\r\n"),
        (r#"["a","d"]"#, "a\nd\r\n"),
        (r#"["x","a","b","c","d"]"#, "x\na\nb\r\nc\nd\r\n"),
    ] {
        let changed = apply(&prepared, &answer_of(&edit(1, 4, lines))).unwrap();
        assert_eq!(changed[0].new, new, "{lines}");
    }
}

/// The byte order mark of a module shown whole stays first, whatever replaces its first line.
fn mark() {
    let old = "\u{feff}// Шапка\r\nА = 1;\r\n";
    let prepared = prepare("retry", &[], &[(MODULE, old)]).unwrap();
    for (start, end, lines, new, drafted) in [
        (1, 1, r#"["// Новая"]"#, "// Новая\r\nА = 1;\r\n", true),
        (
            1,
            1,
            r#"["// Новая","// Шапка"]"#,
            "// Новая\r\n// Шапка\r\nА = 1;\r\n",
            true,
        ),
        (
            1,
            1,
            r#"["// Новая","\ufeff// Шапка"]"#,
            "// Новая\r\n// Шапка\r\nА = 1;\r\n",
            true,
        ),
        // The model may copy the mark into the replacement; it is still written once.
        (
            1,
            1,
            r#"["\ufeff// Новая"]"#,
            "// Новая\r\nА = 1;\r\n",
            true,
        ),
        (1, 1, "[]", "А = 1;\r\n", true),
        (2, 2, r#"["А = 2;"]"#, "// Шапка\r\nА = 2;\r\n", true),
    ] {
        let changed = apply(&prepared, &answer_of(&edit(start, end, lines))).unwrap();
        assert_eq!(changed[0].old, old);
        assert_eq!(changed[0].new, format!("\u{feff}{new}"), "{lines}");
        let draft = zodchi_community::hunks::draft(&changed);
        assert_eq!(draft.is_ok(), drafted, "{lines}");
    }
}

fn answer_of(edits: &str) -> String {
    format!(r#"{{"edits":[{edits}]}}"#)
}

/// A shown name or an unsafe one is a malformed answer: it goes back to its author.
fn files_stop() {
    for name in ["a.txt", "/c.txt", "../c.txt", "src//c.txt"] {
        let more = format!(r#"{{"edits":[],"files":["{name}"]}}"#);
        let replies = vec![reply(&more), reply(GOOD)];
        let mut world = fake(replies, vec![Outcome::Passed]);
        let report = run(&mut world);
        assert_eq!(report.failure, None, "{name}");
        assert_eq!(report.attempts, 2);
        assert_eq!(world.log, ["ask", "ask", "write", "check"]);
        compact(&world.prompts[1], &more);
    }
}

/// The first routine of a module, to change.
fn main_routine() -> zodchi_community::split::Picked {
    zodchi_community::split::Picked {
        change: vec![0],
        read: Vec::new(),
    }
}

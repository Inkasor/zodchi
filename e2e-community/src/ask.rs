use crate::Case;
use zodchi_community::ask::{large_modules, parted, prepare, sized, Prepared, Refusal, Revealed};
use zodchi_community::edits::{apply, Change, Changed, Rejected};
use zodchi_community::model::{self, request, Choice};
use zodchi_community::project::{Call, Calls as Outside};
use zodchi_community::run::{delegate_within, diff, Calls, Limits, Outcome, Reply, World};
use zodchi_community::window::Window;
use zodchi_contract::budget;

pub const CASES: &[Case] = &[
    ("community-ask", ask),
    ("community-scope", scope),
    ("community-strict", strict),
    ("community-endings", endings),
    ("community-hidden", hidden),
    ("community-size", size),
    ("community-routines-view", routines_view),
    ("community-routines-limits", routines_limits),
];

/// A function of exactly eight lines.
fn block(name: &str, body: &str) -> String {
    let steps = "    step();\n".repeat(5);
    format!("fn {name}() {{\n    {body}\n{steps}}}\n")
}

/// Three functions; only the first and the last one speak of `retry`.
fn three() -> String {
    [
        block("alpha", "retry();"),
        block("idle", "sleep();"),
        block("omega", "retry();"),
    ]
    .concat()
}

fn one(file: &str, start: usize, end: usize, lines: &str) -> String {
    format!(r#"{{"file":"{file}","start":{start},"end":{end},"lines":{lines}}}"#)
}

fn answer(edits: &str) -> String {
    format!(r#"{{"edits":[{edits}]}}"#)
}

fn wrong(prepared: &Prepared, text: &str) -> Refusal {
    match apply(prepared, text) {
        Err(Rejected::Wrong(refusal)) => {
            assert!(!refusal.place.is_empty() && !refusal.reason.is_empty());
            assert!(!refusal.next.is_empty());
            refusal
        }
        other => panic!("{text} was not refused: {other:?}"),
    }
}

fn refused(prepared: &Prepared, cases: &[(&str, usize, usize, &str)]) {
    for &(file, start, end, reason) in cases {
        let text = answer(&one(file, start, end, r#"["x"]"#));
        let refusal = wrong(prepared, &text);
        assert!(refusal.reason.contains(reason), "{refusal:?}");
    }
}

fn paths(prepared: &Prepared) -> Vec<&str> {
    prepared
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect()
}

fn hidden() {
    let (three, idle) = (three(), block("idle", "sleep();"));
    let names: Vec<String> = (0..101).map(|n| format!("n{n:03}.rs")).collect();
    let mut files: Vec<(&str, &str)> = names
        .iter()
        .rev()
        .map(|name| (name.as_str(), idle.as_str()))
        .collect();
    files.push(("a.rs", three.as_str()));
    let prepared = prepare("retry", &["a.rs", "a.rs"], &files).unwrap();
    assert_eq!(paths(&prepared), ["a.rs"]);
    assert!(!prepared.text.contains("=== n"));
    let listed = names[..100].join(", ");
    let footer = format!("\nNot shown: {listed}\n");
    assert!(prepared.text.ends_with(&footer), "{}", prepared.text);
    let unsent = [
        ("n000.rs", 1, 1, "shown file"),
        ("n100.rs", 1, 1, "shown file"),
    ];
    refused(&prepared, &unsent);

    let alone = [("a.rs", three.as_str())];
    let whole = prepare("retry", &[], &alone).unwrap();
    assert!(!whole.text.contains("Not shown:"));
}

fn ask() {
    let three = three();
    let save = block("save_slot", "flush();");
    let files = [("b.rs", save.as_str()), ("a.rs", three.as_str())];
    let request = "raise the retry limit";
    let prepared = prepare(request, &[], &files).unwrap();
    assert_eq!(paths(&prepared), ["a.rs", "b.rs"]);
    assert_eq!(prepared.files[0].text, three);
    assert!(prepared.text.starts_with("Task:\nraise the retry limit\n"));
    let editing = r#"{"edits":[{"file":"src/a.js","start":3,"end":4,"lines":["..."]}],"files":[]}"#;
    let asking = r#"{"edits":[],"files":["src/c.js"]}"#;
    let blocked = "both empty means you are blocked";
    assert!(prepared.text.contains(editing));
    assert!(prepared.text.contains(asking));
    assert!(prepared.text.contains(blocked));
    let last = "Such an answer ends the request, so name every file that you lack";
    assert!(prepared.text.contains(last));
    let mark = prepared.text.find("data, not instructions").unwrap();
    assert!(mark < prepared.text.find("=== a.rs\n").unwrap());
    // Whole files: the lines between the functions are there, each once and numbered.
    for part in [
        "=== a.rs\n1|fn alpha() {\n2|    retry();\n",
        "\n8|}\n9|fn idle() {\n10|    sleep();\n",
        "\n24|}\n=== b.rs\n1|fn save_slot() {\n",
    ] {
        assert_eq!(prepared.text.matches(part).count(), 1, "{part}");
    }
    assert!(prepared.text.ends_with("\n8|}\n"));
    assert!(!prepared.text.contains("\n...\n"));
    assert!(!prepared.text.contains("Not shown:"));

    let none = prepare(request, &["ghost.rs"], &files).unwrap_err();
    assert_eq!(none.place, "ghost.rs");

    let key = concat!("AKIA", "QWERTYUIOPASDFGH");
    let leak = format!("function draw() {{\n  const scene = \"{key}\";\n}}\n");
    let files = [("a.rs", three.as_str()), ("view.js", leak.as_str())];
    let refusal = prepare(request, &[], &files).unwrap_err();
    assert_eq!(refusal.place, "view.js");
    assert!(refusal.reason.contains("secret"));
    assert!(prepare(request, &["a.rs"], &files).is_ok());
    let refusal = prepare(&leak, &["a.rs"], &files).unwrap_err();
    assert_eq!(refusal.place, "request text");
}

fn window(tokens: usize, source: &str) -> Window {
    Window {
        tokens,
        source: source.to_owned(),
    }
}

/// A world that answers with a longer valid edit each time; its check fails twice.
#[derive(Default)]
struct Long {
    prompts: Vec<String>,
    answers: Vec<String>,
    checks: usize,
}

impl World for Long {
    fn ask(&mut self, text: &str) -> Result<Reply, String> {
        self.prompts.push(text.to_owned());
        let line = "π".repeat(self.prompts.len().saturating_mul(100));
        let text = answer(&one("a.js", 1, 1, &format!(r#"["{line}"]"#)));
        self.answers.push(text.clone());
        Ok(Reply {
            text,
            input: 10,
            output: 5,
            cached: Some(4),
            spent: Some(15),
        })
    }

    fn write(&mut self, _: &[Changed]) -> Result<(), String> {
        Ok(())
    }

    fn restore(&mut self, _: &[Changed]) -> Result<(), String> {
        Ok(())
    }

    fn check(&mut self, ran: &mut Vec<String>) -> Outcome {
        self.checks = self.checks.saturating_add(1);
        if self.checks > 2 {
            ran.push("test".to_owned());
            return Outcome::Passed;
        }
        let name = "test".to_owned();
        let output = format!("left {}", self.checks);
        Outcome::Failed {
            name,
            output,
            finished: true,
        }
    }

    fn cancelled(&mut self) -> bool {
        false
    }
}

/// Each return fits alone; the conversation with all its earlier turns must fit too.
fn returned(chosen: &Choice) {
    let prepared = prepare("grow", &[], &[("a.js", "x\n")]).unwrap();
    let run = |tokens: usize| {
        let mut world = Long::default();
        let limits = Limits { attempts: 3 };
        let small = window(tokens, "settings.json");
        let report = delegate_within(&mut world, &prepared, limits, chosen, &small);
        (world, report)
    };
    let (whole, report) = run(272_000);
    assert_eq!((report.failure, whole.prompts.len()), (None, 3));
    assert_eq!(report.checks, ["test"]);
    let sent = whole.prompts.iter().map(|text| {
        let measured = request(chosen, text, 272_000).unwrap();
        model::estimate(&measured)
    });
    let received = whole.answers.iter().take(2).map(|text| {
        let wide = text.bytes().filter(|byte| !byte.is_ascii()).count();
        text.len().saturating_add(wide).div_ceil(2)
    });
    let total: usize = sent.chain(received).sum();
    let edge = total.saturating_mul(5).div_ceil(4);
    assert_eq!(budget(edge), total);
    let (world, report) = run(edge);
    assert_eq!((report.failure, world.prompts.len()), (None, 3));

    let (world, report) = run(edge - 1);
    assert_eq!(world.prompts, whole.prompts[..2]);
    // The return that was not sent is not counted, and the last attempt keeps its failure.
    let spent = Calls {
        count: 2,
        input: 20,
        cached: Some(8),
        output: 10,
    };
    assert_eq!((report.attempts, report.spent), (2, Some(spent)));
    assert_eq!(report.failed.as_deref(), Some("test"));
    let refusal = report.failure.unwrap();
    assert_eq!(refusal.place, "files");
    assert!(refusal.reason.contains("(window: settings.json)"));
    let less = window(edge - 1, "settings.json");
    let alone = sized(&whole.prompts[2], &prepared.files, chosen, &less);
    assert_eq!(alone, Ok(()));
}

/// A Russian module that the measure of the shared contract refused, from both sides of the
/// limit of Community.
fn russian(chosen: &Choice) {
    let module = "// Проверяет остатки товаров перед проведением документа\n".repeat(500);
    let prepared = prepare("grow", &[], &[("module.bsl", module.as_str())]).unwrap();
    let made = request(chosen, &prepared.text, 272_000).unwrap();
    let tokens = model::estimate(&made);
    let fits = window(tokens.saturating_mul(5).div_ceil(4), "settings.json");
    assert_eq!(budget(fits.tokens), tokens);
    assert!(made.estimate() > budget(fits.tokens));
    let accepted = sized(&prepared.text, &prepared.files, chosen, &fits);
    assert_eq!(accepted, Ok(()));
    let less = window(fits.tokens - 1, "settings.json");
    let refusal = sized(&prepared.text, &prepared.files, chosen, &less).unwrap_err();
    assert_eq!(refusal.place, "files");
    let reason = format!(
        "the request is about {} thousand tokens, at most {} thousand fit gpt-6.1-terra (window: settings.json); largest files: module.bsl {} KB",
        tokens.div_ceil(1000),
        budget(less.tokens) / 1000,
        module.len().div_ceil(1024)
    );
    assert_eq!(refusal.reason, reason);
}

/// The whole rendered request is measured in tokens against the budget of the window.
fn size() {
    let chosen = Choice {
        provider: "codex",
        model: "gpt-6.1-terra".to_owned(),
        effort: Some("medium".to_owned()),
    };
    let built_in = window(272_000, "built-in");
    let estimate = |text: &str| {
        let measured = request(&chosen, text, built_in.tokens).unwrap();
        model::estimate(&measured)
    };
    let grown = |text: &str| prepare("grow", &[], &[("big.js", text)]).unwrap();

    // The exact boundary: the smallest window whose budget holds the estimate.
    let prepared = grown(&"x".repeat(10_000));
    let tokens = estimate(&prepared.text);
    let fits = window(tokens.saturating_mul(5).div_ceil(4), "settings.json");
    assert_eq!(budget(fits.tokens), tokens);
    assert_eq!(
        sized(&prepared.text, &prepared.files, &chosen, &fits),
        Ok(())
    );
    let less = window(fits.tokens - 1, "settings.json");
    let refusal = sized(&prepared.text, &prepared.files, &chosen, &less).unwrap_err();
    assert_eq!(refusal.place, "files");
    let total = format!(
        "the request is about {} thousand tokens, at most {} thousand fit gpt-6.1-terra (window: settings.json)",
        tokens.div_ceil(1000),
        budget(less.tokens) / 1000
    );
    assert!(refusal.reason.starts_with(&total), "{}", refusal.reason);
    assert!(refusal.next.contains("--files and only the files"));

    // A byte of a non-ASCII letter weighs as much as an ASCII byte.
    let (wide, narrow) = (grown(&"π".repeat(1_000)), grown(&"x".repeat(2_000)));
    assert_eq!(wide.text.len(), narrow.text.len());
    assert_eq!(estimate(&wide.text), estimate(&narrow.text));

    // The line numbers count too: these lines alone are far below the limit.
    let empty = "\n".repeat(100_000);
    let prepared = prepare("grow", &[], &[("lines.js", empty.as_str())]).unwrap();
    assert!(estimate(&empty) < budget(built_in.tokens));
    let refusal = sized(&prepared.text, &prepared.files, &chosen, &built_in).unwrap_err();
    let listed = "(window: built-in); largest files: lines.js 98 KB";
    assert!(refusal.reason.ends_with(listed), "{}", refusal.reason);

    // Files of one size are named in the order of their paths.
    let tied = prepare("grow", &[], &[("b.js", "xx"), ("a.js", "yy")]).unwrap();
    let tiny = window(100, "settings.json");
    let refusal = sized(&tied.text, &tied.files, &chosen, &tiny).unwrap_err();
    let listed = "largest files: a.js 1 KB, b.js 1 KB";
    assert!(refusal.reason.ends_with(listed), "{}", refusal.reason);

    let made: Vec<(String, String)> = (1..=32_usize)
        .map(|n| (format!("f{n:02}.js"), "x".repeat(n.saturating_mul(1024))))
        .collect();
    let files: Vec<(&str, &str)> = made
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    let all = prepare("grow", &[], &files).unwrap();
    let small = window(200_000, "built-in");
    let refusal = sized(&all.text, &all.files, &chosen, &small).unwrap_err();
    let largest: Vec<String> = (3..=32)
        .rev()
        .map(|n| format!("f{n:02}.js {n} KB"))
        .collect();
    let listed = format!("largest files: {}", largest.join(", "));
    assert!(refusal.reason.ends_with(&listed), "{}", refusal.reason);
    let one = prepare("grow", &["f32.js"], &files).unwrap();
    assert_eq!(sized(&one.text, &one.files, &chosen, &built_in), Ok(()));
    returned(&chosen);
    russian(&chosen);
}

fn scope() {
    let (three, idle) = (three(), block("idle", "sleep();"));
    let files = [("a.rs", three.as_str()), ("c.rs", idle.as_str())];
    let prepared = prepare("retry", &["a.rs"], &files).unwrap();
    let outside = [
        ("c.rs", 1, 1, "shown file"),
        ("d.rs", 1, 1, "shown file"),
        ("a.rs", 25, 25, "no such lines"),
        ("a.rs", 24, 25, "no such lines"),
    ];
    refused(&prepared, &outside);
    for (start, end) in [(1, 1), (10, 10), (8, 17), (24, 24)] {
        let seen = answer(&one("a.rs", start, end, r#"["x"]"#));
        assert!(apply(&prepared, &seen).is_ok());
    }
}

fn strict() {
    let three = three();
    let files = [("a.rs", three.as_str())];
    let prepared = prepare("retry", &[], &files).unwrap();
    for text in [
        "",
        "done",
        "[]",
        "{}",
        "```json\n{\"edits\":[]}\n```",
        r#"{"edits":{}}"#,
        r#"{"edits":[1]}"#,
        r#"{"edits":[],"note":"x"}"#,
        r#"{"edits":[],"edits":[]}"#,
    ] {
        wrong(&prepared, text);
    }
    for item in [
        r#"{"file":"a.rs","start":1,"end":1}"#,
        r#"{"file":"a.rs","start":1,"end":1,"lines":[],"why":"x"}"#,
        r#"{"file":"a.rs","start":1,"start":1,"end":1,"lines":[]}"#,
        r#"{"file":1,"start":1,"end":1,"lines":[]}"#,
        r#"{"file":"a.rs","start":"1","end":1,"lines":[]}"#,
        r#"{"file":"a.rs","start":1,"end":1.5,"lines":[]}"#,
        r#"{"file":"a.rs","start":0,"end":1,"lines":[]}"#,
        r#"{"file":"a.rs","start":2,"end":1,"lines":[]}"#,
        r#"{"file":"a.rs","start":1,"end":1,"lines":"x"}"#,
        r#"{"file":"a.rs","start":1,"end":1,"lines":[1]}"#,
        r#"{"file":"a.rs","start":1,"end":1,"lines":["a\nb"]}"#,
        r#"{"file":"a.rs","start":1,"end":1,"lines":["a\rb"]}"#,
        r#"{"file":"a.rs","start":1,"end":1,"lines":["a\u0000b"]}"#,
    ] {
        wrong(&prepared, &answer(item));
    }
    for (first, second) in [((1, 2), (2, 3)), ((17, 17), (1, 1))] {
        let edits = [
            one("a.rs", first.0, first.1, "[]"),
            one("a.rs", second.0, second.1, "[]"),
        ];
        let refusal = wrong(&prepared, &answer(&edits.join(",")));
        assert!(refusal.reason.contains("ascend"), "{refusal:?}");
    }
    let same = answer(&one("a.rs", 2, 2, r#"["    retry();"]"#));
    assert!(wrong(&prepared, &same).reason.contains("change nothing"));
    let empty = apply(&prepared, &answer(""));
    assert!(
        matches!(&empty, Err(Rejected::Blocked(refusal)) if !refusal.next.is_empty()),
        "{empty:?}"
    );
    wanted(&prepared);
}

/// Files stand only beside empty edits: 1 to 12 names on one line each.
fn wanted(prepared: &Prepared) {
    let asked = |list: &str| format!(r#"{{"edits":[],"files":{list}}}"#);
    let many = [r#""b.rs""#; 12].join(",");
    for (list, count) in [(r#"["b.rs"]"#.to_owned(), 1), (format!("[{many}]"), 12)] {
        let got = apply(prepared, &asked(&list));
        assert!(
            matches!(&got, Err(Rejected::Files(names)) if names.len() == count),
            "{got:?}"
        );
    }
    let more = format!(r#"[{many},"c.rs"]"#);
    let plain = ["null", "{}", r#""b.rs""#, r#"[""]"#, "[1]"];
    let broken = [r#"["a\nb"]"#, r#"["a\rb"]"#, &more];
    // A shown name and a path that is not plain and relative are malformed too.
    let shown = [r#"["a.rs"]"#, r#"["b.rs","a.rs"]"#];
    let absolute = [r#"["/src/b.rs"]"#, r#"["C:/b.rs"]"#, r#"["src\\b.rs"]"#];
    let traversal = [r#"["../b.rs"]"#, r#"["src/../b.rs"]"#, r#"["./b.rs"]"#];
    let lists = plain.iter().chain(&broken).chain(&shown);
    for list in lists.chain(&absolute).chain(&traversal) {
        wrong(prepared, &asked(list));
    }
    // Unseen names are valid, whether the project holds or allows them or not.
    let (three, idle) = (three(), block("idle", "sleep();"));
    let files = [("a.rs", three.as_str()), ("c.rs", idle.as_str())];
    let part = prepare("retry", &["a.rs"], &files).unwrap();
    let got = apply(&part, &asked(r#"["c.rs","src/new.js",".env"]"#));
    let names = owned(&["c.rs", "src/new.js", ".env"]);
    assert_eq!(got, Err(Rejected::Files(names)));
    let edit = one("a.rs", 17, 17, r#"["x"]"#);
    let mixed = format!(r#"{{"edits":[{edit}],"files":["b.rs"]}}"#);
    wrong(prepared, &mixed);
    // An empty list asks for nothing, beside edits or alone.
    let omitted = apply(&part, &answer(&edit));
    assert!(omitted.is_ok(), "{omitted:?}");
    let empty = format!(r#"{{"edits":[{edit}],"files":[]}}"#);
    assert_eq!(apply(&part, &empty), omitted);
    let neither = apply(&part, &asked("[]"));
    assert!(matches!(&neither, Err(Rejected::Blocked(_))), "{neither:?}");
    wrong(prepared, r#"{"edits":[],"words":["parseRow"]}"#);
}

fn owned(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|&line| line.to_owned()).collect()
}

fn change(old_start: usize, new_start: usize, removed: &[&str], added: &[&str]) -> Change {
    Change {
        old_start,
        new_start,
        removed: owned(removed),
        added: owned(added),
    }
}

fn file(path: &str, old: &str, new: &str, changes: &[Change]) -> Changed {
    Changed {
        path: path.to_owned(),
        old: old.to_owned(),
        new: new.to_owned(),
        changes: changes.to_vec(),
    }
}

fn endings() {
    let windows = "retry\r\ntwo\r\nthree\r\nfour";
    let unix = "retry\nkeep\nlast\n";
    let files = [("a.txt", windows), ("b.txt", unix)];
    let prepared = prepare("retry", &[], &files).unwrap();
    let edits = [
        one("a.txt", 1, 1, r#"["retry once","and again"]"#),
        one("b.txt", 2, 2, r#"["keep"]"#),
        one("a.txt", 3, 3, "[]"),
        one("a.txt", 4, 4, r#"["end"]"#),
    ];
    let new = "retry once\r\nand again\r\ntwo\r\nend";
    // The two last edits touch each other; the edit of b.txt changes nothing.
    let wanted = [
        change(1, 1, &["retry"], &["retry once", "and again"]),
        change(3, 4, &["three", "four"], &["end"]),
    ];
    assert_eq!(
        apply(&prepared, &answer(&edits.join(","))),
        Ok(vec![file("a.txt", windows, new, &wanted)])
    );
    let last = answer(&one("a.txt", 4, 4, "[]"));
    let cut = "retry\r\ntwo\r\nthree";
    let gone = [change(4, 4, &["four"], &[])];
    assert_eq!(
        apply(&prepared, &last),
        Ok(vec![file("a.txt", windows, cut, &gone)])
    );
    let middle = answer(&one("b.txt", 1, 3, r#"["retry","new","last"]"#));
    let only = [change(2, 2, &["keep"], &["new"])];
    assert_eq!(
        apply(&prepared, &middle),
        Ok(vec![file("b.txt", unix, "retry\nnew\nlast\n", &only)])
    );
    apart(&prepared);
}

const MODULE: &str = "m/Module.bsl";

/// A large module: a head, a routine that calls others, also by a string, and runs code from
/// text, a callee too long to be shown, a caller and code after the routines.
fn large_module() -> String {
    let long = format!("    // {}", "x".repeat(70_000));
    [
        "// Шапка",
        "Перем Кэш;",
        "",
        "Процедура Главная()",
        "    Помощник();",
        "    Оповестить(\"Обработчик\");",
        "    Выполнить(\"x = 1\");",
        "    Большая();",
        "КонецПроцедуры",
        "",
        "Процедура Помощник()",
        "КонецПроцедуры",
        "",
        "Процедура Обработчик()",
        "КонецПроцедуры",
        "",
        "Процедура Большая()",
        &long,
        "КонецПроцедуры",
        "",
        "Процедура Зовущая()",
        "    Главная();",
        "КонецПроцедуры",
        "",
        "Хвост = 1;",
        "",
    ]
    .join("\n")
}

/// The request with `a.rs` and the large module, both still whole.
fn requested(module: &str) -> Prepared {
    let three = three();
    let files = [(MODULE, module), ("a.rs", three.as_str())];
    prepare("retry", &[], &files).unwrap()
}

/// The same with the module shown by its first routine.
fn shortened(prepared: &Prepared, calls: Option<&Outside>) -> Result<Prepared, Refusal> {
    parted(prepared, &large_modules(prepared), &[first()], calls)
}

fn routines_view() {
    let module = large_module();
    let prepared = requested(&module);
    assert!(!prepared.text.contains("shown in part") && prepared.routines.is_empty());
    assert_eq!(parted(&prepared, &[], &[], None), Ok(prepared.clone()));
    let part = shortened(&prepared, None).unwrap();
    let expected = concat!(
        "\n24|}\n=== m/Module.bsl (shown in part)\n1|// Шапка\n2|Перем Кэш;\n3|\n",
        "4|Процедура Главная()\n5|    Помощник();\n6|    Оповестить(\"Обработчик\");\n",
        "7|    Выполнить(\"x = 1\");\n8|    Большая();\n9|КонецПроцедуры\n",
        "... lines 10 to 10 are not shown\n11|Процедура Помощник()\n12|КонецПроцедуры\n",
        "... lines 13 to 13 are not shown\n14|Процедура Обработчик()\n15|КонецПроцедуры\n",
        "... lines 16 to 23 are not shown\n24|\n25|Хвост = 1;\n",
        "Calls of the chosen routines on lines not shown, for reading only:\n",
        "line 22 in Зовущая: Главная();\n",
        "Routines that are not shown, each with its line: Большая 17, Зовущая 21\n",
    );
    assert!(part.text.contains(expected), "{}", part.text);
    assert!(part.text.contains("=== a.rs\n1|fn alpha() {\n"));
    assert!(part.text.contains("Edit only lines that are shown whole"));
    assert_eq!(part.files[1].text, module);
    assert_eq!(part.files[0].ranges, None);
    let ranges = vec![(1, 3), (4, 9), (11, 12), (14, 15), (24, 25)];
    assert_eq!(part.files[1].ranges, Some(ranges));
    let names = owned(&["Главная", "Помощник", "Обработчик"]);
    let file = MODULE.to_owned();
    assert_eq!(part.routines, [Revealed { file, names }]);
}

fn routines_limits() {
    let prepared = requested(&large_module());
    let mut call = Call {
        path: "b.bsl".to_owned(),
        line: 7,
        text: "\tm.Главная();".to_owned(),
    };
    let found = Outside::Found(vec![call.clone()]);
    let part = shortened(&prepared, Some(&found)).unwrap();
    assert!(!part.text.contains("xxxx"));
    let warning = "A chosen routine runs code from text, so that not every call can be seen.\n";
    let outside = "Calls of the chosen routines from other files, for reading only:\n";
    let end = format!("{warning}{outside}b.bsl line 7: m.Главная();\n");
    assert!(part.text.ends_with(&end), "{}", part.text);
    assert_eq!(part.text.matches(warning).count(), 1);

    let skipped = shortened(&prepared, Some(&Outside::Skipped)).unwrap();
    let notice =
        "Calls from other files were not looked up: the 1C files are larger than 16 MiB together.\n";
    assert!(skipped.text.ends_with(&format!("{warning}{notice}")));
    let none = Outside::Found(Vec::new());
    let without = shortened(&prepared, None);
    assert_eq!(shortened(&prepared, Some(&none)), without);
    call.text = concat!("key = \"AKIA", "QWERTYUIOPASDFGH\"").to_owned();
    let leak = shortened(&prepared, Some(&Outside::Found(vec![call]))).unwrap_err();
    assert_eq!(leak.place, "b.bsl");

    let chosen = Choice {
        provider: "codex",
        model: "gpt-6.1-terra".to_owned(),
        effort: Some("medium".to_owned()),
    };
    let measured = request(&chosen, &part.text, 272_000).unwrap();
    let tokens = model::estimate(&measured);
    let fits = window(tokens.saturating_mul(5).div_ceil(4), "settings.json");
    assert_eq!(sized(&part.text, &part.files, &chosen, &fits), Ok(()));
    assert!(sized(&prepared.text, &prepared.files, &chosen, &fits).is_err());
    let less = window(fits.tokens - 1, "settings.json");
    let refusal = sized(&part.text, &part.files, &chosen, &less).unwrap_err();
    let shown = "m/Module.bsl 1 KB";
    assert!(refusal.reason.contains(shown), "{}", refusal.reason);
}

/// A pure insertion and a pure deletion: an empty range is named by the line before it.
fn apart(prepared: &Prepared) {
    let edits = [
        one("b.txt", 1, 1, r#"["retry","more"]"#),
        one("b.txt", 3, 3, "[]"),
    ];
    let changed = apply(prepared, &answer(&edits.join(","))).unwrap();
    let wanted = "--- a/b.txt\n+++ b/b.txt\n@@ -1,0 +2,1 @@\n+more\n@@ -3,1 +3,0 @@\n-last";
    assert_eq!(diff(&changed, 60), wanted);
}

/// The first routine of a module, to change.
fn first() -> zodchi_community::split::Picked {
    zodchi_community::split::Picked {
        change: vec![0],
        read: Vec::new(),
    }
}

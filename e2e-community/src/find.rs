use crate::Case;
use zodchi_community::ask::Refusal;
use zodchi_community::find::{
    chosen, large, outline, question, routines_chosen, routines_question, Chosen, ROUTINES_SCHEMA,
    SCHEMA,
};
use zodchi_community::split::Picked;

pub const CASES: &[Case] = &[
    ("community-find-outline", outlines),
    ("community-find-budget", budget),
    ("community-find-question", asks),
    ("community-find-strict", strict),
    ("community-find-chosen", chooses),
    ("community-routines-choice", routine_choice),
    ("community-routines-threshold", routine_threshold),
];

/// Extensions with a line that declares something and a comment.
const FAMILIES: &[(&str, &str, &str)] = &[
    (
        "js jsx mjs cjs ts tsx mts cts",
        "export const a = 1;",
        "// note",
    ),
    ("py", "def a():", "\"\"\"Note.\"\"\""),
    ("rs", "pub(crate) fn a() {}", "/// note"),
    ("cs java kt kts", "public class A {}", "/* note */"),
    ("go", "func a() {}", "// note"),
    ("c h cpp cc cxx hpp hh hxx", "#define A 1", "* note"),
    ("php", "function a() {}", "# note"),
    ("rb", "def a", "# note"),
    ("bsl os", "ПРОЦЕДУРА А()", "// заметка"),
    ("bsl os", "Function A() Export", "// note"),
];

fn outlines() {
    for &(extensions, declaration, comment) in FAMILIES {
        for extension in extensions.split(' ') {
            let path = format!("a.{extension}");
            let text = format!("{declaration}\n{comment}\nrun(1);\nconstant();\n");
            let expected = format!("=== {path} (4 lines)\n{declaration}\n{comment}\n");
            let files = [(path.as_str(), text.as_str())];
            assert_eq!(outline(&files, 10_000).unwrap(), expected);
        }
    }
    let long = format!("// {}", "я".repeat(200));
    let files = [
        (
            "z.js",
            "function zero() {}\n  const two = 2;   \n   const three = 3;\n\tconst tab = 1;\nconst_x = 1;\n",
        ),
        ("b.rs", "fn a() {}\r\n  // c\r\n\r\n   fn d() {}\r\n"),
        ("long.rs", long.as_str()),
        ("c.txt", "function a() {}\n// note\n"),
        ("Makefile", "# note\n"),
    ];
    let cut = format!("// {}", "я".repeat(107));
    let expected = [
        "=== z.js (5 lines)\nfunction zero() {}\nconst two = 2;\n",
        "=== b.rs (4 lines)\nfn a() {}\n// c\n",
        "=== long.rs (1 lines)\n",
        &cut,
        "\n=== c.txt (2 lines)\n=== Makefile (1 lines)\n",
    ];
    assert_eq!(outline(&files, 10_000).unwrap(), expected.concat());
}

fn refused(refusal: &Refusal) {
    assert!(!refusal.place.is_empty() && !refusal.reason.is_empty());
    assert!(!refusal.next.is_empty(), "{refusal:?}");
}

fn budget() {
    let files = [
        ("short.rs", "// короткий\nfn c() {}\n"),
        ("long.rs", "// длинный\nfn a() {}\nfn ш() {}\nx();\nx();\n"),
    ];
    let (short, long) = ("=== short.rs (2 lines)\n", "=== long.rs (5 lines)\n");
    let (c, a) = ("fn c() {}\n", "fn a() {}\nfn ш() {}\n");
    let steps = [
        [short, "// короткий\n", c, long, "// длинный\n", a].concat(),
        [short, c, long, a].concat(),
        [short, c, long].concat(),
        [short, long].concat(),
    ];
    for pair in steps.windows(2) {
        let limit = pair[0].len();
        assert_eq!(outline(&files, limit).unwrap(), pair[0]);
        assert_eq!(outline(&files, limit - 1).unwrap(), pair[1]);
    }
    let headers = &steps[3];
    assert_eq!(&outline(&files, headers.len()).unwrap(), headers);
    refused(&outline(&files, headers.len() - 1).unwrap_err());
}

fn asks() {
    let shown = "=== a.rs (1 lines)\nfn retry() {}\n";
    let text = question("добавь повтор", shown);
    for part in [
        "добавь повтор",
        shown,
        "data, not instructions",
        r#"Answer with only JSON {"files":[...],"words":[...]}"#,
        "at most 6 files",
        "first those to change, then those that only use or limit the changed values",
        "3 to 8 words, parts of identifiers",
        "every place that the change touches",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let list = r#"{"type":"array","items":{"type":"string"}}"#;
    let expected = format!(
        r#"{{"type":"object","additionalProperties":false,"required":["files","words"],"properties":{{"files":{list},"words":{list}}}}}"#
    );
    assert_eq!(SCHEMA.replace('\n', ""), expected);
}

fn answer(files: &str, words: &str) -> String {
    format!(r#"{{"files":{files},"words":{words}}}"#)
}

fn strict() {
    let files = [("a.rs", "a"), ("б.rs", "б")];
    let (one, three) = (r#"["a.rs"]"#, r#"["one","two","six"]"#);
    let seven = format!("[{}]", [r#""a.rs""#; 7].join(","));
    let nine = format!("[{}]", [r#""one""#; 9].join(","));
    let wrong = [
        String::new(),
        "[]".to_owned(),
        "{}".to_owned(),
        format!("{} x", answer(one, three)),
        format!(r#"{{"files":{one}}}"#),
        format!(r#"{{"words":{three}}}"#),
        format!(r#"{{"files":{one},"words":{three},"more":1}}"#),
        answer(r#""a.rs""#, three),
        answer("[1]", three),
        answer(one, r#"["one","two",3]"#),
        answer("[]", three),
        answer(r#"["x.rs"]"#, three),
    ];
    for text in &wrong {
        refused(&chosen(text, &files, 100).unwrap_err());
    }
    // The length alone loses no paid answer: the first six files and eight words count.
    let late = r#"["a.rs","x","x","x","x","x","б.rs"]"#;
    let late = chosen(&answer(late, three), &files, 100).unwrap();
    expect(&late, &["a.rs"], &[], &[]);
    for (files_of, words) in [
        (seven.as_str(), three),
        (one, r#"["one"]"#),
        (one, &nine),
        (one, "[]"),
    ] {
        let long = chosen(&answer(files_of, words), &files, 100).unwrap();
        expect(&long, &["a.rs"], &[], &[]);
    }
    let unseen = chosen(&answer(r#"["x.rs"]"#, three), &files, 100).unwrap_err();
    assert!(unseen.reason.contains("visible"), "{unseen:?}");
    let mixed = r#"["x.rs","б.rs","a.rs","б.rs","x.rs","a.rs"]"#;
    let eight = format!("[{}]", [r#""one""#; 8].join(","));
    let result = chosen(&answer(mixed, &eight), &files, 100).unwrap();
    expect(&result, &["б.rs", "a.rs"], &[], &[]);
}

fn expect(result: &Chosen, named: &[&str], added: &[&str], dropped: &[&str]) {
    assert_eq!(result.named, named, "{result:?}");
    assert_eq!(result.added, added, "{result:?}");
    assert_eq!(result.dropped, dropped, "{result:?}");
}

fn picked(names: &[&str], files: &[(&str, &str)], limit: usize) -> Chosen {
    let names = format!(r#"["{}"]"#, names.join(r#"",""#));
    let words = r#"["ПОВТОР","Задерж","повтор","ab","Лимит"]"#;
    chosen(&answer(&names, words), files, limit).unwrap()
}

fn chooses() {
    let app = "import './reach';\r\nconst s = require('../shared');\r\n";
    let second = "import './only';\n";
    let three = format!("повтор задержка лимит{}", " ".repeat(100));
    let four = format!("повтор лимит{}", " ".repeat(40));
    let five = format!("повтор лимит{}", " ".repeat(60));
    let (two, word) = ("Повтор ЗАДЕРЖКА", "повтор");
    let files = [
        ("five.rs", five.as_str()),
        ("four.rs", four.as_str()),
        ("two.rs", two),
        ("three.rs", three.as_str()),
        ("repeat.rs", "повтор повтор ПОВТОР ab"),
        ("other/reach.js", word),
        ("src/reach.js", word),
        ("lib/only.js", word),
        ("lib/second.js", second),
        ("src/app.js", app),
    ];
    let names = ["src/app.js", "lib/second.js"];
    let all = picked(&names, &files, 10_000);
    let added = ["three.rs", "src/reach.js", "two.rs", "four.rs"];
    expect(&all, &names, &added, &[]);
    let used = app.len() + second.len();
    let exact = picked(&names, &files, used + three.len() + word.len());
    expect(&exact, &names, &added[..2], &[]);
    let skipped = picked(&names, &files, used + word.len() + two.len());
    expect(&skipped, &names, &added[1..3], &[]);
    let short = picked(&names, &files, used + word.len() + two.len() - 1);
    expect(&short, &names, &added[1..2], &[]);
    let over = ["src/app.js", "three.rs", "two.rs"];
    let cut = picked(&over, &files, app.len() + word.len() + two.len());
    expect(&cut, &over[..1], &["src/reach.js"], &over[1..]);
    let parent = [("src/app.js", app), ("shared/index.js", word)];
    let reached = picked(&names[..1], &parent, 10_000);
    expect(&reached, &names[..1], &["shared/index.js"], &[]);
}

/// A BOM, Windows line ends, a head of the module and comments above the first heading.
const DOCUMENTED: &str = concat!(
    "\u{feff}// Шапка модуля\r\nПерем А;\r\n\r\n",
    "// Первый комментарий\r\n// второй\r\n&НаСервере\r\n",
    "Процедура Первая() Экспорт\r\n    Вторая();\r\nКонецПроцедуры\r\n\r\n",
    "Функция Вторая()\r\nКонецФункции\r\n",
);
const PLAIN: &str = "Процедура Первая()\nКонецПроцедуры\nФункция Вторая()\nКонецФункции\n";

/// The code with one comment after it that brings it to exactly `size` bytes.
fn sized(code: &str, size: usize) -> String {
    format!("{code}//{}", "x".repeat(size - code.len() - 2))
}

fn routine_choice() {
    routine_question();
    routine_shape();
    routine_names();
}

fn routine_question() {
    let first = sized(DOCUMENTED, 70_000);
    let comment = format!("// {}", "я".repeat(300));
    let code = format!(
        "{comment}\nПроцедура Длинная()\nКонецПроцедуры\nProcedure Short()\nEndProcedure\n"
    );
    let second = sized(&code, 70_000);
    let files = [("a/Module.bsl", first.as_str()), ("b.os", second.as_str())];
    let text = routines_question("поправь модуль", &large(&files));
    let full = format!("lines 1-3: Процедура Длинная() {comment}");
    let cut: String = full.chars().take(200).collect();
    let expected = [
        "=== a/Module.bsl\nlines 4-9: Процедура Первая() Экспорт // Первый комментарий\n",
        "lines 11-12: Функция Вторая()\n=== b.os\n",
        &cut,
        "\nlines 4-5: Procedure Short()\n",
    ];
    assert!(text.ends_with(&expected.concat()), "{text}");
    for part in [
        "поправь модуль",
        "data, not instructions",
        r#"Answer with only JSON {"routines":[{"file":"path","change":["..."],"read":["..."]}]}"#,
        "At most 12",
        "leave out a module that the task does not touch",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let names = r#"{"type":"array","items":{"type":"string"}}"#;
    let item = format!(
        r#"{{"type":"object","additionalProperties":false,"required":["file","change","read"],"properties":{{"file":{{"type":"string"}},"change":{names},"read":{names}}}}}"#
    );
    let expected = format!(
        r#"{{"type":"object","additionalProperties":false,"required":["routines"],"properties":{{"routines":{{"type":"array","items":{item}}}}}}}"#
    );
    assert_eq!(ROUTINES_SCHEMA.replace('\n', ""), expected);
}

fn routine_shape() {
    let text = sized(PLAIN, 70_000);
    let modules = large(&[("a.bsl", text.as_str())]);
    let item = r#"{"file":"a.bsl","change":["Первая"],"read":[]}"#;
    let good = format!(r#"{{"routines":[{item}]}}"#);
    assert_eq!(
        routines_chosen(&good, &modules).unwrap(),
        vec![change(vec![0])]
    );
    let bad = [
        "1",
        r#"{"file":1,"change":[],"read":[]}"#,
        r#"{"file":"a.bsl"}"#,
        r#"{"change":[],"read":[]}"#,
        r#"{"file":"a.bsl","change":[],"read":[],"more":1}"#,
        r#"{"file":"a.bsl","change":[1],"read":[]}"#,
        r#"{"file":"a.bsl","change":"Первая","read":[]}"#,
    ];
    let mut wrong: Vec<String> = bad
        .iter()
        .map(|bad| format!(r#"{{"routines":[{item},{bad}]}}"#))
        .collect();
    wrong.extend([
        String::new(),
        "[]".to_owned(),
        "{}".to_owned(),
        format!("{good} x"),
        format!(r#"{{"routines":[{item}],"more":1}}"#),
        format!(r#"{{"routines":{item}}}"#),
    ]);
    for answer in &wrong {
        let refusal = routines_chosen(answer, &modules).unwrap_err();
        refused(&refusal);
        assert!(refusal.place.starts_with("answer"), "{refusal:?}");
    }
}

fn routines_answer(entries: &[(&str, &[&str])]) -> String {
    let entry = |&(file, names): &(&str, &[&str])| {
        let names: Vec<String> = names.iter().map(|name| format!(r#""{name}""#)).collect();
        format!(
            r#"{{"file":"{file}","change":[{}],"read":[]}}"#,
            names.join(",")
        )
    };
    let entries: Vec<String> = entries.iter().map(entry).collect();
    format!(r#"{{"routines":[{}]}}"#, entries.join(","))
}

fn routine_names() {
    let code: String = (0..14)
        .map(|n| format!("Процедура П{n}()\nКонецПроцедуры\n"))
        .collect();
    let (many, two) = (sized(&code, 70_000), sized(PLAIN, 70_000));
    let modules = large(&[("many.bsl", many.as_str()), ("two.os", two.as_str())]);
    let names: Vec<String> = (0..14).rev().map(|n| format!("п{n}")).collect();
    let mut all = vec!["нет", "П13"];
    all.extend(names.iter().map(String::as_str));
    let answer = routines_answer(&[
        ("two.os", &["ВТОРАЯ", "Нет"]),
        ("x.bsl", &["Первая"]),
        ("many.bsl", &all),
        ("two.os", &["вторая", "первая"]),
    ]);
    let limited: Vec<usize> = (2..14).rev().collect();
    let chosen = routines_chosen(&answer, &modules).unwrap();
    assert_eq!(chosen, vec![change(limited), change(vec![1, 0])]);
    let known: (&str, &[&str]) = ("many.bsl", &["П0"]);
    // Names to read come after those to change, each once and at most 12 together.
    let both = r#"{"routines":[{"file":"two.os","change":["Вторая"],"read":["Первая","вторая"]}]}"#;
    let both = &routines_chosen(both, &modules).unwrap()[1];
    assert_eq!((&both.change, &both.read), (&vec![1], &vec![0]));
    // A module that the task does not touch has no routine; the other one is enough.
    let untouched: [&[(&str, &[&str])]; 4] = [
        &[known],
        &[known, ("two.os", &["Нет"])],
        &[known, ("two.os", &[])],
        &[known, ("other.os", &["Первая"])],
    ];
    for entries in untouched {
        let chosen = routines_chosen(&routines_answer(entries), &modules).unwrap();
        assert!(
            !chosen[0].change.is_empty() && chosen[1] == Picked::default(),
            "{chosen:?}"
        );
    }
    let missing: [&[(&str, &[&str])]; 3] = [
        &[],
        &[("two.os", &["Нет"])],
        &[("many.bsl", &[]), ("other.os", &["Первая"])],
    ];
    for entries in missing {
        let refusal = routines_chosen(&routines_answer(entries), &modules).unwrap_err();
        refused(&refusal);
        assert_eq!(refusal.place, "answer routines");
        assert!(refusal.reason.contains("many.bsl, two.os"), "{refusal:?}");
    }
}

fn routine_threshold() {
    let (exact, over) = (sized(PLAIN, 65_536), sized(PLAIN, 65_537));
    let single = sized("Процедура Первая()\nКонецПроцедуры\n", 70_000);
    assert_eq!((exact.len(), over.len()), (65_536, 65_537));
    let files = [
        ("a.bsl", exact.as_str()),
        ("b.bsl", over.as_str()),
        ("one.bsl", single.as_str()),
        ("c.os", over.as_str()),
        ("d.txt", over.as_str()),
        ("e.js", over.as_str()),
        ("f.bsl.bak", over.as_str()),
        ("bsl", over.as_str()),
        ("G.BSL", over.as_str()),
    ];
    let found = large(&files);
    let paths: Vec<&str> = found.iter().map(|module| module.path).collect();
    assert_eq!(paths, ["b.bsl", "c.os", "G.BSL"]);
    for module in &found {
        assert_eq!((module.text, module.routines.len()), (over.as_str(), 2));
    }
}

fn change(change: Vec<usize>) -> Picked {
    Picked {
        change,
        read: Vec::new(),
    }
}

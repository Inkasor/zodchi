//! A two-control form. The project check measures it; only Community sees both runs.
use crate::command::{recorded, Site};
use crate::host::runner;
use crate::Case;
use std::cell::RefCell;
use std::fs;
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use zodchi_community::command::{execute, Mode};

pub const CASES: &[Case] = &[
    ("community-slider-patch", patch),
    ("community-slider-repair", repair),
    ("community-slider-reset", reset),
    ("community-slider-missing", missing),
    ("community-slider-observer", observer),
    ("community-defaults-stream", stream),
];

const PAGE: &str = include_str!("../fixtures/controls.html");

fn wired() -> String {
    PAGE.replace("type=button", "type=reset")
}

fn fixed() -> String {
    wired().replace("0.05", "0.01")
}

fn rounded() -> String {
    wired().replace("0.38", ".4").replace("0.78", ".8")
}

/// Portable Rust project check for this exact markup, not a browser or a general HTML parser.
/// Both ranges span 0..1; use integer hundredths and break ties toward the larger value.
/// There are no expected defaults here, and a mismatch still exits successfully.
pub(crate) fn observe() -> io::Result<ExitCode> {
    let html = fs::read_to_string("index.html")?;
    let mut rows = Vec::new();
    for line in html.lines().filter(|line| line.starts_with("<input ")) {
        let attr = |key: &str| {
            line.trim_end_matches('>')
                .split_whitespace()
                .find_map(|word| word.strip_prefix(key))
                .unwrap()
        };
        let name = attr("name=");
        let cents = |key| (attr(key).parse::<f64>().unwrap() * 100.0).round() as u32;
        let (initial, step) = (cents("value="), cents("step="));
        let read = |n: u32| ((n + step / 2) / step * step).min(100);
        let readback = read(initial);
        let moved = read(0);
        assert_ne!(readback, moved);
        let reset = if html.contains("<button type=reset>") {
            read(initial)
        } else {
            moved
        };
        let number = |n| f64::from(n) / 100.0;
        rows.push(format!(
            r#""{name}":{{"initial":{},"readback":{},"reset":{}}}"#,
            number(initial),
            number(readback),
            number(reset)
        ));
    }
    let report = format!("{{{}}}", rows.join(","));
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("trace")?,
        "{report}"
    )?;
    writeln!(io::stdout(), "{report}")?;
    Ok(ExitCode::SUCCESS)
}

fn site(html: &str) -> Site {
    with_check(html, "observe")
}

fn with_check(html: &str, mode: &str) -> Site {
    let site = Site::new("eof");
    let program = runner().0;
    let profile = format!(
        r#"{{"version":1,"name":"site","files":["index.html"],"checks":[{{"name":"controls","argv":["{program}","--child","{mode}"],"timeoutMs":60000,"compare":"defaults"}}]}}"#
    );
    site.put("project/.zodchi/profiles/site.json", &profile);
    site.put("project/index.html", html);
    site
}

fn change(before: &str, after: &str) -> String {
    let mut text = "*** Begin Patch\n*** Update File: index.html\n@@\n".to_owned();
    for (sign, page) in [('-', before), ('+', after)] {
        for line in page.lines() {
            text.push_str(&format!("{sign}{line}\n"));
        }
    }
    text + "*** End Patch\n"
}

fn direct(site: &Site, after: &str, error: Option<&str>) -> String {
    let task = site.task(Mode::Patch);
    let before = site.read("index.html");
    let patch = change(&before, after);
    let prompts = RefCell::default();
    let setup = recorded(site, &[], &prompts);
    let (answer, code) = execute(&task, &mut patch.as_bytes(), &AtomicBool::new(false), setup);
    if let Some(reason) = error {
        assert_eq!(code, 1, "{answer}");
        assert_eq!(answer["place"], "controls", "{answer}");
        assert_eq!(answer["state"], "unchanged");
        assert!(
            answer["reason"].as_str().unwrap().contains(reason),
            "{answer}"
        );
        assert_eq!(site.read("index.html"), before);
    } else {
        assert_eq!(code, 0, "{answer}");
        assert_eq!(answer["checks"][0], "controls");
        assert_eq!(site.read("index.html"), after);
    }
    answer.to_string()
}

fn patch() {
    let site = site(PAGE);
    let wrong = direct(&site, &wired(), Some("readback"));
    for n in ["0.38", "0.78", "0.4", "0.8"] {
        assert!(wrong.contains(n), "{wrong}");
    }
    direct(&site, &rounded(), Some("initial"));
    direct(&site, &fixed(), None);
    let trace = site.read("trace");
    let rows: Vec<_> = trace.lines().collect();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0], rows[2]);
    assert_eq!(rows[0], rows[4]);
    assert!(rows[0].contains(r#""left":{"initial":0.38,"readback":0.4,"reset":0}"#));
    assert!(rows[1].contains(r#""right":{"initial":0.78,"readback":0.8,"reset":0.8}"#));
    assert!(rows[3].contains(r#""left":{"initial":0.4,"readback":0.4,"reset":0.4}"#));
    assert!(rows[5].contains(r#""right":{"initial":0.78,"readback":0.78,"reset":0.78}"#));
    // A fine step cannot excuse changed defaults. A different exact grid is fine.
    direct(&site, &rounded().replace("0.05", "0.01"), Some("initial"));
    direct(&site, &fixed().replace("0.01", "0.02"), None);
}

fn repair() {
    let site = site(PAGE);
    let mut task = site.task(Mode::Do);
    task.request = "Make Reset work".into();
    let edit = |page: &str| {
        let lines: Vec<_> = page.lines().collect();
        format!(r#"{{"edits":[{{"file":"index.html","start":1,"end":5,"lines":{lines:?}}}]}}"#)
    };
    let replies = [edit(&wired()), edit(&rounded()), edit(&fixed())];
    let texts = replies.each_ref().map(String::as_str);
    let prompts = RefCell::default();
    let setup = recorded(&site, &texts, &prompts);
    let (answer, code) = execute(&task, &mut io::empty(), &AtomicBool::new(false), setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["attempts"], 3);
    assert_eq!(answer["checks"][0], "controls");
    assert_eq!(site.read("index.html"), fixed());
    assert_eq!(site.read("trace").lines().count(), 4);
    let prompts = prompts.into_inner();
    assert!(prompts[1].contains("readback"), "{}", prompts[1]);
    assert!(prompts[2].contains("initial"), "{}", prompts[2]);
    for reply in &prompts[1..] {
        assert!(reply.contains("0.38") && reply.contains("0.78"), "{reply}");
    }
}

fn reset() {
    let original = fixed().replace("0.38", "0.27").replace("0.78", "0.61");
    let site = site(&original);
    direct(
        &site,
        &original.replace("type=reset", "type=button"),
        Some("reset"),
    );
    direct(&site, &original.replace("0.61", "0.63"), Some("right"));
    direct(&site, &original.replace("Reset", "Restore"), None);
}

fn missing() {
    let site = site(PAGE);
    direct(
        &site,
        &fixed().replace("name=right", "name=other"),
        Some("right"),
    );
    direct(
        &site,
        &fixed().replace("name=right", "name=left"),
        Some("invalid"),
    );
}

fn observer() {
    let site = site("<form></form>\n");
    let task = site.task(Mode::Do);
    let prompts = RefCell::default();
    let setup = recorded(&site, &[], &prompts);
    let (answer, code) = execute(&task, &mut io::empty(), &AtomicBool::new(false), setup);
    assert_eq!(code, 1, "{answer}");
    assert_eq!(answer["place"], "baseline", "{answer}");
    assert_eq!(answer["attempts"], 0);
    assert!(prompts.into_inner().is_empty());
    assert_eq!(site.read("trace"), "{}\n");
    assert_eq!(site.read("index.html"), "<form></form>\n");
}

/// Isolate the three comparisons: a browser would usually round both reads alike.
/// Even a valid JSON tail must not pass when the observer exceeded its output limit.
fn stream() {
    let ok = r#"{"sample":{"initial":3,"readback":3,"reset":3}}"#;
    let site = with_check(ok, "readings");
    for field in ["initial", "readback", "reset"] {
        let wrong = ok.replace(&format!(r#""{field}":3"#), &format!(r#""{field}":4"#));
        direct(&site, &wrong, Some("sample"));
    }
    for invalid in [
        ok.replace(r#","reset":3"#, ""),
        ok.replace(r#""initial":3"#, r#""initial":null"#),
        ok.replace("sample", "not a key"),
        format!("{}{ok}", " ".repeat(70_000)),
    ] {
        direct(&site, &invalid, Some("invalid"));
    }
    direct(&site, &format!(" {ok}"), None);
}

pub(crate) fn readings() -> io::Result<ExitCode> {
    io::stdout().write_all(&fs::read("index.html")?)?;
    Ok(ExitCode::SUCCESS)
}

use crate::Case;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use zodchi_community::ask::prepare;
use zodchi_community::edits::Changed;
use zodchi_community::model::{
    ask, built_ins, choice, codex_path, edit_role, estimate, parse_choice, reply, request, route,
    search_choice, settings, watched, Choice, Halt, Patience, Watch, VARIABLE,
};
use zodchi_community::run::{delegate, Limits, Outcome, Reply, World};
use zodchi_contract::{
    budget, window, Answer, Client, Event, Failure, FailureKind, Request, Schema, Spent, Usage,
};
use zodchi_disk::open_fleeting;

pub const CASES: &[Case] = &[
    ("community-model-choice", choices),
    ("community-model-request", requests),
    ("community-model-usage", usage),
    ("community-model-failure", failures),
    ("community-model-stop", stops),
    ("community-model-missing", missing),
    ("community-model-silence", silence),
    ("community-model-total", total),
    ("community-model-alive", alive),
    ("community-model-cancel", cancel_by_user),
];

const ANSWER: &str = r#"{"edits":[]}"#;

/// The form of every answer, written apart from the product.
const FORM: &str = r#"{
    "type": "object",
    "properties": {
        "edits": {"type": "array", "items": {
            "type": "object",
            "properties": {
                "file": {"type": "string"},
                "start": {"type": "integer"},
                "end": {"type": "integer"},
                "lines": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["file", "start", "end", "lines"],
            "additionalProperties": false
        }},
        "files": {"type": "array", "items": {"type": "string"}}
    },
    "required": ["edits", "files"],
    "additionalProperties": false
}"#;

/// A request has exactly this schema.
pub(crate) fn exact_form(schema: Option<&Schema>) {
    let expected = Schema::parse(FORM).unwrap();
    assert_eq!(schema.map(Schema::text), Some(expected.text()));
}

fn named(provider: &'static str, model: &str, effort: Option<&str>) -> Choice {
    Choice {
        provider,
        model: model.to_owned(),
        effort: effort.map(str::to_owned),
    }
}

fn answered(input: Option<u64>, output: Option<u64>) -> Answer {
    Answer {
        artifact: None,
        text: ANSWER.to_owned(),
        models: Vec::new(),
        usage: Usage {
            input,
            output,
            cached: Some(40),
            cache_write: Some(3),
            ..Usage::default()
        },
        fast: None,
        elapsed: Duration::ZERO,
    }
}

fn failed(spent: Spent) -> Failure {
    Failure {
        kind: FailureKind::Closed,
        place: "the place".to_owned(),
        reason: "the reason".to_owned(),
        next: "the next step".to_owned(),
        spent,
        usage: None,
    }
}

/// The model and the effort of one level: outside Claude Code, then inside it.
type Pair = [(&'static str, &'static str); 2];

const SIMPLE: Pair = [("gpt-6-luna", "high"), ("claude-haiku-5-5", "medium")];
const ORDINARY: Pair = [("gpt-6.1-terra", "medium"), ("claude-sonnet-5-6", "low")];
const STRONG: Pair = [("gpt-6.3-astra", "medium"), ("claude-sonnet-5-6", "low")];

fn defaults([codex, claude]: Pair, paths: &[&str]) {
    let outside = named("codex", codex.0, Some(codex.1));
    for claude_code in [None, Some("")] {
        let chosen = choice(None, claude_code, paths);
        assert_eq!(chosen, Ok(outside.clone()), "{paths:?}");
    }
    let inside = named("claude", claude.0, Some(claude.1));
    assert_eq!(choice(None, Some("1"), paths), Ok(inside), "{paths:?}");
}

fn choices() {
    for extension in "js mjs cjs jsx ts mts cts tsx py pyi JS Py".split(' ') {
        defaults(SIMPLE, &[&format!("src/a.{extension}")]);
    }
    for extension in "rs go java c RS".split(' ') {
        defaults(ORDINARY, &[&format!("src/a.{extension}")]);
    }
    for extension in "bsl os BSL Os".split(' ') {
        defaults(STRONG, &[&format!("src/a.{extension}")]);
    }
    let ignored = "html htm css scss json yaml yml toml xml svg md txt csv lock MD Json";
    for extension in ignored.split(' ') {
        let markup = format!("a.{extension}");
        defaults(ORDINARY, &[&markup]);
        defaults(SIMPLE, &[&markup, "a.py"]);
        defaults(STRONG, &["a.os", &markup]);
    }
    defaults(ORDINARY, &[]);
    defaults(ORDINARY, &["Makefile", ".gitignore", "src.js/LICENSE"]);
    defaults(SIMPLE, &["src.bsl/Makefile", "a.js"]);
    defaults(ORDINARY, &["a.js", "b.rs"]);
    defaults(ORDINARY, &["b.rs", "a.py"]);
    defaults(STRONG, &["a.bsl", "b.rs", "c.js"]);
    defaults(STRONG, &["c.js", "a.os"]);
    let overrides = [
        ("codex:gpt-x", named("codex", "gpt-x", None)),
        ("codex:gpt-x:high", named("codex", "gpt-x", Some("high"))),
        ("claude:model-y", named("claude", "model-y", None)),
        (
            "claude:model-y:low",
            named("claude", "model-y", Some("low")),
        ),
    ];
    for (value, expected) in overrides {
        for claude_code in [None, Some("1")] {
            for paths in [&["a.js"], &["a.bsl"]] {
                let chosen = choice(Some(value), claude_code, paths);
                assert_eq!(chosen, Ok(expected.clone()));
            }
        }
    }
    let refused = [
        "",
        "codex",
        "codex:",
        "claude::low",
        "codex:m:",
        "codex:m:low:x",
        "other:m",
        "Codex:m",
        ":m",
        "codex:--help",
        "claude:m:-x",
        "codex:m x",
        "claude:m:low ",
        "codex:m\u{a0}x",
        "claude:m:\tlow",
        "codex:m\0x",
        "claude:m:lo\u{7f}w",
    ];
    for value in refused {
        assert!(parse_choice(value).is_err());
        assert!(search_choice(Some(value), None).is_err());
        let refusal = choice(Some(value), Some("1"), &["a.bsl"]).unwrap_err();
        assert!(refusal.contains(VARIABLE), "{value}: {refusal}");
    }
    assert_eq!(VARIABLE, "ZODCHI_COMMUNITY_MODEL");
    routing();
}

fn routing() {
    for invalid in [
        "{",
        "[]",
        r#"{"other":"codex:m"}"#,
        r#"{"simple":null}"#,
        r#"{"search":"codex:m","strong":"claude:m:--help"}"#,
        r#"{"ordinary":"codex:m","ordinary":"claude:m"}"#,
    ] {
        assert!(settings(invalid).is_err(), "{invalid}");
    }
    let spec = "codex:gpt-6-luna:high";
    let saved = settings(r#"{"search":"claude:finder","simple":"codex:gpt-6-luna:high"}"#).unwrap();
    let simple = choice(None, None, &["a.py"]).unwrap();
    assert_eq!(search_choice(None, None), Ok(simple.clone()));
    assert_eq!(
        route("search", None, &saved, None),
        Ok((named("claude", "finder", None), "settings"))
    );
    assert_eq!(
        route("simple", None, &saved, None),
        Ok((simple.clone(), "settings"))
    );
    for role in ["search", "simple"] {
        assert_eq!(
            route(role, Some(spec), &saved, Some("1")),
            Ok((simple.clone(), "environment"))
        );
        assert!(route(role, Some("bad"), &saved, None).is_err());
    }
    let only_simple = settings(r#"{"simple":"claude:editor"}"#).unwrap();
    assert_eq!(
        route("search", None, &only_simple, None),
        Ok((simple, "default"))
    );
    for paths in [["a.js", "b.rs"], ["a.rs", "b.os"]] {
        for client in [None, Some("1")] {
            let expected = choice(None, client, &paths).unwrap();
            assert_eq!(
                route(edit_role(&paths), None, &saved, client),
                Ok((expected, "default"))
            );
        }
    }
    assert!(built_ins().iter().any(|value| value == spec));
}

/// The measure of Community, written apart from the product.
fn measured(made: &Request) -> usize {
    let parts = made.parts();
    let schema = parts.schema.as_ref();
    let schema = schema.map_or(0, |schema| schema.text().len());
    let total = parts.instructions.len() + parts.constant.len() + parts.varying.len() + schema;
    (total * 2).div_ceil(5) + 256
}

/// Every part counts by its bytes, also a constant one, and a schema may be absent.
fn counted() {
    let timeout = Duration::from_secs(900);
    let parts = zodchi_contract::Parts {
        provider: "codex".to_owned(),
        model: "gpt-x".to_owned(),
        effort: None,
        fast: false,
        web: false,
        instructions: "ab".to_owned(),
        constant: "где".to_owned(),
        varying: "xyz".to_owned(),
        schema: None,
        images: Vec::new(),
        timeout,
    };
    let limits = zodchi_contract::Limits {
        text: 100,
        images: 0,
        image_bytes: 0,
        timeout,
    };
    let made = Request::new(parts, limits).unwrap();
    // 11 bytes: two fifths of them rounded up are 5.
    assert_eq!(estimate(&made), 261);
}

fn requests() {
    counted();
    let root = open_fleeting(&std::env::temp_dir()).unwrap();
    let cancel = AtomicBool::new(false);
    let text = "Task:\nrename π\n=== a.txt\n1|retry\n";
    for chosen in [
        named("codex", "gpt-x", Some("high")),
        named("claude", "model-y", None),
    ] {
        let built_in = window(chosen.provider, &chosen.model);
        let made = request(&chosen, text, built_in).unwrap();
        assert_eq!(made.window, built_in);
        assert_eq!(request(&chosen, text, 100).unwrap().window, 100);
        assert!(estimate(&made) <= budget(built_in));
        // Every remainder of the total by five: a started token counts.
        for extra in 0..5 {
            let longer = format!("{text}{}", "a".repeat(extra));
            let made = request(&chosen, &longer, built_in).unwrap();
            assert_eq!(estimate(&made), measured(&made), "{extra}");
        }
        let parts = made.parts();
        assert_eq!(parts.provider, chosen.provider);
        assert_eq!(
            (&parts.model, &parts.effort),
            (&chosen.model, &chosen.effort)
        );
        assert_eq!(parts.varying, text);
        assert!(parts.constant.is_empty());
        let answer = "Answer with only the JSON that the text asks for.";
        let reading = "Never edit a file marked for reading only.";
        assert_eq!(parts.instructions, format!("{answer} {reading}"));
        assert!(!parts.web && !parts.fast);
        assert!(parts.images.is_empty());
        exact_form(parts.schema.as_ref());
        assert_eq!(parts.timeout, Duration::from_secs(900));
        assert_eq!(Patience::default(), patience(180_000, 900_000));
        let refusal = ask(&chosen, text, 100, &root, &[], &cancel).unwrap_err();
        assert!(refusal.starts_with("text:"), "{refusal}");
        // Too long for the model, but still built, so that it can be measured.
        let long = "a".repeat(built_in.saturating_mul(2));
        let made = request(&chosen, &long, built_in).unwrap();
        let expected = measured(&made);
        assert_eq!(estimate(&made), expected);
        assert!(expected > budget(built_in));
        // The smallest window whose budget holds this estimate.
        let fits = expected.saturating_mul(5).div_ceil(4);
        assert_eq!(budget(fits), expected);
        for small in [built_in, fits.saturating_sub(1)] {
            let refusal = ask(&chosen, &long, small, &root, &[], &cancel).unwrap_err();
            assert!(refusal.starts_with("text:"), "{refusal}");
        }
        // At the limit the request goes on to the client, which is not there.
        let refusal = ask(&chosen, &long, fits, &root, &[], &cancel).unwrap_err();
        assert!(!refusal.starts_with("text:"), "{refusal}");
    }
}

fn usage() {
    for (provider, input, spent) in [("codex", 10, 15), ("claude", 53, 58)] {
        let mapped = reply(provider, Ok(answered(Some(10), Some(5)))).unwrap();
        assert_eq!(mapped.text, ANSWER);
        assert_eq!((mapped.input, mapped.output), (input, 5));
        assert_eq!(mapped.cached, Some(40));
        assert_eq!(mapped.spent, Some(spent));
        for (input, output) in [(None, Some(5)), (Some(10), None), (None, None)] {
            let mapped = reply(provider, Ok(answered(input, output))).unwrap();
            assert_eq!(mapped.text, ANSWER);
            assert_eq!(mapped.spent, None);
        }
    }
    // Unsaid cached tokens do not make the payment unknown.
    let mut silent = answered(Some(10), Some(5));
    silent.usage.cached = None;
    let mapped = reply("codex", Ok(silent)).unwrap();
    assert_eq!((mapped.cached, mapped.spent), (None, Some(15)));
}

fn failures() {
    let unpaid = reply("codex", Err(failed(Spent::No))).unwrap_err();
    for part in ["the place", "the reason", "the next step"] {
        assert!(unpaid.contains(part), "{unpaid}");
    }
    assert!(!unpaid.contains("paid"), "{unpaid}");
    let paid = reply("codex", Err(failed(Spent::Yes))).unwrap_err();
    assert!(paid.contains("the call was paid"), "{paid}");
    let unknown = reply("claude", Err(failed(Spent::Unknown))).unwrap();
    assert_eq!((unknown.cached, unknown.spent), (None, None));
}

/// A world whose every call ends with an unknown payment.
#[derive(Default)]
struct Counting {
    asks: usize,
    writes: usize,
    checks: usize,
}

impl World for Counting {
    fn ask(&mut self, _: &str) -> Result<Reply, String> {
        self.asks = self.asks.saturating_add(1);
        reply("codex", Err(failed(Spent::Unknown)))
    }

    fn write(&mut self, _: &[Changed]) -> Result<(), String> {
        self.writes = self.writes.saturating_add(1);
        Ok(())
    }

    fn restore(&mut self, _: &[Changed]) -> Result<(), String> {
        Ok(())
    }

    fn check(&mut self, _: &mut Vec<String>) -> Outcome {
        self.checks = self.checks.saturating_add(1);
        Outcome::Passed
    }

    fn cancelled(&mut self) -> bool {
        false
    }
}

fn stops() {
    let prepared = prepare("retry", &[], &[("a.txt", "retry a\nkeep\n")]).unwrap();
    let mut world = Counting::default();
    let report = delegate(&mut world, &prepared, Limits { attempts: 3 });
    assert_eq!((world.asks, world.writes, world.checks), (1, 0, 0));
    assert_eq!((report.attempts, report.spent), (1, None));
    assert!(report.changed.is_empty());
    assert_eq!(report.failure.unwrap().place, "payment");
}

fn missing() {
    let root = open_fleeting(&std::env::temp_dir()).unwrap();
    let cancel = AtomicBool::new(false);
    assert!(codex_path(&[]).is_err());
    for chosen in [
        named("codex", "gpt-x", None),
        named("claude", "model-y", None),
    ] {
        let built_in = window(chosen.provider, &chosen.model);
        let refusal = ask(&chosen, "text", built_in, &root, &[], &cancel).unwrap_err();
        assert!(
            !refusal.is_empty() && !refusal.starts_with("text:"),
            "{refusal}"
        );
        assert!(!refusal.contains("the call was paid"), "{refusal}");
    }
}

/// A client that never answers in the time of a scenario unless the watch stops it.
const NEVER: Duration = Duration::from_secs(5);

/// A client in memory: it answers after `turn`, unless the flag of the session stops it.
struct Scripted {
    /// How often it reports an event; a silent one never does.
    pace: Option<Duration>,
    turn: Duration,
    /// What a stopped call reports about its payment.
    spent: Spent,
    asks: usize,
}

impl Client for Scripted {
    #[allow(clippy::result_large_err)]
    fn ask(
        &mut self,
        _: &Request,
        cancel: &AtomicBool,
        note: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        self.asks = self.asks.saturating_add(1);
        let started = Instant::now();
        let mut noted = started;
        while started.elapsed() < self.turn {
            if cancel.load(Ordering::SeqCst) {
                return Err(failed(self.spent));
            }
            if self.pace.is_some_and(|pace| noted.elapsed() >= pace) {
                noted = Instant::now();
                note(Event::Alive);
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(answered(Some(10), Some(5)))
    }
}

fn scripted(pace: Option<u64>, turn: Duration, spent: Spent) -> Scripted {
    Scripted {
        pace: pace.map(Duration::from_millis),
        turn,
        spent,
        asks: 0,
    }
}

fn patience(quiet: u64, total: u64) -> Patience {
    Patience {
        quiet: Duration::from_millis(quiet),
        total: Duration::from_millis(total),
    }
}

fn waited(watch: &Watch<'_>, client: &mut Scripted) -> Result<Reply, String> {
    let chosen = named("codex", "gpt-x", None);
    let made = request(&chosen, "text", 100_000).unwrap();
    watch.ask("codex", client, &made)
}

/// Silence stops a call; only a client that says it was not paid is a failed model.
fn silence() {
    let cancel = AtomicBool::new(false);
    for spent in [Spent::No, Spent::Yes, Spent::Unknown] {
        watched(patience(100, 10_000), &cancel, |watch| {
            let mut client = scripted(None, NEVER, spent);
            let result = waited(watch, &mut client);
            assert_eq!(watch.halted(), Some(Halt::Silent));
            let reason = watch.reason(Halt::Silent);
            let named = "no event of the client for 100ms";
            assert!(reason.contains(named), "{reason}");
            match result {
                Err(refusal) => {
                    assert_eq!(spent, Spent::No);
                    assert!(refusal.starts_with(&reason), "{refusal}");
                    assert!(refusal.contains("the reason"), "{refusal}");
                }
                Ok(unknown) => {
                    assert_ne!(spent, Spent::No);
                    assert_eq!(unknown.spent, None);
                }
            }
            // The stopped session is not asked again.
            let again = waited(watch, &mut client).unwrap_err();
            assert!(again.ends_with("no call was made"), "{again}");
            assert_eq!(client.asks, 1);
        });
    }
    assert!(!cancel.load(Ordering::SeqCst));
}

/// Events do not extend the total time.
fn total() {
    let cancel = AtomicBool::new(false);
    watched(patience(200, 400), &cancel, |watch| {
        let mut client = scripted(Some(20), NEVER, Spent::Unknown);
        let started = Instant::now();
        let unknown = waited(watch, &mut client).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(400));
        assert_eq!(unknown.spent, None);
        assert_eq!(watch.halted(), Some(Halt::Overdue));
        let reason = watch.reason(Halt::Overdue);
        assert!(reason.contains("took over 400ms in all"), "{reason}");
        assert!(!reason.contains("no event"), "{reason}");
        assert!(watch.flag().load(Ordering::SeqCst));
    });
    assert!(!cancel.load(Ordering::SeqCst));
}

/// Events keep a long answer alive, each answer is timed anew and the pause is not timed.
fn alive() {
    let cancel = AtomicBool::new(false);
    watched(patience(200, 500), &cancel, |watch| {
        let mut client = scripted(Some(20), Duration::from_millis(300), Spent::No);
        for _ in 0..2 {
            let answer = waited(watch, &mut client).unwrap();
            assert_eq!(answer.spent, Some(15));
            thread::sleep(Duration::from_millis(250));
        }
        assert_eq!(watch.halted(), None);
        assert!(!watch.flag().load(Ordering::SeqCst));
    });
}

/// The flag of the user stops a call at once and is not called silence.
fn cancel_by_user() {
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(50));
            cancel.store(true, Ordering::SeqCst);
        });
        watched(Patience::default(), &cancel, |watch| {
            let started = Instant::now();
            let mut client = scripted(None, NEVER, Spent::No);
            let refusal = waited(watch, &mut client).unwrap_err();
            assert!(started.elapsed() < Duration::from_secs(1));
            assert_eq!(watch.halted(), Some(Halt::Cancelled));
            let named = "the call was cancelled by the user";
            assert!(refusal.starts_with(named), "{refusal}");
            assert!(!refusal.contains("no event"), "{refusal}");
        });
    });
}

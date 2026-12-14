use crate::lab::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};

static CASE: AtomicUsize = AtomicUsize::new(0);

fn plan(durations: &[u64]) -> Value {
    let scenes: Vec<Value> = durations
        .iter()
        .enumerate()
        .map(|(i, &seconds)| {
            json!({
                "seconds": seconds,
                "title": format!("Сцена {}", i + 1),
                "lines": ["Строка"],
                "voice": "Голос",
                "visual": "Кадр",
                "source": "Источник"
            })
        })
        .collect();
    json!({"title": "Ролик", "language": "ru", "scenes": scenes})
}

// Каждый запуск получает свой файл плана и ещё не существующий каталог результата.
fn build(lab: &Lab, body: &str) -> (Out, String) {
    let case = CASE.fetch_add(1, Ordering::Relaxed);
    let input = format!("plan-{case}.json");
    let out = format!("out-{case}");
    lab.write(&input, body);
    let mut c = lab.cli_cmd(&["marketing", "build", &input, &out]);
    c.env("PATH", lab.minimal_path());
    (lab.launch(&mut c, &[]), out)
}

fn accept(lab: &Lab, value: &Value) -> (Value, String) {
    let (result, out) = build(lab, &value.to_string());
    (result.ok_json(), out)
}

fn refuse(lab: &Lab, body: &str, label: &str) {
    let (result, out) = build(lab, body);
    assert_ne!(result.code, 0, "expected refusal: {label}");
    assert!(!result.stderr.trim().is_empty(), "silent refusal: {label}");
    assert!(!lab.path(&out).exists(), "output after refusal: {label}");
}

// None означает отсутствующий ключ (undefined в исходных тестах).
fn set(target: &mut Value, key: &str, bad: &Option<Value>) {
    match bad {
        Some(value) => target[key] = value.clone(),
        None => {
            target.as_object_mut().unwrap().remove(key);
        }
    }
}

fn notes(lab: &Lab, durations: &[u64]) -> String {
    let (_, out) = accept(lab, &plan(durations));
    lab.read(&format!("{out}/notes.md"))
}

fn metadata(lab: &Lab, durations: &[u64]) -> Value {
    let (_, out) = accept(lab, &plan(durations));
    json_file(lab.path(&format!("{out}/youtube.json")))
}

fn stamps(text: &str) -> Vec<u64> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .filter_map(|token| {
            let parts: Vec<&str> = token.trim_matches(':').split(':').collect();
            let short = parts.len() == 2 && parts[0].len() == 2;
            let long = parts.len() == 3 && (1..=2).contains(&parts[0].len());
            if !(short || long) || parts[1..].iter().any(|part| part.len() != 2) {
                return None;
            }
            parts
                .iter()
                .try_fold(0u64, |sum, part| Some(sum * 60 + part.parse::<u64>().ok()?))
        })
        .collect()
}

fn chapters(lab: &Lab, durations: &[u64]) -> Vec<u64> {
    let result = metadata(lab, durations);
    stamps(
        result["description"]
            .as_str()
            .expect("description must be a string"),
    )
}

fn label(durations: &[u64]) -> String {
    durations
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join("+")
}

pub fn run() {
    scenario("marketing build reports the total duration", &[170], || {
        let lab = Lab::new();
        assert_eq!(accept(&lab, &plan(&[3, 27, 30, 30])).0["duration"], 90);
    });

    scenario("marketing build accepts boundary plans", &[171], || {
        let lab = Lab::new();
        let cases: [(&[u64], u64); 4] = [
            (&[1], 1),
            (&[3600], 3600),
            (&[1; 100], 100),
            (&[3600; 4], 14400),
        ];
        for (durations, total) in cases {
            let result = accept(&lab, &plan(durations)).0;
            assert_eq!(result["duration"], total, "{}", label(durations));
        }
        let mut value = plan(&[3]);
        value["scenes"][0]["lines"] = json!(["Первая", "Вторая", "Третья"]);
        assert_eq!(accept(&lab, &value).0["duration"], 3);
    });

    scenario(
        "marketing build refuses bad durations and scene counts",
        &[172],
        || {
            let lab = Lab::new();
            for bad in [
                None,
                Some(json!(0)),
                Some(json!(-1)),
                Some(json!(1.5)),
                Some(json!(3601)),
                Some(json!("3")),
                Some(json!(f64::NAN)),
                Some(json!(f64::INFINITY)),
            ] {
                let mut value = plan(&[3]);
                set(&mut value["scenes"][0], "seconds", &bad);
                refuse(&lab, &value.to_string(), &format!("seconds {bad:?}"));
            }
            let valid = plan(&[3]).to_string();
            // 1e999 разбирается как Infinity, а NaN и Infinity делают JSON некорректным.
            for raw in ["NaN", "Infinity", "1e999"] {
                let body = valid.replace(r#""seconds":3"#, &format!(r#""seconds":{raw}"#));
                assert_ne!(body, valid);
                refuse(&lab, &body, &format!("seconds {raw}"));
            }
            refuse(&lab, &plan(&[]).to_string(), "no scenes");
            refuse(&lab, &plan(&[1; 101]).to_string(), "101 scenes");
            refuse(
                &lab,
                &plan(&[3600, 3600, 3600, 3600, 1]).to_string(),
                "over four hours",
            );
        },
    );

    scenario(
        "marketing build refuses a malformed plan structure",
        &[173],
        || {
            let lab = Lab::new();
            refuse(&lab, "null", "null plan");
            for bad in [
                None,
                Some(Value::Null),
                Some(json!({})),
                Some(json!("сцены")),
                Some(json!([null])),
            ] {
                let mut value = plan(&[3]);
                set(&mut value, "scenes", &bad);
                refuse(&lab, &value.to_string(), &format!("scenes {bad:?}"));
            }
        },
    );

    scenario(
        "marketing build requires non-empty string fields",
        &[174],
        || {
            let lab = Lab::new();
            for bad in [None, Some(Value::Null), Some(json!("")), Some(json!(1))] {
                for key in ["title", "language"] {
                    let mut value = plan(&[3]);
                    set(&mut value, key, &bad);
                    refuse(&lab, &value.to_string(), &format!("{key} {bad:?}"));
                }
                for key in ["title", "voice", "visual", "source"] {
                    let mut value = plan(&[3]);
                    set(&mut value["scenes"][0], key, &bad);
                    refuse(&lab, &value.to_string(), &format!("scene {key} {bad:?}"));
                }
            }
        },
    );

    scenario("marketing build checks scene lines", &[175], || {
        let lab = Lab::new();
        for bad in [
            None,
            Some(json!("Строка")),
            Some(json!([])),
            Some(json!([""])),
            Some(json!([1])),
            Some(json!(["Строка", ""])),
            Some(json!(["1", "2", "3", "4"])),
        ] {
            let mut value = plan(&[3]);
            set(&mut value["scenes"][0], "lines", &bad);
            refuse(&lab, &value.to_string(), &format!("lines {bad:?}"));
        }
    });

    scenario("marketing notes carry HH:MM:SS timecodes", &[176], || {
        let lab = Lab::new();
        let result = notes(&lab, &[3, 27, 30, 30]);
        for stamp in ["00:00:00", "00:00:03", "00:00:30", "00:01:00"] {
            assert!(result.contains(stamp), "{stamp}");
        }
    });

    scenario(
        "marketing notes roll seconds over into hours",
        &[177],
        || {
            let lab = Lab::new();
            assert!(notes(&lab, &[3600, 30]).contains("01:00:00"));
        },
    );

    scenario("marketing metadata is private and complete", &[178], || {
        let lab = Lab::new();
        let result = metadata(&lab, &[3, 27, 30, 30]);
        let mut keys: Vec<&str> = result
            .as_object()
            .expect("metadata object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["description", "language", "privacyStatus", "title"]);
        assert_eq!(result["title"], "Ролик");
        assert_eq!(result["language"], "ru");
        assert_eq!(result["privacyStatus"], "private");
        assert!(result["description"].is_string());
    });

    scenario(
        "marketing chapters merge a short opening scene",
        &[179],
        || {
            let lab = Lab::new();
            let result = metadata(&lab, &[3, 27, 30, 30]);
            let description = result["description"].as_str().expect("description");
            assert!(description.contains("00:30"));
            assert!(!description.contains("00:03"));
            assert_eq!(stamps(description), [0, 30, 60]);
        },
    );

    scenario(
        "marketing metadata omits fewer than three chapters",
        &[180],
        || {
            let lab = Lab::new();
            let cases: [&[u64]; 4] = [&[30], &[30, 30], &[5, 5], &[3, 3, 3]];
            for durations in cases {
                assert!(chapters(&lab, durations).is_empty(), "{}", label(durations));
            }
        },
    );

    scenario("marketing chapters keep minimum intervals", &[181], || {
        let lab = Lab::new();
        let cases: [&[u64]; 4] = [
            &[10, 10, 10],
            &[30, 3, 30, 30],
            &[30, 30, 30, 5],
            &[3, 3, 3, 3, 30, 30, 30],
        ];
        for durations in cases {
            let starts = chapters(&lab, durations);
            let name = label(durations);
            assert!(starts.is_empty() || starts.len() >= 3, "{name}");
            if let Some(&first) = starts.first() {
                assert_eq!(first, 0, "{name}");
            }
            for pair in starts.windows(2) {
                assert!(pair[1] >= pair[0] + 10, "{name}");
            }
        }
    });
}

//! Приёмка художественных этапов через настоящий CLI `marketing status`.
use crate::lab::*;
use serde_json::{json, Value};

const NAMES: [&str; 4] = ["script", "boards", "motion", "edit"];

fn setup() -> (Lab, Value) {
    let lab = Lab::new();
    for (name, text) in [
        ("script.txt", "script"),
        ("a.png", "board a"),
        ("b.png", "board b"),
        ("edit.mp4", "edit"),
    ] {
        lab.write(name, text);
    }
    lab.write("wide.mp4", vec![1u8; 200_000]);
    lab.write("vertical.mp4", vec![2u8; 200_000]);
    let campaign = json!({
        "revision": "r1",
        "approvals": {},
        "shots": [],
        "review": {
            "script": "script.txt",
            "boards": ["a.png", "b.png"],
            "motion": {"wide": "wide.mp4", "vertical": "vertical.mp4"},
            "edit": "edit.mp4",
            "decisions": {}
        }
    });
    (lab, campaign)
}

fn status(lab: &Lab, campaign: &str) -> Out {
    lab.write("c.json", campaign);
    let mut c = lab.cli_cmd(&["marketing", "status", "c.json"]);
    c.env("PATH", lab.minimal_path())
        .env("ZODCHI_FFPROBE", lab.dir.join("missing-ffprobe"))
        .env("ZODCHI_FFMPEG", lab.dir.join("missing-ffmpeg"));
    lab.launch(&mut c, &[])
}

fn run_review(lab: &Lab, c: &Value) -> Value {
    let full = status(lab, &c.to_string()).ok_json();
    full.get("review").cloned().expect("review missing")
}

fn accept(lab: &Lab, c: &mut Value, index: usize) {
    let digest = run_review(lab, c)["stages"][index]["digest"].clone();
    c["review"]["decisions"][NAMES[index]] =
        json!({"digest": digest, "state": "accepted", "by": "Reviewer"});
}

fn accept_all(lab: &Lab, c: &mut Value) {
    for index in 0..NAMES.len() {
        accept(lab, c, index);
    }
}

fn names(result: &Value) -> Vec<&str> {
    let stages = result["stages"].as_array().unwrap();
    stages.iter().map(|s| s["name"].as_str().unwrap()).collect()
}

fn digests(result: &Value) -> Vec<Value> {
    let stages = result["stages"].as_array().unwrap();
    stages.iter().map(|s| s["digest"].clone()).collect()
}

fn gaps(result: &Value, index: usize) -> String {
    let list = result["stages"][index]["gaps"].as_array().unwrap();
    let lines: Vec<&str> = list.iter().map(|g| g.as_str().unwrap()).collect();
    lines.join("\n")
}

fn remove_key(object: &mut Value, key: &str) {
    object.as_object_mut().unwrap().remove(key);
}

pub fn run() {
    scenario(
        "этапы приёмки проходятся строго по порядку",
        &[160],
        || {
            let (lab, mut c) = setup();
            let initial = run_review(&lab, &c);
            assert_eq!(names(&initial), NAMES);
            for digest in digests(&initial) {
                assert!(digest
                    .as_str()
                    .is_some_and(|d| d.len() == 64
                        && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))));
            }
            accept(&lab, &mut c, 3);
            let early = run_review(&lab, &c);
            assert_eq!(early["next"], "script");
            assert!(!gaps(&early, 3).is_empty());
            remove_key(&mut c["review"]["decisions"], "edit");
            for (index, name) in NAMES.into_iter().enumerate() {
                assert_eq!(run_review(&lab, &c)["next"], name);
                accept(&lab, &mut c, index);
                assert_eq!(run_review(&lab, &c)["stages"][index]["gaps"], json!([]));
            }
            assert_eq!(run_review(&lab, &c).get("next"), Some(&Value::Null));
        },
    );

    scenario(
        "пропавший кадр обнуляет digest своего и следующих этапов",
        &[161],
        || {
            let (lab, mut c) = setup();
            accept_all(&lab, &mut c);
            std::fs::remove_file(lab.path("b.png")).unwrap();
            let result = run_review(&lab, &c);
            assert_eq!(result["next"], "boards");
            let found = digests(&result);
            assert!(found[0].as_str().is_some_and(|d| !d.is_empty()));
            assert_eq!(found[1..], [Value::Null, Value::Null, Value::Null]);
            assert!(gaps(&result, 1).contains("b.png"));
        },
    );

    scenario(
        "пустые входные данные дают отказ или пробелы без падения проверки",
        &[162],
        || {
            let lab = Lab::new();
            let blank =
                json!({"revision": " ", "approvals": {}, "shots": [], "review": {}}).to_string();
            // Пустой файл соответствует отсутствующему входу (undefined).
            for input in [
                "",
                "null",
                "{}",
                r#"{"revision":" ","review":{}}"#,
                blank.as_str(),
            ] {
                let out = status(&lab, input);
                out.fail();
                assert!(serde_json::from_str::<Value>(&out.stdout).is_err());
                if input.is_empty() {
                    assert!(!out.stderr.trim().is_empty());
                } else {
                    assert!(out.stderr.contains("revision"));
                }
            }
            let mut c = json!({"revision": "r1", "approvals": {}, "shots": []});
            let full = status(&lab, &c.to_string()).ok_json();
            assert!(full.get("review").is_none());
            assert!(!full["next"].as_str().unwrap_or("").starts_with("review."));
            let absent = json!({
                "script": "no.txt",
                "boards": ["no.png"],
                "motion": {"wide": "no-wide.mp4", "vertical": "no-vertical.mp4"},
                "edit": "no.mp4",
                "decisions": {}
            });
            for input in [Value::Null, json!({}), absent] {
                c["review"] = input;
                let result = run_review(&lab, &c);
                assert_eq!(result["next"], "script");
                assert_eq!(names(&result), NAMES);
                for (index, digest) in digests(&result).into_iter().enumerate() {
                    assert!(digest.is_null());
                    assert!(!gaps(&result, index).is_empty());
                }
            }
        },
    );

    scenario(
        "отклонение кадров показывает замечание и требует его",
        &[163],
        || {
            let (lab, mut c) = setup();
            accept_all(&lab, &mut c);
            c["review"]["decisions"]["boards"]["state"] = json!("rejected");
            c["review"]["decisions"]["boards"]["note"] = json!("Переделать второй кадр");
            let result = run_review(&lab, &c);
            assert_eq!(result["next"], "boards");
            assert!(gaps(&result, 1).contains("Переделать второй кадр"));
            assert!(!gaps(&result, 2).is_empty());
            c["review"]["decisions"]["boards"]["note"] = json!("  ");
            assert!(gaps(&run_review(&lab, &c), 1).contains("без обязательного замечания"));
        },
    );

    scenario(
        "замена кадра под тем же именем сбрасывает хвост приёмки",
        &[164],
        || {
            let (lab, mut c) = setup();
            accept_all(&lab, &mut c);
            let before = digests(&run_review(&lab, &c));
            lab.write("b.png", "board b changed");
            let result = run_review(&lab, &c);
            let after = digests(&result);
            assert_eq!(after[0], before[0]);
            assert_eq!(result["next"], "boards");
            assert_eq!(result["stages"][0]["gaps"], json!([]));
            for index in 1..4 {
                assert_ne!(after[index], before[index]);
                assert!(gaps(&result, index).contains("устарело"));
            }
        },
    );

    scenario(
        "конец большого видео и порядок кадров входят в digest",
        &[165],
        || {
            let (lab, mut c) = setup();
            let before = digests(&run_review(&lab, &c));
            let mut video = vec![1u8; 200_000];
            video[199_999] = 3;
            lab.write("wide.mp4", video);
            let changed = digests(&run_review(&lab, &c));
            assert_eq!(changed[1], before[1]);
            assert_ne!(changed[2], before[2]);
            c["review"]["boards"].as_array_mut().unwrap().reverse();
            assert_ne!(digests(&run_review(&lab, &c))[1], changed[1]);
        },
    );

    scenario(
        "совпадающие motion-пробы не проходят даже после принятия",
        &[166],
        || {
            let (lab, mut c) = setup();
            lab.write("vertical.mp4", vec![1u8; 200_000]);
            accept_all(&lab, &mut c);
            let result = run_review(&lab, &c);
            assert_eq!(result["next"], "motion");
            assert!(gaps(&result, 2).contains("одинаковое содержимое"));
            assert!(!gaps(&result, 3).is_empty());
        },
    );

    scenario(
        "решение без корректного рецензента отклоняется",
        &[167],
        || {
            let (lab, mut c) = setup();
            accept_all(&lab, &mut c);
            for by in [None, Some(json!("")), Some(json!("   ")), Some(json!(42))] {
                let decision = &mut c["review"]["decisions"]["script"];
                match by {
                    Some(value) => decision["by"] = value,
                    None => remove_key(decision, "by"),
                }
                let result = run_review(&lab, &c);
                assert_eq!(result["next"], "script");
                assert!(gaps(&result, 0).contains("(by)"));
            }
        },
    );

    scenario(
        "этап без решения блокирует все следующие",
        &[168],
        || {
            let (lab, mut c) = setup();
            accept_all(&lab, &mut c);
            remove_key(&mut c["review"]["decisions"], "boards");
            let result = run_review(&lab, &c);
            assert_eq!(result["next"], "boards");
            assert!(gaps(&result, 1).contains("Нет решения"));
            assert!(digests(&result)[1].as_str().is_some_and(|d| !d.is_empty()));
            assert!(!gaps(&result, 2).is_empty());
            assert!(!gaps(&result, 3).is_empty());
        },
    );

    scenario(
        "новая ревизия кампании делает решения устаревшими",
        &[169],
        || {
            let (lab, mut c) = setup();
            accept_all(&lab, &mut c);
            let before = digests(&run_review(&lab, &c));
            c["revision"] = json!("r2");
            let result = run_review(&lab, &c);
            assert_eq!(result["next"], "script");
            for (index, digest) in digests(&result).into_iter().enumerate() {
                assert_ne!(digest, before[index]);
                assert!(gaps(&result, index).contains("устарело"));
            }
        },
    );
}

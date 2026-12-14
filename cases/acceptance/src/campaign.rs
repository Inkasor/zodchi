use crate::lab::*;
use serde_json::{json, Value};
use std::{fs, path::Path};

const STAGES: [&str; 9] = [
    "brief",
    "claims",
    "art",
    "story",
    "production",
    "presenter",
    "languages",
    "publish",
    "metrics",
];
const MEDIA: [&str; 13] = [
    "research.txt",
    "source.txt",
    "reference.png",
    "board.png",
    "shot.mp4",
    "audio.wav",
    "presenter.mp4",
    "review.txt",
    "voice.wav",
    "captions.srt",
    "graphics.png",
    "master.mp4",
    "thumbnail.png",
];
const APPROVALS: [(u16, &str, &str); 4] = [
    (39, "art", "art"),
    (40, "script", "story"),
    (41, "edit", "presenter"),
    (42, "publish", "publish"),
];

fn plan(title: &str) -> String {
    json!({
        "title": title,
        "language": "ru",
        "scenes": [{
            "title": "Сцена",
            "seconds": 5,
            "voice": "Текст озвучки",
            "source": "Тестовый источник",
            "lines": ["Строка"],
            "visual": "Тестовый визуальный ряд"
        }],
        "safeArea": {"right": 0.26, "bottom": 0.44}
    })
    .to_string()
}

// The campaign lives in lab.repo, so ../outside.txt is a real file beyond it.
fn fixture(change: impl FnOnce(&mut Value, &Lab)) -> Lab {
    let lab = Lab::new();
    for name in MEDIA {
        lab.write(name, format!("test:{name}"));
    }
    lab.write("plan.json", plan("Тестовый план"));
    let metadata =
        json!({"title": "Название", "description": "Описание", "privacyStatus": "private"});
    lab.write("metadata.json", metadata.to_string());
    put(lab.dir.join("outside.txt"), "снаружи");
    let mut c = json!({
        "revision": "r1",
        "approvals": {"art": "r1", "script": "r1", "edit": "r1", "publish": "r1"},
        "audience": "Аудитория",
        "pain": "Проблема",
        "offer": "Предложение",
        "action": "Действие",
        "hook": "Крючок",
        "research": ["research.txt"],
        "claims": [{
            "label": "Показатель", "unit": "с", "scope": "Тест",
            "before": 10, "after": 2, "ratio": 5, "source": "source.txt"
        }],
        "style": "Стиль",
        "references": ["reference.png"],
        "boards": ["board.png"],
        "shots": [{"file": "shot.mp4", "seconds": 5}],
        "plan": "plan.json",
        "audio": "audio.wav",
        "presenter": "presenter.mp4",
        "editReview": "review.txt",
        "languages": [{
            "locale": "ru-RU", "voice": "voice.wav",
            "captions": "captions.srt", "graphics": "graphics.png"
        }],
        "master": "master.mp4",
        "thumbnail": "thumbnail.png",
        "metadata": "metadata.json",
        "metrics": {
            "url": "https://youtu.be/test-video",
            "views": 1,
            "retention30": 50,
            "watchMinutes": 1,
            "variants": [{"name": "A", "watchMinutes": 1}]
        }
    });
    change(&mut c, &lab);
    lab.write("c.json", c.to_string());
    lab
}

fn marketing(lab: &Lab, args: &[&str]) -> Out {
    let mut c = lab.cli_cmd(&[&["marketing"], args].concat());
    c.env("PATH", lab.minimal_path())
        .env("ZODCHI_FFPROBE", lab.dir.join("missing-ffprobe"))
        .env("ZODCHI_FFMPEG", lab.dir.join("missing-ffmpeg"));
    lab.launch(&mut c, &[])
}

fn status(lab: &Lab) -> Value {
    marketing(lab, &["status", "c.json"]).ok_json()
}

fn refused(lab: &Lab, args: &[&str], message: &str) {
    let out = marketing(lab, args);
    out.fail();
    assert!(out.stderr.contains(message), "{}", out.stderr);
}

fn gaps(status: &Value, name: &str) -> String {
    let stage = status["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap();
    let list = stage["gaps"].as_array().unwrap();
    list.iter()
        .map(|g| g.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

fn failed(status: &Value) -> Vec<String> {
    status["stages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| !s["gaps"].as_array().unwrap().is_empty())
        .map(|s| s["name"].as_str().unwrap().to_owned())
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut list: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    list.sort();
    list
}

fn without_approval(key: &str) -> Lab {
    fixture(|c, _| {
        c["approvals"].as_object_mut().unwrap().remove(key);
    })
}

fn add_review(c: &mut Value) {
    c["review"] = json!({
        "script": "plan.json",
        "boards": ["board.png"],
        "motion": {"wide": "shot.mp4", "vertical": "presenter.mp4"},
        "edit": c["master"].clone(),
        "decisions": {}
    });
}

fn digest(status: &Value, name: &str) -> Value {
    let stages = status["review"]["stages"].as_array().unwrap();
    let stage = stages.iter().find(|s| s["name"] == name).unwrap();
    stage["digest"].clone()
}

fn accept_all(lab: &Lab) -> Value {
    let mut c = json_file(lab.path("c.json"));
    for name in ["script", "boards", "motion", "edit"] {
        let s = status(lab);
        assert_eq!(s["next"], format!("review.{name}"));
        assert!(!gaps(&s, "publish").is_empty());
        c["review"]["decisions"][name] =
            json!({"digest": digest(&s, name), "state": "accepted", "by": "Тест"});
        lab.write("c.json", c.to_string());
    }
    assert_eq!(status(lab).get("next"), Some(&Value::Null));
    c
}

pub fn run() {
    scenario(
        "campaign status passes every stage without changing files",
        &[35],
        || {
            let lab = fixture(|_, _| {});
            let before = names(&lab.repo);
            let bytes = fs::read(lab.path("c.json")).unwrap();
            let s = status(&lab);
            assert_eq!(s["revision"], "r1");
            let expected: Vec<Value> = STAGES
                .iter()
                .map(|name| json!({"name": name, "gaps": []}))
                .collect();
            assert_eq!(s["stages"], Value::Array(expected));
            assert_eq!(s.get("next"), Some(&Value::Null));
            assert_eq!(names(&lab.repo), before);
            assert_eq!(fs::read(lab.path("c.json")).unwrap(), bytes);
        },
    );

    scenario("campaign status reads JSON with a BOM", &[36], || {
        let lab = fixture(|_, _| {});
        lab.write("bom.json", format!("\u{FEFF}{}", lab.read("c.json")));
        let s = marketing(&lab, &["status", "bom.json"]).ok_json();
        assert_eq!(s.get("next"), Some(&Value::Null));
    });

    scenario(
        "campaign rejects traversal to an existing outside file",
        &[37],
        || {
            let lab = fixture(|c, _| {
                let bad = "../outside.txt";
                for key in ["research", "references", "boards"] {
                    c[key] = json!([bad]);
                }
                c["claims"][0]["source"] = json!(bad);
                c["shots"][0]["file"] = json!(bad);
                for key in [
                    "plan",
                    "audio",
                    "presenter",
                    "editReview",
                    "master",
                    "thumbnail",
                    "metadata",
                ] {
                    c[key] = json!(bad);
                }
                for key in ["voice", "captions", "graphics"] {
                    c["languages"][0][key] = json!(bad);
                }
            });
            let s = status(&lab);
            assert_eq!(failed(&s), &STAGES[..8]);
            for name in ["claims", "story", "production", "languages"] {
                assert!(gaps(&s, name).contains("Небезопасный путь"), "{name}");
            }
            for name in ["brief", "art", "presenter", "publish"] {
                assert!(gaps(&s, name).contains("небезопасен"), "{name}");
            }
            assert_eq!(s["next"], "brief");
            assert_eq!(read(lab.dir.join("outside.txt")), "снаружи");
        },
    );

    scenario(
        "campaign rejects absolute paths even inside its directory",
        &[38],
        || {
            let lab = fixture(|c, lab| {
                c["audio"] = json!(lab.path("audio.wav").to_str().unwrap());
                c["presenter"] = json!(lab.path("presenter.mp4").to_str().unwrap());
            });
            let s = status(&lab);
            assert_eq!(failed(&s), ["production", "presenter"]);
            assert!(gaps(&s, "production").contains("Небезопасный путь"));
            assert!(gaps(&s, "presenter").contains("должен быть относительным"));
        },
    );

    for (id, key, stage) in APPROVALS {
        scenario(
            &format!("campaign missing approvals.{key} is reported"),
            &[id],
            || {
                let lab = without_approval(key);
                let s = status(&lab);
                assert_eq!(failed(&s), [stage]);
                assert!(gaps(&s, stage).contains(&format!("approvals.{key}")));
                assert_eq!(s["next"], stage);
            },
        );
    }

    scenario(
        "campaign missing approval blocks only its own stage",
        &[43],
        || {
            for (_, key, stage) in APPROVALS {
                let lab = without_approval(key);
                let s = status(&lab);
                for name in STAGES {
                    assert_eq!(gaps(&s, name).is_empty(), name != stage, "{key}: {name}");
                }
            }
        },
    );

    scenario(
        "campaign without approvals object is refused",
        &[44],
        || {
            for key in ["approvals", "revision", "shots"] {
                let lab = fixture(|c, _| {
                    c.as_object_mut().unwrap().remove(key);
                });
                refused(&lab, &["status", "c.json"], "объект approvals");
            }
        },
    );

    scenario(
        "campaign new revision invalidates stale approvals",
        &[45],
        || {
            let lab = fixture(|c, _| c["revision"] = json!("r2"));
            let s = status(&lab);
            assert_eq!(s["revision"], "r2");
            assert_eq!(failed(&s), ["art", "story", "presenter", "publish"]);
            assert_eq!(s["next"], "art");
        },
    );

    scenario("campaign wrong claim ratio blocks claims", &[46], || {
        let lab = fixture(|c, _| c["claims"][0]["ratio"] = json!(4));
        let s = status(&lab);
        assert_eq!(failed(&s), ["claims"]);
        assert!(gaps(&s, "claims").contains("ratio не соответствует before/after"));
        assert_eq!(s["next"], "claims");
    });

    scenario(
        "campaign ratio tolerance accepts 0.01 and rejects 0.02",
        &[47],
        || {
            let accepted = fixture(|c, _| c["claims"][0]["ratio"] = json!(5.01));
            let rejected = fixture(|c, _| c["claims"][0]["ratio"] = json!(5.02));
            assert_eq!(gaps(&status(&accepted), "claims"), "");
            assert_eq!(status(&rejected)["next"], "claims");
        },
    );

    scenario(
        "campaign preview stops on traversal before external tools",
        &[48],
        || {
            let lab = fixture(|c, _| c["shots"][0]["file"] = json!("../outside.txt"));
            let out = lab.dir.join("preview");
            let args = ["preview", "c.json", out.to_str().unwrap()];
            refused(&lab, &args, "Небезопасный путь");
            assert!(names(&out).is_empty());
            assert_eq!(read(lab.dir.join("outside.txt")), "снаружи");
        },
    );

    scenario(
        "campaign preview preserves an existing output directory",
        &[49],
        || {
            let lab = fixture(|_, _| {});
            let out = lab.dir.join("existing");
            put(out.join("preview.mp4"), "сохранить");
            let args = ["preview", "c.json", out.to_str().unwrap()];
            refused(&lab, &args, "Не удалось создать новый каталог");
            assert_eq!(names(&out), ["preview.mp4"]);
            assert_eq!(read(out.join("preview.mp4")), "сохранить");
        },
    );

    scenario(
        "campaign rejects invalid actions and arguments",
        &[50],
        || {
            let lab = fixture(|_, _| {});
            let unused = lab.dir.join("unused");
            let top = names(&lab.dir);
            let files = names(&lab.repo);
            refused(&lab, &["publish", "c.json"], "marketing build|render");
            let extra = ["status", "c.json", unused.to_str().unwrap()];
            refused(&lab, &extra, "выходной каталог не нужен");
            refused(
                &lab,
                &["preview", "c.json"],
                "укажите новый выходной каталог",
            );
            assert_eq!(names(&lab.dir), top);
            assert_eq!(names(&lab.repo), files);
            assert_eq!(read(lab.dir.join("outside.txt")), "снаружи");
        },
    );

    scenario(
        "campaign old edit approval cannot authorize a swapped master",
        &[51],
        || {
            let lab = fixture(|c, _| add_review(c));
            let mut c = accept_all(&lab);
            c["master"] = json!("shot.mp4");
            lab.write("c.json", c.to_string());
            assert_eq!(status(&lab)["next"], "publish");
            lab.write("board.png", "другая версия");
            assert_eq!(status(&lab)["next"], "review.boards");
        },
    );

    scenario(
        "campaign build waits for decisions and replaced files revoke them",
        &[52],
        || {
            crate::message::approvals();
            let lab = fixture(|c, _| {
                add_review(c);
                c["message"] = json!({});
            });
            let out = lab.dir.join("waiting");
            let args = ["preview", "c.json", out.to_str().unwrap()];
            refused(
                &lab,
                &args,
                "Сначала проверьте посыл и утвердите сценарий и кадры",
            );
            assert!(!out.exists());

            let mut c = json_file(lab.path("c.json"));
            c.as_object_mut().unwrap().remove("message");
            lab.write("c.json", c.to_string());
            accept_all(&lab);
            let accepted = status(&lab);
            for (file, content, stage) in [
                ("shot.mp4", "другой кадр".to_owned(), "motion"),
                ("plan.json", plan("Другой план"), "script"),
            ] {
                lab.write(file, content);
                let s = status(&lab);
                assert_ne!(digest(&s, stage), digest(&accepted, stage), "{file}");
                assert_eq!(s["next"], format!("review.{stage}"));
                assert!(gaps(&s, "publish").contains("Не завершена художественная приёмка"));
            }
        },
    );
}

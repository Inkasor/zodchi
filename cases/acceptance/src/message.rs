use crate::lab::*;
use serde_json::{json, Value};

const INTENTS: [&str; 5] = ["pain", "benefit", "proof", "method", "action"];

fn board(intent: &str) -> String {
    format!("boards/{intent}.png")
}

fn frame(intent: &str) -> Value {
    let mut f = json!({"intent":intent,"benefit":format!("Польза кадра {intent}"),
        "visible":format!("Текст кадра {intent}"),"board":board(intent)});
    if intent == "proof" {
        f["claim"] = json!("speed");
    }
    f
}

fn fixture(l: &Lab) -> (Value, Value) {
    let boards: Vec<String> = INTENTS.iter().map(|i| board(i)).collect();
    for name in &boards {
        l.write(name, "board");
    }
    let data = json!({"promise":"Обещание","style":"Спокойный стиль","action":"Попробовать",
        "frames":INTENTS.map(frame)});
    let c = json!({"message":"message.json","offer":"Обещание","style":"Спокойный стиль",
        "action":"Попробовать","boards":boards,
        "review":{"script":"message.json","boards":boards,"decisions":{}},
        "claims":[{"label":"speed"}],"revision":"1","approvals":{},"shots":[]});
    (c, data)
}

fn save(l: &Lab, c: &Value, data: &Value) {
    l.write("message.json", data.to_string());
    l.write("c.json", c.to_string());
}

fn cli(l: &Lab, args: &[&str]) -> Out {
    let mut cmd = l.cli_cmd(args);
    cmd.env("PATH", l.minimal_path());
    l.launch(&mut cmd, &[])
}

fn status(l: &Lab) -> Value {
    cli(l, &["marketing", "status", "c.json"]).ok_json()
}

fn refresh(l: &Lab, c: &Value, data: &Value) -> Value {
    save(l, c, data);
    status(l)
}

fn stage(s: &Value) -> Option<&Value> {
    let stages = s["stages"].as_array().expect("stages array");
    stages.iter().find(|x| x["name"] == "message")
}

fn check(s: &Value, ok: bool) {
    let gaps = stage(s).expect("message stage")["gaps"]
        .as_array()
        .expect("gaps array");
    assert_eq!(gaps.is_empty(), ok, "gaps: {gaps:?}");
    for gap in gaps {
        let gap = gap.as_str().expect("gap string");
        let russian = gap.chars().any(|ch| matches!(ch, 'А'..='я' | 'Ё' | 'ё'));
        assert!(
            russian && !gap.starts_with("Ошибка проверки") && !gap.contains("не удалось проверить"),
            "bad gap: {gap}"
        );
    }
}

fn case(id: u16, name: &str, ok: bool, mutate: impl FnOnce(&Lab, &mut Value, &mut Value)) {
    scenario(&format!("message {id}: {name}"), &[id], || {
        let l = Lab::new();
        let (mut c, mut data) = fixture(&l);
        mutate(&l, &mut c, &mut data);
        check(&refresh(&l, &c, &data), ok);
    });
}

// None models an undefined field: the key is absent.
fn set(target: &mut Value, key: &str, value: Option<Value>) {
    let object = target.as_object_mut().expect("object");
    match value {
        Some(v) => {
            object.insert(key.into(), v);
        }
        None => {
            object.remove(key);
        }
    }
}

fn show(v: &Option<Value>) -> String {
    v.as_ref()
        .map_or_else(|| "undefined".into(), Value::to_string)
}

fn set_boards(c: &mut Value, list: Value) {
    c["boards"] = list.clone();
    c["review"]["boards"] = list;
}

fn frames(data: &mut Value) -> &mut Vec<Value> {
    data["frames"].as_array_mut().expect("frames")
}

fn follow_frames(c: &mut Value, data: &mut Value) {
    let list: Vec<Value> = frames(data).iter().map(|f| f["board"].clone()).collect();
    set_boards(c, list.into());
}

fn reverse(list: &mut Value) {
    list.as_array_mut().expect("list").reverse();
}

fn approve(l: &Lab, c: &mut Value, data: &Value, name: &str) {
    let s = refresh(l, c, data);
    let stages = s["review"]["stages"].as_array().expect("review stages");
    let found = stages.iter().find(|x| x["name"] == name);
    let digest = found.expect("review stage")["digest"].clone();
    c["review"]["decisions"][name] = json!({"digest":digest,"state":"accepted","by":"test"});
}

fn files() {
    let l = Lab::new();
    let (c, data) = fixture(&l);
    check(&refresh(&l, &c, &data), true);
    let names = std::iter::once("message.json".to_string()).chain(INTENTS.iter().map(|i| board(i)));
    let map: serde_json::Map<String, Value> = names
        .clone()
        .map(|name| (name.clone(), json!(l.path(&name))))
        .collect();
    let detail = l.api(
        "marketing-message",
        "message",
        json!([c,{"__fixtureCall__":{"paths":map}}]),
    );
    assert_eq!(detail["value"], json!([]));
    for name in names {
        assert!(detail["calls"]
            .as_array()
            .unwrap()
            .iter()
            .any(|call| call[0] == name));
        save(&l, &c, &data);
        std::fs::remove_file(l.path(&name)).unwrap();
        check(&status(&l), false);
        l.write(&name, "board");
    }
}

pub fn approvals() {
    let l = Lab::new();
    let (mut c, data) = fixture(&l);
    for (key, value) in [("audience", "A"), ("pain", "B"), ("hook", "C")] {
        c[key] = json!(value);
    }
    c["research"] = json!(["proof.txt"]);
    c["claims"][0] = json!({"label":"speed","unit":"s","scope":"one","before":2,"after":1,
        "ratio":2,"source":"proof.txt"});
    l.write("proof.txt", "v1");
    assert_eq!(refresh(&l, &c, &data)["next"], "review.script");
    approve(&l, &mut c, &data, "script");
    assert_eq!(refresh(&l, &c, &data)["next"], "review.boards");
    let preview = cli(&l, &["marketing", "preview", "c.json", "blocked"]);
    assert!(
        preview.fail().stderr.contains("review.boards"),
        "{}",
        preview.stderr
    );
    approve(&l, &mut c, &data, "boards");
    assert_eq!(refresh(&l, &c, &data)["next"], "review.motion");
    l.write(&board("pain"), "new frame");
    assert_eq!(refresh(&l, &c, &data)["next"], "review.boards");
    l.write("proof.txt", "v2");
    assert_eq!(refresh(&l, &c, &data)["next"], "review.script");
    c["style"] = json!("другой стиль");
    assert_eq!(refresh(&l, &c, &data)["next"], "message");
}

pub fn run() {
    scenario(
        "message 53: корректные данные и обращение к каждому файлу",
        &[53],
        files,
    );
    case(
        54,
        "человеческие согласования не проверяются",
        true,
        |_, c, _| c["review"]["approved"] = json!(false),
    );
    scenario(
        "message 55: legacy без собственного message",
        &[55],
        || {
            for extra in [
                json!({}),
                json!({"offer":"Старое предложение","boards":[]}),
                json!({"__proto__":{"message":"message.json"}}),
            ] {
                let l = Lab::new();
                let mut c = json!({"revision":"1","approvals":{},"shots":[]});
                for (key, value) in extra.as_object().unwrap() {
                    c[key.as_str()] = value.clone();
                }
                l.write("c.json", c.to_string());
                assert!(stage(&status(&l)).is_none());
                if let Some(proto) = c.get("__proto__") {
                    let inherited = l.api(
                        "marketing-message",
                        "message",
                        json!([{"__fixturePrototype__":proto},null]),
                    );
                    assert_eq!(inherited["value"], json!([]));
                }
            }
        },
    );
    let paths = [
        json!({"file":null}),
        Value::Null,
        json!(""),
        json!("   "),
        json!(42),
        json!({}),
        json!([]),
        json!("missing.json"),
        json!("../outside.json"),
    ];
    for (id, v) in (56..).zip(paths) {
        case(
            id,
            &format!("некорректный c.message {v}"),
            false,
            |l, c, _| {
                if id == 56 {
                    let detail = l.api(
                        "marketing-message",
                        "message",
                        json!([{"__fixtureUndefined__":["message"]},null]),
                    );
                    let gaps = detail["value"].as_array().unwrap();
                    assert!(
                        !gaps.is_empty()
                            && gaps.iter().all(|g| g.as_str().is_some_and(|s| s
                                .chars()
                                .any(|ch| matches!(ch, 'А'..='я' | 'ё' | 'Ё'))))
                    );
                }
                c["message"] = v.clone();
                c["review"]["script"] = v;
            },
        );
    }
    let broken = [
        ("битый JSON", r#"{"promise":"#),
        ("пустой файл", ""),
        ("null", "null"),
        ("число", "42"),
        ("строка", r#""text""#),
        ("массив", "[]"),
        ("пустой объект", "{}"),
    ];
    for (id, (name, raw)) in (65..).zip(broken) {
        scenario(
            &format!("message {id}: сломанный файл, {name}"),
            &[id],
            || {
                let l = Lab::new();
                let (c, data) = fixture(&l);
                save(&l, &c, &data);
                l.write("message.json", raw);
                check(&status(&l), false);
            },
        );
    }
    let bad_frames = [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!("frames")),
        Some(json!([])),
        Some(json!([null])),
        Some(json!([42])),
        Some(json!([[]])),
    ];
    for (id, v) in (72..).zip(bad_frames) {
        let name = format!("некорректные frames {}", show(&v));
        case(id, &name, false, |_, _, d| set(d, "frames", v));
    }
    let mut id = 80;
    for (field, source) in [
        ("promise", "offer"),
        ("style", "style"),
        ("action", "action"),
    ] {
        case(
            id,
            &format!("устаревшее поле {field}"),
            false,
            |_, c, _| c[source] = json!("Новое значение"),
        );
        id += 1;
        for v in [None, Some(json!("   ")), Some(json!(7))] {
            let name = format!("{field} не является строкой {}", show(&v));
            case(id, &name, false, |_, c, d| {
                set(d, field, v.clone());
                set(c, source, v);
            });
            id += 1;
        }
    }
    case(
        92,
        "устаревший review.script",
        false,
        |_, c, _| c["review"]["script"] = json!("old.json"),
    );
    let reviews = [
        None,
        Some(Value::Null),
        Some(json!("review")),
        Some(json!({})),
    ];
    for (id, v) in (93..).zip(reviews) {
        let name = format!("некорректный review {}", show(&v));
        case(id, &name, false, |_, c, _| set(c, "review", v));
    }
    let mut id = 97;
    for field in ["intent", "benefit", "visible", "board"] {
        for v in [
            None,
            Some(Value::Null),
            Some(json!("")),
            Some(json!("   ")),
            Some(json!(3)),
        ] {
            let name = format!("кадр, поле {field} {}", show(&v));
            case(id, &name, false, |_, _, d| {
                set(&mut d["frames"][1], field, v)
            });
            id += 1;
        }
    }
    case(117, "неизвестный intent", false, |_, _, d| {
        d["frames"][3]["intent"] = json!("other")
    });
    case(118, "первый кадр не pain", false, |_, _, d| {
        d["frames"][0]["intent"] = json!("method")
    });
    case(
        119,
        "последний кадр не action",
        false,
        |_, _, d| d["frames"][4]["intent"] = json!("method"),
    );
    case(120, "нет кадра benefit", false, |_, _, d| {
        d["frames"][1]["intent"] = json!("method")
    });
    case(
        121,
        "benefit после первого proof",
        false,
        |_, c, d| {
            frames(d).swap(1, 2);
            follow_frames(c, d);
        },
    );
    case(122, "нет кадра proof", false, |_, _, d| {
        d["frames"][2]["intent"] = json!("method");
        set(&mut d["frames"][2], "claim", None);
    });
    let claims = [
        None,
        Some(Value::Null),
        Some(json!("")),
        Some(json!("   ")),
        Some(json!(5)),
        Some(json!("unknown")),
    ];
    for (id, v) in (123..).zip(claims.clone()) {
        let name = format!("proof с claim {}", show(&v));
        case(id, &name, false, |_, _, d| {
            set(&mut d["frames"][2], "claim", v)
        });
    }
    for (id, v) in (129..).zip(claims.into_iter().skip(1)) {
        let name = format!("необязательный claim {}", show(&v));
        case(id, &name, false, |_, _, d| {
            set(&mut d["frames"][3], "claim", v)
        });
    }
    case(
        134,
        "допустимый необязательный claim",
        true,
        |_, _, d| d["frames"][3]["claim"] = json!("speed"),
    );
    let lists = [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!("speed")),
        Some(json!([])),
        Some(json!([null])),
        Some(json!([{}])),
        Some(json!([{"label":"other"}])),
    ];
    for (id, v) in (135..).zip(lists) {
        let name = format!("некорректные claims {}", show(&v));
        case(id, &name, false, |_, c, _| set(c, "claims", v));
    }
    case(
        143,
        "переставлены только boards",
        false,
        |_, c, _| reverse(&mut c["boards"]),
    );
    case(
        144,
        "переставлены только review.boards",
        false,
        |_, c, _| reverse(&mut c["review"]["boards"]),
    );
    case(
        145,
        "переставлены списки без frames",
        false,
        |_, c, _| {
            reverse(&mut c["boards"]);
            reverse(&mut c["review"]["boards"]);
        },
    );
    case(
        146,
        "согласованная перестановка",
        true,
        |_, c, d| {
            frames(d).swap(2, 3);
            follow_frames(c, d);
        },
    );
    let boards = [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!("boards")),
        Some(json!([])),
        Some(json!([null])),
    ];
    for (id, v) in (147..).zip(boards) {
        let name = format!("некорректные списки boards {}", show(&v));
        case(id, &name, false, |_, c, _| {
            set(c, "boards", v.clone());
            set(&mut c["review"], "boards", v);
        });
    }
    case(
        153,
        "лишний элемент boards",
        false,
        |l, c, _| {
            l.write("boards/extra.png", "board");
            let mut list = c["boards"].as_array().unwrap().clone();
            list.push(json!("boards/extra.png"));
            set_boards(c, list.into());
        },
    );
    case(
        154,
        "не хватает элемента boards",
        false,
        |_, c, _| {
            let mut list = c["boards"].as_array().unwrap().clone();
            list.pop();
            set_boards(c, list.into());
        },
    );
    case(
        155,
        "повторяющиеся имена boards",
        false,
        |_, c, d| {
            d["frames"][3]["board"] = d["frames"][2]["board"].clone();
            follow_frames(c, d);
        },
    );
    let unavailable = [
        ("отсутствующий", "boards/missing.png", None),
        ("пустой", "boards/empty.png", Some("")),
        ("каталог", "boards", None),
        ("вне каталога", "../outside.png", None),
    ];
    for (id, (name, path, content)) in (156..).zip(unavailable) {
        case(
            id,
            &format!("недоступный board, {name}"),
            false,
            |l, c, d| {
                if let Some(content) = content {
                    l.write(path, content);
                }
                d["frames"][3]["board"] = json!(path);
                follow_frames(c, d);
            },
        );
    }
}

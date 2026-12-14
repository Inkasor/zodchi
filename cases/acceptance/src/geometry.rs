use crate::lab::*;
use serde_json::{json, Value};
use std::time::{Duration, SystemTime};

const EMPTY: &str = "пустой файл или каталог";
const SHORT: &str = "GLB: нужен Buffer или Uint8Array";
const HEADER: &str = "GLB: неверный заголовок";

fn chunk(kind: u32, mut data: Vec<u8>, fill: u8) -> Vec<u8> {
    data.resize(data.len().next_multiple_of(4), fill);
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.extend(kind.to_le_bytes());
    out.extend(data);
    out
}

// Один индексированный треугольник: позиции (float32 VEC3) и индексы (uint16).
fn bin() -> Vec<u8> {
    let positions = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.];
    let mut data: Vec<u8> = positions.iter().flat_map(|v| v.to_le_bytes()).collect();
    data.extend([0u16, 1, 2].iter().flat_map(|v| v.to_le_bytes()));
    data
}

fn glb(mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut gltf = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}]}],
        "buffers": [{"byteLength": 42}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": 36, "target": 34962},
            {"buffer": 0, "byteOffset": 36, "byteLength": 6, "target": 34963}
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0]},
            {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR", "min": [0], "max": [2]}
        ]
    });
    mutate(&mut gltf);
    let mut body = chunk(0x4E4F534A, gltf.to_string().into_bytes(), b' ');
    body.extend(chunk(0x004E4942, bin(), 0));
    let mut out = Vec::new();
    for word in [0x46546C67, 2, 12 + body.len() as u32] {
        out.extend(u32::to_le_bytes(word));
    }
    out.extend(body);
    out
}

fn patched(offset: usize, value: u32) -> Vec<u8> {
    let mut data = glb(|_| {});
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    data
}

fn inspect(lab: &Lab, manifest: &Value, code: i32) -> Value {
    lab.write("in.json", manifest.to_string());
    let out = lab.script("content.mjs", &["in.json"]);
    assert_eq!(out.code, code, "{}", out.stderr);
    out.json()
}

// Код 1 ожидаем всегда: остальные стадии в манифесте намеренно отсутствуют.
fn export_stage(lab: &Lab, data: &[u8]) -> Value {
    lab.write("model.glb", data);
    let result = inspect(lab, &json!({"glb": "model.glb"}), 1);
    assert_eq!(result["next"], "concept");
    assert_eq!(result["digest"], Value::Null);
    let stage = result["stages"][2].clone();
    assert_eq!(stage["name"], "export");
    stage
}

fn refused(lab: &Lab, data: &[u8], error: &str) {
    let stage = export_stage(lab, data);
    assert!(stage.get("geometry").is_none());
    assert_eq!(stage["gaps"], json!([format!("glb — {error}")]));
}

fn content_pipeline() {
    let lab = Lab::new();
    let mut manifest = json!({
        "reference": "ref", "source": "model", "glb": "export", "materials": "mat",
        "lighting": "rig", "scene": "scene", "frame": "frame"
    });
    for name in ["ref", "model", "export", "mat", "rig", "scene", "frame"] {
        lab.write(name, name);
    }
    lab.write("export", glb(|_| {}));
    // PNG 1x1: сигнатура, IHDR и место под CRC.
    let png: [u8; 33] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 0,
        0, 0, 0, 0, 0, 0, 0,
    ];
    lab.write("frame", png);

    let ready = inspect(&lab, &manifest, 0);
    assert_eq!(ready["next"], "human-review");
    assert!(ready["digest"]
        .as_str()
        .is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())));
    let stages = ready["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 5);
    assert!(stages.iter().all(|s| s["gaps"] == json!([])));
    assert_eq!(stages[2]["geometry"], json!({"triangles": 1, "meshes": 1}));
    assert_eq!(stages[4]["size"], json!([1, 1]));

    let future = SystemTime::now() + Duration::from_secs(60);
    let touch = |name: &str| {
        std::fs::File::options()
            .write(true)
            .open(lab.path(name))
            .unwrap()
            .set_modified(future)
            .unwrap();
    };
    let check = |manifest: &Value, next: &str, index: usize, gap: &str| {
        let result = inspect(&lab, manifest, 1);
        assert_eq!(result["next"], next);
        assert_eq!(result["digest"], Value::Null);
        assert_eq!(result["stages"][index]["gaps"], json!([gap]));
    };
    touch("rig");
    check(&manifest, "render", 4, "Нужна пересборка frame");
    touch("model");
    check(&manifest, "export", 2, "Нужна пересборка glb");
    manifest["source"] = json!("../");
    check(&manifest, "model", 1, "source — вне папки проекта");
}

pub fn run() {
    scenario(
        "корректный GLB: один треугольник и один mesh",
        &[15],
        || {
            let data = glb(|_| {});
            assert_eq!(data.len(), 588);
            let stage = export_stage(&Lab::new(), &data);
            assert_eq!(stage["geometry"], json!({"triangles": 1, "meshes": 1}));
            assert_eq!(stage["gaps"], json!([]));
        },
    );

    let full = glb(|_| {}).len();
    let cuts = [
        (16, 0, EMPTY),
        (17, 8, SHORT),
        (18, 12, SHORT),
        (19, 16, SHORT),
        (20, full - 8, HEADER),
        (21, full - 1, HEADER),
    ];
    for (id, length, error) in cuts {
        scenario(
            &format!("обрезанный GLB: длина {length} байт"),
            &[id],
            || {
                refused(&Lab::new(), &glb(|_| {})[..length], error);
            },
        );
    }
    scenario(
        "обрезанный файл вызывает ошибку",
        &[22],
        || {
            let (lab, data) = (Lab::new(), glb(|_| {}));
            for (_, length, error) in cuts {
                refused(&lab, &data[..length], error);
            }
        },
    );

    let headers = [
        (23, "magic", 0, 0),
        (24, "version", 4, 1),
        (25, "length", 8, full as u32 + 4),
    ];
    for (id, name, offset, value) in headers {
        scenario(
            &format!("неверный заголовок GLB: {name}"),
            &[id],
            || {
                refused(&Lab::new(), &patched(offset, value), HEADER);
            },
        );
    }
    scenario(
        "неверный заголовок вызывает ошибку",
        &[26],
        || {
            let lab = Lab::new();
            for (_, _, offset, value) in headers {
                refused(&lab, &patched(offset, value), HEADER);
            }
        },
    );

    scenario(
        "отсутствие POSITION вызывает ошибку",
        &[27],
        || {
            let data = glb(|gltf| gltf["meshes"][0]["primitives"][0]["attributes"] = json!({}));
            refused(&Lab::new(), &data, "GLB: неверная ссылка");
        },
    );
    scenario(
        "внешний buffer вызывает ошибку",
        &[28],
        || {
            let data = glb(|gltf| gltf["buffers"][0]["uri"] = json!("external.bin"));
            refused(&Lab::new(), &data, "GLB: URI запрещены");
        },
    );
    scenario(
        "content: проверка исходника, экспорта, шейдеров и кадра",
        &[29],
        content_pipeline,
    );
}

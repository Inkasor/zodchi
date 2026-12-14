use crate::lab::*;
use serde_json::{json, Value};
use std::fs;

fn setup(frames: &[usize]) -> Lab {
    let l = Lab::new();
    fs::create_dir_all(l.path("take/wide")).unwrap();
    let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    header.extend(32u32.to_be_bytes());
    header.extend(18u32.to_be_bytes());
    for n in frames {
        l.write(&format!("take/wide/{n:04}.png"), &header);
    }
    l
}
fn options(l: &Lab) -> Value {
    json!({"ffmpeg":l.tools.join("absent-ffmpeg"),"ffprobe":l.tools.join("absent-ffprobe"),
        "dir":l.path("take/wide"),"fps":30,"count":3,"width":32,"height":18,"output":l.path("take/video/wide.mp4")})
}
fn assemble(l: &Lab) -> Out {
    let mut c = l.product("node");
    let opts = options(l);
    c.arg(source().join("scripts/content-motion.mjs"))
        .args(["assemble", "take", "32", "30", "3"])
        .env("ZODCHI_FFMPEG", opts["ffmpeg"].as_str().unwrap())
        .env("ZODCHI_FFPROBE", opts["ffprobe"].as_str().unwrap());
    l.launch(&mut c, &[])
}
pub fn run() {
    for (id, frames, missing) in [
        (30, &[][..], 1),
        (31, &[2, 3], 1),
        (32, &[1, 3], 2),
        (33, &[1, 2], 3),
    ] {
        scenario(
            &format!("Reject incomplete sequence {frames:?}"),
            &[id],
            || {
                let l = setup(frames);
                let out = assemble(&l);
                assert!(
                    out.fail().stderr.contains("ENOENT")
                        && out.stderr.contains(&format!("{missing:04}.png")),
                    "{}",
                    out.stderr
                );
                assert!(!l.path("take/video/wide.mp4").exists());
                assert!(!l.path("take/video/report.json").exists());
            },
        );
    }
    scenario("Preserve preexisting export", &[34], || {
        let l = setup(&[1, 2, 3]);
        let data = b"existing output\0\x01\x02";
        l.write("take/video/wide.mp4", data);
        assert!(assemble(&l).fail().stderr.contains("EEXIST"));
        let detail = l.api("content-encode", "encode", json!([options(&l)]));
        assert!(detail["error"].as_str().unwrap().contains("уже существует"));
        assert_eq!(fs::read(l.path("take/video/wide.mp4")).unwrap(), data);
    });
}

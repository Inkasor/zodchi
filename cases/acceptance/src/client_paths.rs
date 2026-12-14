use crate::lab::codex_client::request;
use crate::lab::*;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const X64: (&str, &str) = ("codex-win32-x64", "x86_64-pc-windows-msvc");
const ARM64: (&str, &str) = ("codex-win32-arm64", "aarch64-pc-windows-msvc");
const NONE: &str = "codex: no native client on PATH";
const INVALID: &str = "codex: ZODCHI_CODEX_BIN is not an absolute native executable";
const JUNK: &[u8] = b"MZ fixture";

fn npm(dir: &Path, (package, triple): (&str, &str), sub: &str) -> PathBuf {
    put(dir.join("codex.cmd"), b"not parsed");
    let file = dir
        .join("node_modules")
        .join("@openai")
        .join("codex")
        .join("node_modules")
        .join("@openai")
        .join(package)
        .join("vendor")
        .join(triple)
        .join(sub)
        .join("codex.exe");
    put(&file, JUNK);
    file
}

// The only runnable client is a copy of this trusted test executable.
fn mock(file: &Path) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::copy(std::env::current_exe().unwrap(), file).unwrap();
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn locate(l: &Lab, dirs: &[&Path], windows: bool, arm: bool, explicit: Option<&Path>) -> Value {
    let path: Vec<_> = dirs.iter().map(|dir| text(dir)).collect();
    l.observe(json!({"op":"locate","path":path,"windows":windows,"arm":arm,"explicit":explicit.map(text)}))
}

fn found(file: &Path) -> Value {
    json!({"Ok":text(file)})
}

fn refused(reason: &str) -> Value {
    json!({"Err":reason})
}

fn on_windows() -> Result<(), &'static str> {
    if cfg!(windows) {
        Ok(())
    } else {
        Err(NONE)
    }
}

fn prove(l: &Lab, key: &str, dirs: &[PathBuf], explicit: Option<&Path>, outcome: Result<(), &str>) {
    l.queue(key, &request());
    put(l.job(key).join("dialogue.json"), "{}");
    let mut cmd = l.work_cmd(key, false);
    cmd.env_remove("ZODCHI_CODEX_BIN")
        .env("PATH", std::env::join_paths(dirs).unwrap());
    if let Some(bin) = explicit {
        cmd.env("ZODCHI_CODEX_BIN", bin);
    }
    l.launch(&mut cmd, &[]).ok();
    let done = json_file(l.job(key).join("final.json"));
    match outcome {
        Ok(()) => {
            assert_eq!(done["status"], "succeeded", "{key}: {done}");
            assert!(l.capture(key, "client.json").is_array());
        }
        Err(reason) => {
            assert_eq!(done["status"], "failed", "{key}: {done}");
            assert!(
                done["error"].as_str().unwrap().contains(reason),
                "{key}: {done}"
            );
            assert!(!l.job(key).join("client.json").exists());
        }
    }
}

fn found_layouts() {
    let l = Lab::gateway();
    let host_arm = cfg!(target_arch = "aarch64");
    for (tag, sub) in [("bin", "bin"), ("sub", "codex")] {
        let dir = l.dir.join(tag);
        let want = npm(&dir, X64, sub);
        mock(&want);
        for arm in [false, true] {
            assert_eq!(locate(&l, &[&dir], true, arm, None), found(&want));
        }
        prove(&l, tag, &[dir], None, on_windows());
    }
    for (tag, sub) in [("arm-bin", "bin"), ("arm-sub", "codex")] {
        let dir = l.dir.join(tag);
        let arm = npm(&dir, ARM64, sub);
        if host_arm {
            mock(&arm);
        }
        assert_eq!(locate(&l, &[&dir], true, true, None), found(&arm));
        assert_eq!(locate(&l, &[&dir], true, false, None), refused(NONE));
        let outcome = if host_arm { on_windows() } else { Err(NONE) };
        prove(
            &l,
            &format!("{tag}-only"),
            std::slice::from_ref(&dir),
            None,
            outcome,
        );
        let x64 = npm(&dir, X64, sub);
        if !host_arm {
            mock(&x64);
        }
        assert_eq!(locate(&l, &[&dir], true, true, None), found(&arm));
        assert_eq!(locate(&l, &[&dir], true, false, None), found(&x64));
        prove(&l, &format!("{tag}-both"), &[dir], None, on_windows());
    }
    let direct = l.dir.join("direct");
    mock(&direct.join(exe("codex")));
    prove(&l, "direct", &[direct], None, Ok(()));
}

fn strict_layouts() {
    let l = Lab::gateway();
    let rejected = |key: &str, dir: &Path| {
        assert_eq!(
            locate(&l, &[dir], true, false, None),
            refused(NONE),
            "{key}"
        );
        prove(&l, key, &[dir.to_path_buf()], None, Err(NONE));
    };
    let bare = l.dir.join("bare");
    mock(&npm(&bare, X64, "bin"));
    fs::remove_file(bare.join("codex.cmd")).unwrap();
    rejected("no-wrapper", &bare);
    fs::create_dir(bare.join("codex.cmd")).unwrap();
    rejected("wrapper-folder", &bare);
    let script = l.dir.join("script");
    let file = npm(&script, X64, "bin");
    put(&file, b"#!x");
    rejected("script", &script);
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    rejected("client-folder", &script);
    let unknown = l.dir.join("unknown");
    mock(&npm(&unknown, X64, ""));
    rejected("unknown-layout", &unknown);
}

fn order_and_overrides() {
    let l = Lab::gateway();
    let install = l.dir.join("install");
    let nested = npm(&install, X64, "bin");
    let direct_dir = l.dir.join("direct");
    let direct = direct_dir.join("codex.exe");
    put(&direct, JUNK);
    let runnable = direct_dir.join(exe("codex"));
    mock(&runnable);

    assert_eq!(locate(&l, &[&install], true, false, None), found(&nested));
    mock(&nested);
    prove(
        &l,
        "npm",
        std::slice::from_ref(&install),
        None,
        on_windows(),
    );
    put(&nested, JUNK);
    assert_eq!(
        locate(&l, &[&install, &direct_dir], true, false, None),
        found(&direct)
    );
    let both = [install.clone(), direct_dir.clone()];
    prove(&l, "direct-first", &both, None, Ok(()));
    assert_eq!(locate(&l, &[&install], false, false, None), refused(NONE));

    let nowhere = [l.dir.join("nowhere")];
    mock(&l.repo.join("codex.exe"));
    let bad = [PathBuf::from("codex.exe"), l.dir.join("missing.exe")];
    for (index, bin) in bad.iter().enumerate() {
        assert_eq!(
            locate(&l, &[&install], true, false, Some(bin)),
            refused(INVALID)
        );
        let key = format!("invalid-{index}");
        prove(&l, &key, &nowhere, Some(bin), Err(INVALID));
    }
    prove(&l, "nowhere", &nowhere, None, Err(NONE));
    assert_eq!(
        locate(&l, &[&install], true, false, Some(&direct)),
        found(&direct)
    );
    prove(&l, "override", &[install], Some(&runnable), Ok(()));

    let relative_dir = l.repo.join("relative");
    let relative_nested = npm(&relative_dir, X64, "bin");
    let relative_direct = relative_dir.join(exe("codex"));
    mock(&relative_nested);
    mock(&relative_direct);
    let relative = PathBuf::from("relative");
    assert_eq!(locate(&l, &[&relative], true, false, None), refused(NONE));
    prove(
        &l,
        "relative",
        std::slice::from_ref(&relative),
        None,
        Err(NONE),
    );
    put(&relative_nested, JUNK);
    put(&relative_direct, JUNK);
    let mixed = [l.dir.join("nowhere"), relative, direct_dir];
    prove(&l, "skip-relative", &mixed, None, Ok(()));
}

pub fn run() {
    scenario(
        "npm client layouts are found by architecture",
        &[452],
        found_layouts,
    );
    scenario(
        "incomplete or unknown npm layouts are refused",
        &[453],
        strict_layouts,
    );
    scenario(
        "client lookup order and explicit overrides",
        &[454],
        order_and_overrides,
    );
}

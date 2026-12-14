//! Offline releases. The PowerShell adapter only binds the HTTP ports, logs
//! the requested URLs and returns the bytes supplied by this scenario.
use crate::{lab::*, transition::*};
use serde_json::json;
use std::fs;
const OLD: &str = "0.0.2";
const NEW: &str = env!("CARGO_PKG_VERSION");
const MIRROR: &str = r#"
$ErrorActionPreference='Stop'
$fixture=Get-Content -LiteralPath $env:FIXTURE -Raw|ConvertFrom-Json
function Invoke-RestMethod{
 param($Method,$Uri,$Headers,$TimeoutSec)
 [IO.File]::AppendAllText($env:CALLS,"$Method $Uri"+[Environment]::NewLine)
 $fixture.release
}
function Invoke-WebRequest{
 param([switch]$UseBasicParsing,$Uri,$OutFile,$TimeoutSec)
 [IO.File]::AppendAllText($env:CALLS,"GET $Uri"+[Environment]::NewLine)
 Copy-Item -LiteralPath $fixture.files.$Uri -Destination $OutFile
}
& $env:ENTRY -InstallRoot $env:DEST
"#;
fn update(l: &Lab, id: u16, expected: &str, count: usize, error: Option<&str>) {
    let zip = archive();
    let name = zip.file_name().unwrap().to_str().unwrap();
    let side = format!("{name}.sha256");
    let tag = match id {
        577 => "v9.9.9-rc".into(),
        579 => "v0.0.1".into(),
        _ => format!("v{NEW}"),
    };
    let base = format!("https://github.com/Inkasor/zodchi/releases/download/{tag}/");
    let uri = format!("{base}{name}");
    let extra = format!("{base}{side}");
    let hash = format!(
        "sha256:{}",
        if id == 580 {
            "0".repeat(64)
        } else {
            digest(&zip)
        }
    );
    let mut assets = vec![json!({"name":name,"browser_download_url":uri,"digest":hash})];
    if id != 582 {
        assets.push(json!({"name":side,"browser_download_url":extra,"digest":hash}));
    }
    let src = if id == 5800 {
        let path = l.dir.join("short.zip");
        put(&path, b"PK");
        path
    } else {
        zip.clone()
    };
    let check = if id == 581 {
        let path = l.dir.join("wrong.sha256");
        put(&path, format!("{}  {name}\n", "0".repeat(64)));
        path
    } else {
        zip.with_extension("zip.sha256")
    };
    let metadata = json!({"release":{"draft":false,"prerelease":id==578,"tag_name":tag,"assets":assets},"files":{(uri.clone()):src,(extra.clone()):check}});
    let fixture = l.dir.join("fixture.json");
    let calls = l.dir.join("http.txt");
    put(&fixture, metadata.to_string());
    put(&calls, "");
    let mut cmd = l.product("pwsh.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", MIRROR])
        .env("FIXTURE", fixture)
        .env("DEST", &l.repo)
        .env("ENTRY", source().join("scripts/update.ps1"))
        .env("CALLS", &calls);
    let out = l.launch(&mut cmd, &[]);
    if let Some(message) = error {
        assert!(
            out.fail().stderr.contains(message),
            "expected {message}, got {}",
            out.stderr
        );
    } else {
        out.ok();
    }
    let log = read(calls);
    let mut rows = log.lines();
    assert_eq!(
        rows.next(),
        Some("Get https://api.github.com/repos/Inkasor/zodchi/releases/latest")
    );
    let urls: Vec<_> = rows.collect();
    assert_eq!(urls.len(), count);
    if count > 0 {
        assert_eq!(urls, [format!("GET {extra}"), format!("GET {uri}")]);
    }
    assert_eq!(active(&l.repo), expected);
    assert!(entries(&l.repo, "u-", "").is_empty());
    if expected == OLD {
        assert!(!l.path(NEW).exists());
    } else {
        assert!(l.path(NEW).join("bin/zodchi.exe").is_file());
    }
}
pub fn run() {
    let l = Lab::new();
    pointer(&l.repo, OLD);
    for (id, name, downloads, message) in [
        (577, "reject invalid release tag", 0, None),
        (578, "skip prerelease", 0, None),
        (579, "skip earlier release", 0, None),
        (
            580,
            "reject invalid release digest",
            2,
            Some("GitHub digest mismatch"),
        ),
        (581, "reject invalid sidecar", 2, Some("Sidecar mismatch")),
        (582, "require sidecar", 0, Some("Invalid asset")),
    ] {
        scenario(name, &[id], || {
            update(&l, id, OLD, downloads, message);
            if id == 580 {
                update(&l, 5800, OLD, 2, Some("GitHub digest mismatch"));
            }
        });
    }
    scenario("validate, unpack and switch", &[583], || {
        update(&l, 583, NEW, 2, None)
    });
    scenario("repeat without downloads", &[584], || {
        update(&l, 584, NEW, 0, None)
    });
    let hook = l.path(NEW).join("scripts/sync-skills.ps1");
    scenario(
        "keep installed CLI on bad plugin registration",
        &[585],
        || {
            assert!(hook.is_file());
            l.write(
                "skill-clients.json",
                r#"{"version":1,"clients":["not-a-client"]}"#,
            );
            update(
                &l,
                585,
                NEW,
                0,
                Some(&format!("CLI already at {NEW}, but skill sync failed")),
            );
        },
    );
    scenario(
        "retry synchronization at the existing version",
        &[586],
        || {
            let original = fs::read(&hook).unwrap();
            let hash = digest(&hook);
            let marker = l.path("sync-hook-marker.txt");
            assert!(!marker.exists());
            put(
                &hook,
                r#"param([string]$InstallRoot)
[IO.File]::WriteAllText((Join-Path $InstallRoot 'sync-hook-marker.txt'),"invoked $InstallRoot")
"#,
            );
            l.write("skill-clients.json", r#"{"version":1,"clients":["codex"]}"#);
            update(&l, 586, NEW, 0, None);
            assert_eq!(read(&marker), format!("invoked {}", l.repo.display()));
            put(&hook, original);
            assert_eq!(digest(&hook), hash);
        },
    );
}

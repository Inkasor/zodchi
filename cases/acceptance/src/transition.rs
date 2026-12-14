//! Run the shipping installer on the actual ZIP. All clients and scheduling stay off here.
use crate::lab::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn archive() -> PathBuf {
    let zip = PathBuf::from(
        std::env::var_os("ZODCHI_E2E_ARCHIVE")
            .expect("set ZODCHI_E2E_ARCHIVE to the Windows release ZIP"),
    );
    assert!(zip.is_absolute() && zip.is_file());
    assert_eq!(
        zip.file_name().unwrap().to_str().unwrap(),
        format!("zodchi-{}-windows-x64.zip", env!("CARGO_PKG_VERSION"))
    );
    assert!(zip.with_extension("zip.sha256").is_file());
    zip
}
pub fn digest(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}
pub fn pointer(path: &Path, version: &str) {
    put(
        path.join("current.json"),
        json!({"version":version}).to_string(),
    );
}
pub fn active(path: &Path) -> String {
    json_file(path.join("current.json"))["version"]
        .as_str()
        .unwrap()
        .to_string()
}
pub fn entries(path: &Path, start: &str, end: &str) -> Vec<PathBuf> {
    fs::read_dir(path)
        .unwrap()
        .map(|x| x.unwrap().path())
        .filter(|p| {
            let name = p.file_name().unwrap().to_str().unwrap();
            name.starts_with(start) && name.ends_with(end)
        })
        .collect()
}
fn zip_digests(l: &Lab) -> Value {
    let mut cmd = l.command("pwsh.exe");
    cmd.env("ZIP_PATH",archive()).args(["-NoProfile","-NonInteractive","-Command",r#"
$ErrorActionPreference="Stop"
$zip=[IO.Compression.ZipFile]::OpenRead($env:ZIP_PATH)
try{
 $data=foreach($f in $zip.Entries){
  $name=$f.FullName.Replace('\','/')
  if($name -cin 'scripts/zodchi.ps1','scripts/update.ps1'){
   $stream=$f.Open()
   try{[pscustomobject]@{name=$name;sha256=[Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant()}}finally{$stream.Dispose()}
  }
 }
 ConvertTo-Json -InputObject @($data) -Compress
}finally{$zip.Dispose()}
"#]);
    execute(&mut cmd, &[]).ok_json()
}
pub(crate) fn install(l: &Lab, root: &Path) -> Out {
    let mut cmd = l.product("pwsh.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(source().join("scripts/install.ps1"))
        .args(["-Client", "cli", "-NoAutoUpdate", "-Archive"])
        .arg(archive())
        .arg("-InstallRoot")
        .arg(root);
    l.launch(&mut cmd, &[])
}
fn keep(root: &Path) {
    assert!(entries(root, "update.ps1.", ".bak").is_empty());
    assert!(!root.join("skill-clients.json").exists());
    assert!(entries(root, "current-", ".tmp").is_empty());
}
fn scripts(root: &Path) -> [String; 2] {
    [
        digest(&root.join("zodchi.ps1")),
        digest(&root.join("update.ps1")),
    ]
}
pub fn run() {
    const NEW: &str = env!("CARGO_PKG_VERSION");
    let l = Lab::new();
    let fresh = l.dir.join("CLI installation");
    scenario("fresh installation from ZIP", &[573], || {
        assert!(!fresh.exists());
        install(&l, &fresh).ok();
        assert_eq!(active(&fresh), NEW);
        assert!(fresh.join(NEW).join("bin/zodchi.exe").is_file());
        let original = zip_digests(&l);
        let entries = original.as_array().unwrap();
        assert_eq!(entries.len(), 2);
        for name in ["zodchi.ps1", "update.ps1"] {
            let row = entries
                .iter()
                .find(|r| r["name"] == format!("scripts/{name}"))
                .unwrap();
            assert_eq!(row["sha256"], digest(&fresh.join(name)));
        }
        keep(&fresh);
    });
    scenario(
        "switch from 1.0.14 with local preset intact",
        &[574],
        || {
            pointer(&fresh, "1.0.14");
            fs::create_dir(fresh.join("1.0.14")).unwrap();
            let marker = fresh.join("presets/user-marker.json");
            put(&marker, r#"{"preset":"user-marker"}"#);
            let before = (scripts(&fresh), digest(&marker));
            let out = install(&l, &fresh);
            let text = format!("Switched active version from 1.0.14 to {NEW},");
            assert_eq!(
                out.ok()
                    .stdout
                    .lines()
                    .filter(|s| s.starts_with(&text))
                    .count(),
                1
            );
            assert_eq!(active(&fresh), NEW);
            let backups = entries(&fresh, "current-", ".bak");
            assert_eq!(backups.len(), 1);
            assert_eq!(json_file(&backups[0])["version"], "1.0.14");
            assert!(fresh.join("1.0.14").is_dir());
            assert_eq!(before, (scripts(&fresh), digest(&marker)));
            keep(&fresh);
        },
    );
    for (id, version, error) in [
        (575, "1.0.14", "Different script at"),
        (576, "9.9.9", "Different active version 9.9.9"),
    ] {
        scenario(error, &[id], || {
            let root = l.dir.join(format!("existing {version}"));
            fs::create_dir_all(root.join(version)).unwrap();
            pointer(&root, version);
            for name in ["zodchi.ps1", "update.ps1"] {
                fs::copy(fresh.join(name), root.join(name)).unwrap();
            }
            if id == 575 {
                put(root.join("update.ps1"), "# custom updater\n");
            }
            let snap = || (scripts(&root), digest(&root.join("current.json")));
            let before = snap();
            let out = install(&l, &root);
            assert!(out.fail().stderr.contains(error), "{}", out.stderr);
            assert_eq!(before, snap());
            assert_eq!(active(&root), version);
            if id == 575 {
                assert!(!root.join(NEW).exists());
            }
            assert!(entries(&root, "current-", ".bak").is_empty());
            keep(&root);
        });
    }
}

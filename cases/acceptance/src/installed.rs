//! Install the same release twice and use the installed Windows entry point.
use crate::{archive, lab::*, transition};
pub fn run() {
    let l = Lab::new();
    let root = l.dir.join("Windows CLI");
    let version = env!("CARGO_PKG_VERSION");
    let program = || {
        let mut c = l.product("pwsh.exe");
        c.args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(root.join("zodchi.ps1"));
        c
    };
    scenario(
        "Repeat installation from the identical ZIP retains a valid launcher",
        &[606],
        || {
            for _ in 0..2 {
                transition::install(&l, &root).ok();
                assert_eq!(transition::active(&root), version);
                assert_eq!(
                    l.launch(program().arg("--version"), &[]).ok().text(),
                    format!("zodchi {version}")
                );
            }
        },
    );
    scenario(
        "Run guide and export a complete deck through the installed launcher",
        &[607],
        || {
            archive::guide(&l, &mut program());
            archive::deck(&l, &root.join(version), &mut program());
        },
    );
}

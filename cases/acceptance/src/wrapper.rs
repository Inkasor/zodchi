//! A passive cycle entry prints only the two variables selected by the real launcher.
use crate::lab::*;
use serde_json::json;
use std::fs;

pub fn run() {
    for (id, cmd, gateway, roles, defaults) in [
        (563, "run", false, false, true),
        (564, "check", false, false, false),
        (565, "run", true, true, true),
        (566, "run", true, false, true),
        (567, "run", false, true, true),
        (568, "check", true, true, false),
        (569, "work", false, false, true),
        (570, "work", true, true, true),
        (571, "preset", false, false, false),
        (572, "history", false, false, false),
    ] {
        scenario(
            &format!("launcher {cmd} gateway={gateway} roles={roles}"),
            &[id],
            || {
                let l = Lab::new();
                let root = &l.repo;
                let gw = |version: &str| root.join(version).join("bin").join("zodchi-gateway.exe");
                let dir = |version: &str| root.join(version).join("roles");
                for v in ["1.2.3", "override"] {
                    put(gw(v), "{}");
                    put(dir(v).join("text.json"), "{}");
                }
                fs::copy(source().join("scripts/zodchi.ps1"), l.path("zodchi.ps1")).unwrap();
                l.write("current.json", r#"{"version":"1.2.3"}"#);
                l.write("1.2.3/scripts/cycle.mjs",r#"const {Z3_GATEWAY=null,ZODCHI_ROLES=null}=process.env;
console.log(JSON.stringify({Z3_GATEWAY,ZODCHI_ROLES}).replace(/[\u007f-\uffff]/g,c=>'\\u'+c.charCodeAt(0).toString(16).padStart(4,'0')));"#);
                let mut c = l.product("pwsh.exe");
                c.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-File",
                    "zodchi.ps1",
                    "project",
                    cmd,
                ]);
                if gateway {
                    c.env("Z3_GATEWAY", gw("override"));
                }
                if roles {
                    c.env("ZODCHI_ROLES", dir("override"));
                }
                let value = l.launch(&mut c, &[]).ok_json();
                let expected = json!({
                    "Z3_GATEWAY":(gateway||defaults).then(||gw(if gateway{"override"}else{"1.2.3"})),
                    "ZODCHI_ROLES":(roles||defaults).then(||dir(if roles{"override"}else{"1.2.3"}))
                });
                assert_eq!(value, expected);
            },
        );
    }
}

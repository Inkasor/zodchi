use crate::Case;
use zodchi_community::guard::sandboxed;

pub const CASES: &[Case] = &[("community-guard", line)];

fn line() {
    let arguments = ["--check".to_owned(), "-c".to_owned(), "a b".to_owned()];
    for windows in [true, false] {
        let line = sandboxed(windows, "/bin/node", &arguments);
        let at = line.iter().position(|part| part == "--").unwrap();
        let (settings, command) = line.split_at(at);
        assert_eq!(settings[0], "sandbox");
        assert!(settings.contains(&r#"sandbox_mode="workspace-write""#.to_owned()));
        assert!(settings.contains(&"sandbox_workspace_write.network_access=false".to_owned()));
        let mxc = settings.contains(&r#"windows.sandbox="mxc""#.to_owned());
        assert_eq!(mxc, windows);
        // A project argument that looks like a setting stays behind the separator.
        assert_eq!(command, ["--", "/bin/node", "--check", "-c", "a b"]);
    }
}

//! Commands of a project run inside the sandbox of the host, never with the rights of Zodchi.

/// Arguments of the Codex client that run `program` in its workspace sandbox without network.
/// The program must be an absolute path that was found before the project was read.
pub fn sandboxed(windows: bool, program: &str, arguments: &[String]) -> Vec<String> {
    let mut line = vec![
        "sandbox".to_owned(),
        "-c".to_owned(),
        r#"sandbox_mode="workspace-write""#.to_owned(),
        "-c".to_owned(),
        "sandbox_workspace_write.network_access=false".to_owned(),
    ];
    if windows {
        line.extend(["-c".to_owned(), r#"windows.sandbox="mxc""#.to_owned()]);
    }
    line.extend(["--".to_owned(), program.to_owned()]);
    line.extend_from_slice(arguments);
    line
}

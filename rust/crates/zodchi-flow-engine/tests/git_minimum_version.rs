use zodchi_flow_engine::checks::git_version_supported;

const REFUSAL: &str = "Git 2.39 or newer is required, found";
const ADVICE: &str = "Update Git and run the command again.";

#[test]
fn a_supported_git_is_accepted() {
    for output in [
        "git version 2.39.0\n",
        "git version 2.39.3 (Apple Git-146)\n",
        "git version 2.56.1.windows.1\r\n",
        "git version 2.100.0\n",
        "git version 3.0.0\n",
        "git version 10.1\n",
    ] {
        assert!(git_version_supported(output).is_ok(), "{output:?}");
    }
}

#[test]
fn an_older_git_is_refused_with_the_found_version() {
    for (output, found) in [
        ("git version 2.34.1\n", "2.34.1"),
        ("git version 2.38.9.windows.2\r\n", "2.38.9.windows.2"),
        ("git version 2.9.5\n", "2.9.5"),
        ("git version 1.9\n", "1.9"),
        ("git version 2.30.2 (Apple Git-130)\n", "2.30.2"),
    ] {
        let error = git_version_supported(output).unwrap_err();
        assert_eq!(
            error.0,
            format!("{REFUSAL} {found}. {ADVICE}"),
            "{output:?}"
        );
    }
}

#[test]
fn an_unrecognized_answer_does_not_block_the_run() {
    for output in [
        "",
        "\n",
        "git version\n",
        "git version next\n",
        "git version 2.x.1\n",
        "something else 1.0\n",
    ] {
        assert!(git_version_supported(output).is_ok(), "{output:?}");
    }
}

#[test]
fn the_launch_check_accepts_the_git_of_this_machine() {
    // Every machine that runs this suite has Bash and a supported Git: the launch check passes there.
    zodchi_flow_engine::checks::preflight().unwrap();
}

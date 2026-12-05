use crate::{Exit, HELP_FLAGS, USAGE};
use serde_json::json;

const FLOW_PREFIX: &str = "zodchi flow ";

// The root synopsis is part of the CLI contract. These forms complete the
// commands whose parser accepts more than the synopsis describes.
pub(crate) const DETAILED_USAGE: &str = "zodchi flow status <run-id> [--short [--json] | --handoff [--text]]
       zodchi flow runs [--active] [--live] [--repo <directory>] [--short]
       zodchi flow attention [--repo <directory>] [--short] [--json]
       zodchi flow wait <run-id>... [--timeout-min N]
       zodchi flow wait --all [--repo <directory>] [--timeout-min N]
       zodchi flow wait <run-id>... --on stage [--after <cursor|start>] [--timeout-min N] [--json]
       zodchi flow wait --all --on stage [--repo <directory>] [--after <cursor|start>] [--timeout-min N] [--json]
       zodchi flow budget <run-id> --add-calls <n> [--add-minutes <n>]
       zodchi flow budget <run-id> --add-minutes <n>
       zodchi flow land-package <run-id> --onto <branch-ref> --expect <full-oid> [--owner-accepted]";

pub(crate) fn is_control(name: &str) -> bool {
    matches!(
        name,
        "status"
            | "wait"
            | "runs"
            | "attention"
            | "guide"
            | "cancel"
            | "close"
            | "cleanup"
            | "integrate"
            | "land"
            | "land-package"
            | "wave"
            | "budget"
            | "remark"
            | "reply"
            | "apply"
            | "list"
    )
}

pub(crate) fn path(args: &[String]) -> Option<&[String]> {
    let (flag, path) = args.split_last()?;
    if HELP_FLAGS.contains(&flag.as_str())
        && (path.len() <= 1 || matches!(path, [name, _] if name == "wave"))
    {
        return Some(path);
    }
    None
}

pub(crate) fn command_form(line: &str) -> Option<&str> {
    let line = line.trim_start();
    line.strip_prefix("Usage: ")
        .unwrap_or(line)
        .strip_prefix(FLOW_PREFIX)
}

pub(crate) fn usage_for(path: &[String]) -> Option<Exit> {
    let matches_path = |form: &&str| {
        form.split_whitespace()
            .take(path.len())
            .eq(path.iter().map(String::as_str))
    };
    let forms = |usage: &'static str| usage.lines().filter_map(command_form).filter(matches_path);
    let mut detailed = forms(DETAILED_USAGE);
    let (first, forms) = if let Some(first) = detailed.next() {
        (first, detailed)
    } else {
        let mut synopsis = forms(USAGE);
        (synopsis.next()?, synopsis)
    };
    let mut usage = format!("Usage: {FLOW_PREFIX}{first}");
    for form in forms {
        usage.push_str(&format!("\n       {FLOW_PREFIX}{form}"));
    }
    Some(Exit {
        code: 0,
        result: json!({ "usage": usage }),
    })
}

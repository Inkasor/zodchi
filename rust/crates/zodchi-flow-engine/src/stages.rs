//! Public stages projected from the steps workflows write to their journals.

use serde_json::{json, Value};
use zodchi_core::util::parse_iso_ms;

/// A point in a public stage, with its entry time retained across technical records.
#[derive(Clone, Copy, Default)]
pub struct StagePoint<'a> {
    pub name: Option<&'a str>,
    pub round: Option<u64>,
    pub attempt: Option<u64>,
    pub since: Option<&'a str>,
    pub queued_behind: Option<&'a str>,
}

impl StagePoint<'_> {
    pub fn describe(self, row: &mut Value, as_of_ms: Option<i128>) {
        if let Some(name) = self.name {
            row["stage"] = json!(name);
        }
        if let Some(round) = self.round {
            row["round"] = json!(round);
        }
        if let Some(attempt) = self.attempt {
            row["attempt"] = json!(attempt);
        }
        if let Some(holder) = self.queued_behind {
            row["queuedBehind"] = json!(holder);
        }
        row["stageSince"] = json!(self.since);
        row["elapsedSec"] = json!(self
            .since
            .and_then(parse_iso_ms)
            .zip(as_of_ms)
            .map(|(since, end)| (end.saturating_sub(since).max(0) / 1000) as u64));
    }
}

const STAGES: &[(&str, &[(&str, &str)])] = &[
    (
        "release-sequence",
        &[
            ("pull request", "pull-request"),
            ("review and CI", "review-and-ci"),
            ("squash merge", "merge"),
            ("verify release", "release-verification"),
            ("annotated tag", "tag"),
            ("release assets", "publication"),
            ("install release", "installation"),
        ],
    ),
    (
        "code-package",
        &[
            ("write", "writer"),
            ("fix", "writer"),
            ("checks", "checks"),
            ("verify full", "checks"),
            ("review", "review"),
            ("close", "close"),
        ],
    ),
    (
        "branch-review",
        &[
            ("verify", "checks"),
            ("architecture", "architecture"),
            ("review", "review"),
        ],
    ),
    (
        "research",
        &[
            ("constraints", "constraints"),
            ("prompts", "experts"),
            ("ask q", "experts"),
            ("collect", "experts"),
            ("check f", "fact-check"),
            ("facts", "fact-check"),
        ],
    ),
    (
        "repo-audit",
        &[("compare", "comparison"), ("report", "report")],
    ),
    (
        "design-brief",
        &[
            ("plan", "facts"),
            ("replan", "facts"),
            ("facts", "facts"),
            ("draft", "draft"),
            ("fix", "draft"),
            ("review", "review"),
            ("review fix", "review"),
        ],
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stage<'a> {
    pub name: &'a str,
    pub round: Option<u64>,
    pub attempt: Option<u64>,
    /// Writer continuations have their own model calls and share the parent step's stage.
    pub continuation_of: Option<&'a str>,
}

pub fn has_stage_table(workflow: &str) -> bool {
    table(workflow).is_some()
}

/// Distinct public stage labels in the order declared by the table.
/// A workflow without a table derives its labels from recorded steps.
pub fn declared_labels(workflow: &str) -> Option<Vec<&'static str>> {
    table(workflow).map(|steps| {
        let mut labels = Vec::new();
        for &(_, label) in steps {
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        labels
    })
}

fn table(workflow: &str) -> Option<&'static [(&'static str, &'static str)]> {
    STAGES
        .iter()
        .find_map(|(name, steps)| (*name == workflow).then_some(*steps))
}

/// Map a recorded step to its stage and the counters that can be inferred from its name.
/// Administrative steps in a workflow with a stage table leave its current stage in place.
pub fn public_stage<'a>(workflow: &str, recorded_step: &'a str) -> Option<Stage<'a>> {
    let continuation_of = (workflow == "code-package")
        .then(|| strip_index(recorded_step, " continue "))
        .flatten();
    let step = continuation_of.unwrap_or(recorded_step);
    let (mut stem, mut round, mut attempt) = split_counters(step);
    match workflow {
        "code-package" if stem == "write" => round = Some(0),
        "branch-review" => round = Some(1),
        "research" => {
            // Question and fact batch indices enumerate calls inside a single stage.
            stem = ["ask q", "check f"]
                .into_iter()
                .find(|prefix| step.strip_prefix(prefix).and_then(number).is_some())
                .unwrap_or(stem);
        }
        "design-brief" => {
            // `facts N` is one of several source questions in the facts stage.
            round = Some(1);
            attempt = None;
        }
        _ => {}
    }
    let name = match table(workflow) {
        Some(steps) => steps
            .iter()
            .find_map(|(step, stage)| (*step == stem).then_some(*stage))?,
        None if !stem.is_empty() => stem,
        None => return None,
    };
    Some(Stage {
        name,
        round,
        attempt,
        continuation_of,
    })
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn strip_index<'a>(step: &'a str, separator: &str) -> Option<&'a str> {
    let (stem, index) = step.rsplit_once(separator)?;
    number(index).map(|_| stem)
}

fn split_counters(step: &str) -> (&str, Option<u64>, Option<u64>) {
    if let Some((stem, suffix)) = step.rsplit_once(' ') {
        if let Some((round, attempt)) = suffix.split_once('.') {
            if let (Some(round), Some(attempt)) = (number(round), number(attempt)) {
                return (stem, Some(round), Some(attempt));
            }
        } else if let Some(round) = number(suffix) {
            return (stem, Some(round), None);
        }
    }
    (step, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_cover_the_recorded_workflow_steps() {
        for (workflow, cases) in [
            (
                "code-package",
                &[
                    ("write", "writer"),
                    ("fix 2.3", "writer"),
                    ("checks 1", "checks"),
                    ("checks 2.3", "checks"),
                    ("verify full", "checks"),
                    ("review 2", "review"),
                    ("close 1", "close"),
                ][..],
            ),
            (
                "branch-review",
                &[
                    ("verify", "checks"),
                    ("architecture", "architecture"),
                    ("review", "review"),
                ][..],
            ),
            (
                "research",
                &[
                    ("constraints", "constraints"),
                    ("prompts", "experts"),
                    ("ask q2", "experts"),
                    ("collect", "experts"),
                    ("check f3", "fact-check"),
                    ("facts", "fact-check"),
                ][..],
            ),
            (
                "design-brief",
                &[
                    ("plan", "facts"),
                    ("replan", "facts"),
                    ("facts 1", "facts"),
                    ("facts 2", "facts"),
                    ("draft", "draft"),
                    ("fix", "draft"),
                    ("review", "review"),
                    ("review fix", "review"),
                ][..],
            ),
        ] {
            assert!(has_stage_table(workflow));
            for (step, expected) in cases {
                assert_eq!(
                    public_stage(workflow, step).unwrap().name,
                    *expected,
                    "{workflow}: {step}"
                );
            }
        }
        for step in [
            "gate",
            "claim",
            "private checkout",
            "setup write",
            "setup close 2",
            "apply write",
            "apply fix 1.2",
            "apply close 2",
            "commit 1",
            "pin candidate",
            "review gaps 2",
            "not-converging 1",
            "result",
        ] {
            assert_eq!(public_stage("code-package", step), None, "{step}");
        }
        for (workflow, step) in [
            ("branch-review", "result"),
            ("research", "owner decisions"),
            ("research", "apply decisions"),
            ("design-brief", "repository evidence"),
            ("design-brief", "task screening"),
            ("design-brief", "review clarifications"),
            ("design-brief", "publish brief"),
        ] {
            assert_eq!(public_stage(workflow, step), None, "{workflow}: {step}");
        }
    }

    #[test]
    fn counters_and_continuations_follow_the_workflow_steps() {
        let continued = public_stage("code-package", "fix 2.3 continue 4").unwrap();
        assert_eq!(
            continued,
            Stage {
                name: "writer",
                round: Some(2),
                attempt: Some(3),
                continuation_of: Some("fix 2.3")
            }
        );
        assert_eq!(
            public_stage("code-package", "write continue 1")
                .unwrap()
                .round,
            Some(0)
        );
        assert_eq!(
            public_stage("code-package", "close 2 continue 1")
                .unwrap()
                .continuation_of,
            Some("close 2")
        );
        assert_eq!(
            public_stage("research", "ask q1"),
            public_stage("research", "ask q2")
        );
        assert_eq!(
            public_stage("research", "check f1"),
            public_stage("research", "check f2")
        );
        assert_eq!(
            public_stage("design-brief", "plan"),
            public_stage("design-brief", "facts 4")
        );
        assert!(!has_stage_table("other"));
        assert_eq!(
            public_stage("other", "run command 12.3").unwrap(),
            Stage {
                name: "run command",
                round: Some(12),
                attempt: Some(3),
                continuation_of: None,
            }
        );
    }
}

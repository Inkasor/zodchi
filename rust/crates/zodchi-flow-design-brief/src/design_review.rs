use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use zodchi_flow_engine::review_contract;

#[derive(Debug, PartialEq, Eq)]
pub enum DesignReviewAction {
    Draft,
    Review,
    Fix,
    ReviewFix,
    Fix2 {
        draft: &'static str,
        review: &'static str,
        owner_answer: String,
    },
    ReviewFix2 {
        previous_review: &'static str,
    },
    WaitForDraft(&'static str),
    WaitForClarifications {
        draft: &'static str,
        review: &'static str,
        question: String,
    },
    Finish {
        draft: &'static str,
        review: &'static str,
        approved: bool,
        stopped_by_owner: bool,
        review_screening: Option<String>,
    },
}

pub(crate) fn owner_reply<'a>(events: &'a [Value], step: &str) -> Option<&'a str> {
    events
        .iter()
        .rev()
        .find(|event| event["step"] == step && event["kind"] == "rerun")?["ownerAnswer"]
        .as_str()
        .map(str::trim)
}

pub fn design_review_action(steps: &Map<String, Value>, events: &[Value]) -> DesignReviewAction {
    use DesignReviewAction::*;
    for (draft, review, write, inspect) in [
        ("draft", "review", Draft, Review),
        ("fix", "review fix", Fix, ReviewFix),
    ] {
        let Some(candidate) = steps.get(draft) else {
            return write;
        };
        if candidate["ownerDecisions"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            return WaitForDraft(draft);
        }
        let Some(verdict) = steps.get(review) else {
            return inspect;
        };
        let clear = review_contract::blocking_findings(verdict).next().is_none();
        let approved = verdict["verdict"] == "approved" && clear;
        let clarification = verdict["verdict"] == "blocked"
            || (clear
                && verdict["findings"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty()))
            || (draft == "fix" && verdict["verdict"] == "changes_requested");
        if clarification {
            let answer = owner_reply(events, "review clarifications");
            if answer.is_some_and(|text| text.lines().next() == Some("revise")) {
                let Some(revised) = steps.get("fix 2") else {
                    let (draft, review) = if steps.contains_key("fix") {
                        ("fix", "review fix")
                    } else {
                        ("draft", "review")
                    };
                    return Fix2 {
                        draft,
                        review,
                        owner_answer: answer.unwrap_or_default().to_owned(),
                    };
                };
                if revised["ownerDecisions"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
                {
                    return WaitForDraft("fix 2");
                }
                let Some(final_review) = steps.get("review fix 2") else {
                    return ReviewFix2 {
                        previous_review: if steps.contains_key("review fix") {
                            "review fix"
                        } else {
                            "review"
                        },
                    };
                };
                return Finish {
                    draft: "fix 2",
                    review: "review fix 2",
                    approved: final_review["verdict"] == "approved"
                        && review_contract::blocking_findings(final_review)
                            .next()
                            .is_none(),
                    stopped_by_owner: false,
                    review_screening: review_screening(steps),
                };
            }
            match answer {
                Some("Accept with clarifications" | "accept") => {
                    return Finish {
                        draft,
                        review,
                        approved: true,
                        stopped_by_owner: false,
                        review_screening: review_screening(steps),
                    }
                }
                Some("Stop" | "stop") => {
                    return Finish {
                        draft,
                        review,
                        approved: false,
                        stopped_by_owner: true,
                        review_screening: review_screening(steps),
                    }
                }
                _ => {
                    return WaitForClarifications {
                        draft,
                        review,
                        question: review_question(verdict, steps),
                    }
                }
            }
        }
        if approved || draft == "fix" {
            return Finish {
                draft,
                review,
                approved,
                stopped_by_owner: false,
                review_screening: review_screening(steps),
            };
        }
    }
    unreachable!("the final review produces an outcome")
}

fn review_screening(steps: &Map<String, Value>) -> Option<String> {
    let mut fields: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    for (step, review) in steps
        .iter()
        .filter(|(step, _)| matches!(step.as_str(), "review" | "review fix" | "review fix 2"))
    {
        for entry in review["rejectedLines"].as_array().into_iter().flatten() {
            if let (Some(field), Some(reason)) = (entry["field"].as_str(), entry["reason"].as_str())
            {
                fields
                    .entry((step.as_str(), field))
                    .or_default()
                    .insert(reason);
            }
        }
    }
    (!fields.is_empty()).then(|| {
        format!(
            "Review screening removed text from {} field(s): {}.",
            fields.len(),
            fields
                .into_iter()
                .map(|((step, field), reasons)| format!(
                    "{step}: {field} ({})",
                    reasons.into_iter().collect::<Vec<_>>().join(", ")
                ))
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
}

fn review_question(review: &Value, steps: &Map<String, Value>) -> String {
    let mut question = if review["verdict"] == "blocked" {
        let mut text = String::from("The reviewer could not judge the brief.");
        for item in review["notVerified"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let excerpt: String = item.chars().take(300).collect();
            let excerpt = excerpt.split_whitespace().collect::<Vec<_>>().join(" ");
            text.push_str(&format!("\n- {excerpt}"));
            if item.chars().count() > 300 {
                text.push('…');
            }
        }
        text.push_str("\nHow should the brief proceed?");
        text
    } else {
        String::from("Review findings remain. How should the brief proceed?")
    };
    if let Some(screening) = review_screening(steps) {
        question.push('\n');
        question.push_str(&screening);
    }
    question
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn review_screening_counts_fields_once_and_sorts_reasons() {
        let steps = json!({
            "review": {"rejectedLines": [
                {"field": "summary", "reason": "private-word"},
                {"field": "summary", "reason": "credential"},
                {"field": "summary", "reason": "credential"}
            ]},
            "draft": {"rejectedLines": [
                {"field": "markdown", "reason": "private-word"}
            ]}
        });
        assert_eq!(
            review_screening(steps.as_object().unwrap()).as_deref(),
            Some("Review screening removed text from 1 field(s): review: summary (credential, private-word).")
        );

        let steps = json!({
            "review fix": {"rejectedLines": [
                {"field": "summary", "reason": "private-word"}
            ]},
            "review": {"rejectedLines": [
                {"field": "summary", "reason": "credential"}
            ]}
        });
        assert_eq!(
            review_screening(steps.as_object().unwrap()).as_deref(),
            Some("Review screening removed text from 2 field(s): review: summary (credential); review fix: summary (private-word).")
        );
    }
}

use super::{identifier, invalid, list, object, path_rule};
use crate::checks::TimedCheck;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use zodchi_core::util::{GatewayError, Result};

#[derive(Clone, Copy, Debug)]
pub enum NamedPhase<'a> {
    Loop,
    Gap(&'a [&'a str]),
    Land,
    Prepare(&'a [&'a str]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Loop,
    Gap,
    Land,
    Prepare,
}

impl Use {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "loop" => Some(Self::Loop),
            "gap" => Some(Self::Gap),
            "land" => Some(Self::Land),
            "prepare" => Some(Self::Prepare),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Loop => "loop",
            Self::Gap => "gap",
            Self::Land => "land",
            Self::Prepare => "prepare",
        }
    }
}

#[derive(Debug)]
struct NamedCheck {
    check: TimedCheck,
    uses: Vec<Use>,
}

#[derive(Debug, PartialEq, Eq)]
struct PathRule {
    paths: Vec<String>,
    loop_names: Vec<String>,
    land_names: Vec<String>,
}

#[derive(Debug, Default)]
pub(super) struct NamedPolicy {
    checks: BTreeMap<String, NamedCheck>,
    rules: Vec<PathRule>,
}

impl NamedPolicy {
    pub(super) fn gap_check_ids(&self) -> impl Iterator<Item = &str> + '_ {
        self.checks
            .iter()
            .filter(|(_, check)| check.uses.contains(&Use::Gap))
            .map(|(id, _)| id.as_str())
    }

    pub(super) fn parse(levels: &Value) -> Result<Self> {
        let Some(named) = levels.get("namedChecks") else {
            if levels.get("pathChecks").is_some() {
                return Err(invalid("pathChecks", "requires namedChecks"));
            }
            return Ok(Self::default());
        };
        object(named, "namedChecks", &["templates", "checks"])?;
        let templates = named["templates"]
            .as_object()
            .ok_or_else(|| invalid("namedChecks.templates", "expected an object"))?;
        for (name, value) in templates {
            if !valid_name(name) {
                return Err(invalid(
                    "namedChecks.templates",
                    &format!("invalid name {name:?}"),
                ));
            }
            if !value.as_str().is_some_and(valid_template) {
                return Err(invalid(
                    &format!("namedChecks.templates.{name}"),
                    "expected literal words and exactly one standalone {target} after the executable",
                ));
            }
        }
        let checks = named["checks"]
            .as_object()
            .ok_or_else(|| invalid("namedChecks.checks", "expected an object"))?;
        let mut policy = Self::default();
        for (name, value) in checks {
            if !valid_name(name) {
                return Err(invalid(
                    "namedChecks.checks",
                    &format!("invalid name {name:?}"),
                ));
            }
            let field = format!("namedChecks.checks.{name}");
            object(value, &field, &["template", "target", "timeoutSec", "uses"])?;
            let template = value["template"]
                .as_str()
                .filter(|s| valid_name(s))
                .ok_or_else(|| invalid(&format!("{field}.template"), "invalid template name"))?;
            let template_text =
                templates
                    .get(template)
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        invalid(
                            &format!("{field}.template"),
                            &format!("unknown template {template:?}"),
                        )
                    })?;
            let prepare_only = value["uses"].as_array().is_some_and(|uses| {
                !uses.is_empty() && uses.iter().all(|usage| usage == "prepare")
            });
            let target = value["target"]
                .as_str()
                .filter(|s| {
                    s.len() <= 64
                        && (identifier(s)
                            || (prepare_only
                                && s.split("::").all(crate::args::preparation_identifier)))
                })
                .ok_or_else(|| invalid(&format!("{field}.target"), "invalid target"))?;
            let timeout_sec = value["timeoutSec"]
                .as_u64()
                .filter(|n| (1..=600).contains(n))
                .ok_or_else(|| {
                    invalid(
                        &format!("{field}.timeoutSec"),
                        "expected an integer from 1 to 600",
                    )
                })?;
            let uses = list(&value["uses"], &format!("{field}.uses"), |s| {
                Use::parse(s).is_some()
            })?;
            if uses.is_empty() {
                return Err(invalid(
                    &format!("{field}.uses"),
                    "declare at least one phase",
                ));
            }
            policy.checks.insert(
                name.clone(),
                NamedCheck {
                    check: TimedCheck {
                        id: name.clone(),
                        cmd: template_text.replace("{target}", target),
                        timeout_sec,
                    },
                    uses: uses.iter().map(|s| Use::parse(s).unwrap()).collect(),
                },
            );
        }
        if let Some(rules) = levels.get("pathChecks") {
            policy.rules = policy.parse_rules(rules)?;
        }
        Ok(policy)
    }

    pub(super) fn validate_loop(&self, names: &[String]) -> Result<()> {
        for name in names {
            self.require(name, Use::Loop)
                .map_err(|reason| GatewayError(format!("args.verifyNames: {reason}")))?;
        }
        Ok(())
    }

    pub(super) fn resolve(
        &self,
        phase: NamedPhase<'_>,
        changed_paths: &[&str],
        loop_names: &[String],
    ) -> Result<Vec<TimedCheck>> {
        if let NamedPhase::Prepare(names) = phase {
            let mut seen = BTreeSet::new();
            return names
                .iter()
                .map(|name| {
                    if !valid_name(name) || !seen.insert(*name) {
                        return Err(GatewayError("tests-first: invalid check ID".into()));
                    }
                    self.require(name, Use::Prepare)
                        .cloned()
                        .map_err(|reason| GatewayError(format!("tests-first checks: {reason}")))
                })
                .collect();
        }
        if let NamedPhase::Gap(names) = phase {
            let mut seen = BTreeSet::new();
            for (i, name) in names.iter().enumerate() {
                if !valid_name(name) {
                    return Err(GatewayError(format!(
                        "named gap checks: invalid check name at index {i}"
                    )));
                }
                if !seen.insert(*name) {
                    return Err(GatewayError(format!(
                        "named gap checks: duplicate check name at index {i}"
                    )));
                }
            }
            return names
                .iter()
                .map(|name| {
                    self.require(name, Use::Gap)
                        .cloned()
                        .map_err(|reason| GatewayError(format!("named gap checks: {reason}")))
                })
                .collect();
        }
        let usage = match phase {
            NamedPhase::Loop => Use::Loop,
            NamedPhase::Land => Use::Land,
            NamedPhase::Gap(_) | NamedPhase::Prepare(_) => unreachable!(),
        };
        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        for rule in &self.rules {
            if !rule.paths.iter().any(|rule| {
                changed_paths.iter().any(|path| {
                    if rule.ends_with('/') {
                        path.starts_with(rule.as_str())
                    } else {
                        *path == rule.as_str()
                    }
                })
            }) {
                continue;
            }
            let names = if usage == Use::Loop {
                &rule.loop_names
            } else {
                &rule.land_names
            };
            for name in names {
                if seen.insert(name.as_str()) {
                    rows.push(self.require(name, usage).map_err(GatewayError)?.clone());
                }
            }
        }
        if usage == Use::Loop {
            for name in loop_names {
                if seen.insert(name.as_str()) {
                    rows.push(self.require(name, usage).map_err(GatewayError)?.clone());
                }
            }
        }
        Ok(rows)
    }

    fn parse_rules(&self, value: &Value) -> Result<Vec<PathRule>> {
        let entries = value
            .as_array()
            .ok_or_else(|| invalid("pathChecks", "expected an array"))?;
        let mut rules = Vec::new();
        for (i, value) in entries.iter().enumerate() {
            let field = format!("pathChecks[{i}]");
            object(value, &field, &["paths", "loop", "land"])?;
            let mut paths = list(&value["paths"], &format!("{field}.paths"), valid_path)?;
            if paths.is_empty() {
                return Err(invalid(
                    &format!("{field}.paths"),
                    "declare at least one exact path or directory prefix",
                ));
            }
            paths.sort();
            if value.get("loop").is_none() && value.get("land").is_none() {
                return Err(invalid(&field, "declare loop or land"));
            }
            let parse_phase = |phase: &str| -> Result<Vec<String>> {
                let Some(value) = value.get(phase) else {
                    return Ok(Vec::new());
                };
                let phase_field = format!("{field}.{phase}");
                let names = list(value, &phase_field, valid_name)?;
                if names.is_empty() {
                    return Err(invalid(&phase_field, "declare at least one check"));
                }
                Ok(names)
            };
            let loop_names = parse_phase("loop")?;
            let land_names = parse_phase("land")?;
            for (phase, names) in [(Use::Loop, &loop_names), (Use::Land, &land_names)] {
                for name in names {
                    self.require(name, phase).map_err(|reason| {
                        invalid(&format!("{field}.{}", phase.as_str()), &reason)
                    })?;
                }
            }
            let rule = PathRule {
                paths,
                loop_names,
                land_names,
            };
            if rules.contains(&rule) {
                return Err(invalid(&field, "duplicate path rule"));
            }
            rules.push(rule);
        }
        Ok(rules)
    }

    fn require(&self, name: &str, phase: Use) -> std::result::Result<&TimedCheck, String> {
        let check = self
            .checks
            .get(name)
            .ok_or_else(|| format!("unknown named check {name:?}"))?;
        if !check.uses.contains(&phase) {
            return Err(format!(
                "named check {name:?} is not enabled for {}",
                phase.as_str()
            ));
        }
        Ok(&check.check)
    }
}

pub(crate) fn valid_name(text: &str) -> bool {
    text.len() <= 64
        && text
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_template(text: &str) -> bool {
    let mut parts = text.split(' ');
    if !parts.next().is_some_and(valid_name) {
        return false;
    }
    let mut targets = 0;
    for part in parts {
        if part == "{target}" {
            targets += 1;
        } else if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b'='))
        {
            return false;
        }
    }
    targets == 1
}

fn valid_path(text: &str) -> bool {
    path_rule(text)
        && !text
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(".git"))
}

use super::plan::Plan;
use std::collections::HashMap;

/// Each charged attempt after the first (a rework after a red integration or an
/// owner retry) uses one unit. The count is derived from the launch intents in
/// the wave journal, so no later decision can reset it.
pub const WORK_BUDGET: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Waiting(String),
    Approved,
    Failed,
    Closed,
    Unknown,
}
#[derive(Clone, Debug)]
pub struct Attempt {
    pub run_id: String,
    pub outcome: Outcome,
}
/// Facts of one node in the current integration generation. `integrated` is set
/// only from a green integration receipt on the exact tree; `rework` when the
/// last attempt needs a successor (a red integration or an owner retry).
#[derive(Clone, Debug, Default)]
pub struct NodeFacts {
    pub attempts: Vec<Attempt>,
    pub integrated: bool,
    pub held_by: Option<String>,
    pub infrastructure_used: u32,
    pub work_used: u32,
    pub budget_exhausted: bool,
    pub rework: bool,
    pub integrating: bool,
    pub skipped: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeState {
    Pending,
    Ready,
    Running,
    Waiting(String),
    Held(String),
    Approved,
    Integrating,
    Integrated,
    Rework,
    Failed,
    BlockedBy(String),
    Broken,
    Skipped,
}
#[derive(Clone, Debug)]
pub struct WaveState {
    pub nodes: HashMap<String, NodeState>,
    pub frontier: Vec<String>,
}

impl NodeState {
    /// States from which the reconciler itself can still make progress.
    pub fn active(&self) -> bool {
        matches!(
            self,
            NodeState::Ready
                | NodeState::Running
                | NodeState::Held(_)
                | NodeState::Approved
                | NodeState::Integrating
                | NodeState::Rework
        )
    }
    pub fn done(&self) -> bool {
        matches!(self, NodeState::Integrated | NodeState::Skipped)
    }
}

impl WaveState {
    /// Every node is integrated or abandoned: the wave may run its final checks.
    pub fn complete(&self) -> bool {
        self.nodes.values().all(NodeState::done)
    }
    /// No node can change without the owner: every unfinished node is waiting,
    /// failed, broken, or pending or blocked behind such a node.
    pub fn quiescent(&self) -> bool {
        !self.complete() && !self.nodes.values().any(NodeState::active)
    }
}

/// Derive state in topological order. Inconsistent facts are broken, never runnable.
pub fn derive(plan: &Plan, facts: &HashMap<String, NodeFacts>) -> WaveState {
    let mut states = HashMap::new();
    for layer in &plan.layers {
        for id in layer {
            let node = plan
                .packages
                .iter()
                .find(|n| &n.id == id)
                .expect("validated layer");
            let empty = NodeFacts::default();
            let f = facts.get(id).unwrap_or(&empty);
            let blocker = node.after.iter().find_map(|dep| match states.get(dep) {
                Some(NodeState::Failed | NodeState::Broken | NodeState::Skipped) => {
                    Some(dep.clone())
                }
                Some(NodeState::BlockedBy(root)) => Some(root.clone()),
                _ => None,
            });
            let ready = node
                .after
                .iter()
                .all(|dep| states.get(dep) == Some(&NodeState::Integrated));
            let open = f
                .attempts
                .iter()
                .filter(|a| matches!(a.outcome, Outcome::Running | Outcome::Waiting(_)))
                .count();
            let last = f.attempts.last().map(|a| &a.outcome);
            // A skip is recorded only for a node without an integration or open
            // attempt; any other combination is inconsistent.
            let state = if f.skipped {
                if f.integrated || open > 0 {
                    NodeState::Broken
                } else {
                    NodeState::Skipped
                }
            } else if let Some(root) = blocker {
                NodeState::BlockedBy(root)
            } else if open > 1
                || (open > 0
                    && (!ready
                        || f.integrated
                        || f.rework
                        || !matches!(last, Some(Outcome::Running | Outcome::Waiting(_)))))
            {
                NodeState::Broken
            } else if f.integrated {
                NodeState::Integrated
            } else if f.budget_exhausted {
                NodeState::Broken
            } else if f.rework {
                if !ready {
                    NodeState::Pending
                } else if let Some(holder) = &f.held_by {
                    NodeState::Held(holder.clone())
                } else {
                    NodeState::Rework
                }
            } else if let Some(outcome) = last {
                match outcome {
                    Outcome::Running => NodeState::Running,
                    Outcome::Waiting(kind) => NodeState::Waiting(kind.clone()),
                    Outcome::Approved if f.integrating => NodeState::Integrating,
                    Outcome::Approved => NodeState::Approved,
                    Outcome::Failed | Outcome::Closed | Outcome::Unknown => NodeState::Failed,
                }
            } else if let Some(holder) = &f.held_by {
                NodeState::Held(holder.clone())
            } else if ready {
                NodeState::Ready
            } else {
                NodeState::Pending
            };
            states.insert(id.clone(), state);
        }
    }
    let frontier = plan
        .packages
        .iter()
        .filter(|n| states.get(&n.id) == Some(&NodeState::Ready))
        .map(|n| n.id.clone())
        .collect();
    WaveState {
        nodes: states,
        frontier,
    }
}

#[cfg(test)]
mod tests {
    use super::super::plan::Node;
    use super::*;
    use serde_json::json;
    #[test]
    fn generated_dags_preserve_dependency_rules() {
        for mask in 0u32..64 {
            for facts_mask in 0u32..4096 {
                let mut nodes = Vec::new();
                let mut layers = Vec::new();
                for i in 0..4 {
                    let after = (0..i)
                        .filter(|j| mask & (1 << (i * (i - 1) / 2 + j)) != 0)
                        .map(|j| j.to_string())
                        .collect();
                    nodes.push(Node {
                        id: i.to_string(),
                        args: Default::default(),
                        after,
                        files: vec![],
                        isolated_args: json!({}),
                    });
                    layers.push(vec![i.to_string()]);
                }
                let plan = Plan {
                    label: String::new(),
                    repo: String::new(),
                    max_parallel: 2,
                    check: vec![],
                    derived: vec![],
                    packages: nodes,
                    layers,
                };
                let mut facts = HashMap::new();
                for i in 0..4 {
                    let attempt = |outcome| Attempt {
                        run_id: i.to_string(),
                        outcome,
                    };
                    let mut f = NodeFacts::default();
                    match (facts_mask >> (i * 3)) & 7 {
                        0 => {}
                        1 => f.integrated = true,
                        2 => f.attempts.push(attempt(Outcome::Running)),
                        3 => f.attempts.push(attempt(Outcome::Failed)),
                        4 => f.attempts.push(attempt(Outcome::Approved)),
                        5 => {
                            f.attempts = vec![attempt(Outcome::Running), attempt(Outcome::Approved)]
                        }
                        6 => {
                            f.attempts = vec![
                                attempt(Outcome::Waiting("review".into())),
                                Attempt {
                                    run_id: format!("{i}-second"),
                                    outcome: Outcome::Running,
                                },
                            ]
                        }
                        _ => f.attempts.push(attempt(Outcome::Closed)),
                    }
                    facts.insert(i.to_string(), f);
                }
                let state = derive(&plan, &facts);
                // Keep consistent terminal histories while adding an integration receipt.
                let mut base = facts.clone();
                for f in base.values_mut() {
                    if !f.attempts.is_empty() {
                        f.attempts = vec![Attempt {
                            run_id: "completed".into(),
                            outcome: Outcome::Approved,
                        }];
                    }
                }
                let before = derive(&plan, &base);
                for k in 0..4 {
                    let mut extended = base.clone();
                    extended.get_mut(&k.to_string()).unwrap().integrated = true;
                    let after = derive(&plan, &extended);
                    for n in &plan.packages {
                        if before.nodes[&n.id] == NodeState::Ready {
                            assert!(matches!(
                                after.nodes[&n.id],
                                NodeState::Ready | NodeState::Integrated
                            ));
                        }
                    }
                }
                for n in &plan.packages {
                    if state.nodes[&n.id] == NodeState::Running {
                        assert!(n
                            .after
                            .iter()
                            .all(|d| state.nodes[d] == NodeState::Integrated));
                    }
                    if let NodeState::BlockedBy(root) = &state.nodes[&n.id] {
                        assert!(matches!(
                            state.nodes[root],
                            NodeState::Failed | NodeState::Broken
                        ));
                        let mut pending = n.after.clone();
                        let mut ancestor = false;
                        while let Some(id) = pending.pop() {
                            if &id == root {
                                ancestor = true;
                                break;
                            }
                            pending.extend(
                                plan.packages
                                    .iter()
                                    .find(|p| p.id == id)
                                    .unwrap()
                                    .after
                                    .clone(),
                            );
                        }
                        assert!(ancestor, "blocker {root} is not an ancestor of {}", n.id);
                    }
                }
            }
        }
    }
    #[test]
    fn rule_table_failure_and_readiness() {
        let node = |id: &str, after: Vec<String>| Node {
            id: id.into(),
            args: Default::default(),
            after,
            files: vec![],
            isolated_args: json!({}),
        };
        let p = Plan {
            label: String::new(),
            repo: String::new(),
            max_parallel: 2,
            check: vec![],
            derived: vec![],
            packages: vec![node("a", vec![]), node("b", vec!["a".into()])],
            layers: vec![vec!["a".into()], vec!["b".into()]],
        };
        let mut f = HashMap::new();
        assert_eq!(derive(&p, &f).nodes["b"], NodeState::Pending);
        f.insert(
            "a".into(),
            NodeFacts {
                integrated: true,
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["b"], NodeState::Ready);
        f.insert(
            "b".into(),
            NodeFacts {
                attempts: vec![
                    Attempt {
                        run_id: "first".into(),
                        outcome: Outcome::Waiting("review".into()),
                    },
                    Attempt {
                        run_id: "second".into(),
                        outcome: Outcome::Running,
                    },
                ],
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["b"], NodeState::Broken);
        f.remove("b");
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "r".into(),
                    outcome: Outcome::Failed,
                }],
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["b"], NodeState::BlockedBy("a".into()));
        let running = Attempt {
            run_id: "old".into(),
            outcome: Outcome::Running,
        };
        let approved = Attempt {
            run_id: "new".into(),
            outcome: Outcome::Approved,
        };
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![running.clone(), approved],
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["a"], NodeState::Broken);
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![running],
                integrated: true,
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["a"], NodeState::Broken);
    }

    fn chain() -> Plan {
        let node = |id: &str, after: Vec<String>| Node {
            id: id.into(),
            args: Default::default(),
            after,
            files: vec![],
            isolated_args: json!({}),
        };
        Plan {
            label: String::new(),
            repo: String::new(),
            max_parallel: 2,
            check: vec![],
            derived: vec![],
            packages: vec![
                node("a", vec![]),
                node("b", vec!["a".into()]),
                node("c", vec![]),
            ],
            layers: vec![vec!["a".into(), "c".into()], vec!["b".into()]],
        }
    }
    fn approved(id: &str) -> Attempt {
        Attempt {
            run_id: id.into(),
            outcome: Outcome::Approved,
        }
    }

    #[test]
    fn rework_and_exhausted_budget() {
        let p = chain();
        let mut f = HashMap::new();
        // A red integration of an approved attempt asks for a successor; dependents wait.
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![approved("r1")],
                rework: true,
                work_used: 0,
                ..Default::default()
            },
        );
        let s = derive(&p, &f);
        assert_eq!(
            (s.nodes["a"].clone(), s.nodes["b"].clone()),
            (NodeState::Rework, NodeState::Pending)
        );
        assert!(s.frontier.contains(&"c".to_string()) && !s.frontier.contains(&"a".to_string()));
        // The successor runs; the earlier approved attempt is history, not a second open attempt.
        f.get_mut("a").unwrap().rework = false;
        f.get_mut("a").unwrap().attempts.push(Attempt {
            run_id: "r2".into(),
            outcome: Outcome::Running,
        });
        assert_eq!(derive(&p, &f).nodes["a"], NodeState::Running);
        // A rework with no budget left is broken and blocks its dependents.
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![approved("r1"), approved("r2"), approved("r3")],
                rework: true,
                work_used: WORK_BUDGET,
                budget_exhausted: true,
                ..Default::default()
            },
        );
        let s = derive(&p, &f);
        assert_eq!(
            (s.nodes["a"].clone(), s.nodes["b"].clone()),
            (NodeState::Broken, NodeState::BlockedBy("a".into()))
        );
        // A rework flag on an open attempt is inconsistent.
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "r".into(),
                    outcome: Outcome::Running,
                }],
                rework: true,
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["a"], NodeState::Broken);
        // An approved attempt with an integration intent and no result is integrating.
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![approved("r1")],
                integrating: true,
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["a"], NodeState::Integrating);
    }

    #[test]
    fn skip_blocks_dependents_and_counts_as_done() {
        let p = chain();
        let mut f = HashMap::new();
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "r".into(),
                    outcome: Outcome::Failed,
                }],
                skipped: true,
                ..Default::default()
            },
        );
        f.insert(
            "c".into(),
            NodeFacts {
                integrated: true,
                ..Default::default()
            },
        );
        let s = derive(&p, &f);
        assert_eq!(
            (s.nodes["a"].clone(), s.nodes["b"].clone()),
            (NodeState::Skipped, NodeState::BlockedBy("a".into()))
        );
        assert!(
            !s.complete() && s.quiescent(),
            "a blocked dependent needs the owner"
        );
        f.insert(
            "b".into(),
            NodeFacts {
                skipped: true,
                ..Default::default()
            },
        );
        let s = derive(&p, &f);
        assert!(
            s.complete() && !s.quiescent(),
            "integrated and skipped nodes complete the wave"
        );
        // A skip next to an open attempt or an integration is inconsistent.
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "r".into(),
                    outcome: Outcome::Running,
                }],
                skipped: true,
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["a"], NodeState::Broken);
        f.insert(
            "a".into(),
            NodeFacts {
                integrated: true,
                skipped: true,
                ..Default::default()
            },
        );
        assert_eq!(derive(&p, &f).nodes["a"], NodeState::Broken);
    }

    #[test]
    fn quiescence_requires_every_unfinished_node_to_need_the_owner() {
        let p = chain();
        let mut f = HashMap::new();
        let waiting = Attempt {
            run_id: "w".into(),
            outcome: Outcome::Waiting("scope".into()),
        };
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![waiting.clone()],
                ..Default::default()
            },
        );
        f.insert(
            "c".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "c".into(),
                    outcome: Outcome::Running,
                }],
                ..Default::default()
            },
        );
        assert!(
            !derive(&p, &f).quiescent(),
            "a running node can still change"
        );
        f.insert(
            "c".into(),
            NodeFacts {
                attempts: vec![approved("c")],
                ..Default::default()
            },
        );
        assert!(
            !derive(&p, &f).quiescent(),
            "an approved node still integrates"
        );
        f.insert(
            "c".into(),
            NodeFacts {
                integrated: true,
                ..Default::default()
            },
        );
        let s = derive(&p, &f);
        // b is pending behind the waiting a: nothing moves without the owner.
        assert_eq!(s.nodes["b"], NodeState::Pending);
        assert!(s.quiescent());
        for outcome in [Outcome::Failed, Outcome::Unknown, Outcome::Closed] {
            f.insert(
                "a".into(),
                NodeFacts {
                    attempts: vec![Attempt {
                        run_id: "a".into(),
                        outcome,
                    }],
                    ..Default::default()
                },
            );
            assert!(derive(&p, &f).quiescent());
        }
        f.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "a".into(),
                    outcome: Outcome::Failed,
                }],
                rework: true,
                work_used: 1,
                ..Default::default()
            },
        );
        assert!(
            !derive(&p, &f).quiescent(),
            "an owner retry makes the node launchable"
        );
        f.insert(
            "a".into(),
            NodeFacts {
                held_by: Some("other run".into()),
                ..Default::default()
            },
        );
        assert!(
            !derive(&p, &f).quiescent(),
            "a held node waits for an outside claim, not for the owner"
        );
        assert!(
            !derive(
                &Plan {
                    packages: vec![],
                    layers: vec![],
                    ..p.clone()
                },
                &HashMap::new()
            )
            .quiescent(),
            "an empty wave is complete"
        );
    }
}

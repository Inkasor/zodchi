use std::collections::HashMap;
use super::plan::Plan;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome { Running, Waiting(String), Approved, Failed, Closed, Unknown }
#[derive(Clone, Debug)]
pub struct Attempt { pub run_id: String, pub outcome: Outcome }
#[derive(Clone, Debug, Default)]
pub struct NodeFacts { pub attempts: Vec<Attempt>, pub integrated: bool, pub held_by: Option<String>, pub infrastructure_used: u32, pub work_used: u32, pub budget_exhausted: bool }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeState { Pending, Ready, Running, Waiting(String), Held(String), Approved, Integrated, Failed, BlockedBy(String), Broken }
#[derive(Clone, Debug)]
pub struct WaveState { pub nodes: HashMap<String, NodeState>, pub frontier: Vec<String> }

/// Derive state in topological order. Inconsistent facts are broken, never runnable.
pub fn derive(plan: &Plan, facts: &HashMap<String, NodeFacts>) -> WaveState {
    let mut states = HashMap::new();
    for layer in &plan.layers { for id in layer {
        let node = plan.packages.iter().find(|n| &n.id == id).expect("validated layer");
        let empty = NodeFacts::default(); let f = facts.get(id).unwrap_or(&empty);
        let blocker = node.after.iter().find_map(|dep| match states.get(dep) {
            Some(NodeState::Failed | NodeState::Broken) => Some(dep.clone()),
            Some(NodeState::BlockedBy(root)) => Some(root.clone()), _ => None,
        });
        let ready = node.after.iter().all(|dep| states.get(dep) == Some(&NodeState::Integrated));
        let open = f.attempts.iter().filter(|a| matches!(a.outcome, Outcome::Running | Outcome::Waiting(_))).count();
        let last = f.attempts.last().map(|a| &a.outcome);
        let state = if let Some(root) = blocker { NodeState::BlockedBy(root) }
        else if open > 1 || (open > 0 && (!ready || f.integrated || !matches!(last, Some(Outcome::Running | Outcome::Waiting(_))))) { NodeState::Broken }
        else if f.integrated { NodeState::Integrated }
        else if f.budget_exhausted { NodeState::Broken }
        else if let Some(outcome) = last { match outcome {
            Outcome::Running => NodeState::Running, Outcome::Waiting(kind) => NodeState::Waiting(kind.clone()),
            Outcome::Approved => NodeState::Approved, Outcome::Failed | Outcome::Closed | Outcome::Unknown => NodeState::Failed,
        } } else if let Some(holder) = &f.held_by { NodeState::Held(holder.clone()) }
        else if ready { NodeState::Ready } else { NodeState::Pending };
        states.insert(id.clone(), state);
    } }
    let frontier = plan.packages.iter().filter(|n| states.get(&n.id) == Some(&NodeState::Ready)).map(|n| n.id.clone()).collect();
    WaveState { nodes: states, frontier }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::plan::Node;
    use serde_json::json;
    #[test]
    fn generated_dags_preserve_dependency_rules() {
        for mask in 0u32..64 { for facts_mask in 0u32..4096 {
            let mut nodes = Vec::new(); let mut layers = Vec::new();
            for i in 0..4 { let after = (0..i).filter(|j| mask & (1 << (i*(i-1)/2+j)) != 0).map(|j| j.to_string()).collect(); nodes.push(Node { id:i.to_string(), args: Default::default(), after, files:vec![], isolated_args:json!({}) }); layers.push(vec![i.to_string()]); }
            let plan = Plan { label:String::new(), repo:String::new(), max_parallel:2, check:vec![], derived:vec![], packages:nodes, layers };
            let mut facts = HashMap::new();
            for i in 0..4 {
                let attempt = |outcome| Attempt { run_id:i.to_string(), outcome };
                let mut f = NodeFacts::default();
                match (facts_mask >> (i*3)) & 7 {
                    0 => {}, 1 => f.integrated = true,
                    2 => f.attempts.push(attempt(Outcome::Running)),
                    3 => f.attempts.push(attempt(Outcome::Failed)),
                    4 => f.attempts.push(attempt(Outcome::Approved)),
                    5 => f.attempts = vec![attempt(Outcome::Running), attempt(Outcome::Approved)],
                    6 => f.attempts = vec![attempt(Outcome::Waiting("review".into())), Attempt { run_id:format!("{i}-second"), outcome:Outcome::Running }],
                    _ => f.attempts.push(attempt(Outcome::Closed)),
                }
                facts.insert(i.to_string(),f);
            }
            let state = derive(&plan,&facts);
            // Keep consistent terminal histories while adding an integration receipt.
            let mut base = facts.clone();
            for f in base.values_mut() {
                if !f.attempts.is_empty() { f.attempts = vec![Attempt {run_id:"completed".into(), outcome:Outcome::Approved}]; }
            }
            let before = derive(&plan,&base);
            for k in 0..4 {
                let mut extended = base.clone();
                extended.get_mut(&k.to_string()).unwrap().integrated = true;
                let after = derive(&plan,&extended);
                for n in &plan.packages {
                    if before.nodes[&n.id] == NodeState::Ready {
                        assert!(matches!(after.nodes[&n.id], NodeState::Ready | NodeState::Integrated));
                    }
                }
            }
            for n in &plan.packages { if state.nodes[&n.id] == NodeState::Running { assert!(n.after.iter().all(|d| state.nodes[d] == NodeState::Integrated)); } if let NodeState::BlockedBy(root) = &state.nodes[&n.id] {
                assert!(matches!(state.nodes[root],NodeState::Failed | NodeState::Broken));
                let mut pending = n.after.clone(); let mut ancestor = false;
                while let Some(id) = pending.pop() { if &id == root { ancestor = true; break; } pending.extend(plan.packages.iter().find(|p| p.id == id).unwrap().after.clone()); }
                assert!(ancestor, "blocker {root} is not an ancestor of {}", n.id);
            } }
        } }
    }
    #[test]
    fn rule_table_failure_and_readiness() {
        let node = |id: &str, after: Vec<String>| Node {id:id.into(), args:Default::default(), after, files:vec![], isolated_args:json!({})};
        let p = Plan {label:String::new(),repo:String::new(),max_parallel:2,check:vec![],derived:vec![],packages:vec![node("a",vec![]),node("b",vec!["a".into()])],layers:vec![vec!["a".into()],vec!["b".into()]]};
        let mut f = HashMap::new(); assert_eq!(derive(&p,&f).nodes["b"],NodeState::Pending);
        f.insert("a".into(),NodeFacts {integrated:true,..Default::default()}); assert_eq!(derive(&p,&f).nodes["b"],NodeState::Ready);
        f.insert("b".into(),NodeFacts {attempts:vec![Attempt {run_id:"first".into(),outcome:Outcome::Waiting("review".into())}, Attempt {run_id:"second".into(),outcome:Outcome::Running}],..Default::default()}); assert_eq!(derive(&p,&f).nodes["b"],NodeState::Broken);
        f.remove("b");
        f.insert("a".into(),NodeFacts {attempts:vec![Attempt {run_id:"r".into(),outcome:Outcome::Failed}],..Default::default()}); assert_eq!(derive(&p,&f).nodes["b"],NodeState::BlockedBy("a".into()));
        let running = Attempt {run_id:"old".into(), outcome:Outcome::Running};
        let approved = Attempt {run_id:"new".into(), outcome:Outcome::Approved};
        f.insert("a".into(),NodeFacts {attempts:vec![running.clone(), approved],..Default::default()}); assert_eq!(derive(&p,&f).nodes["a"],NodeState::Broken);
        f.insert("a".into(),NodeFacts {attempts:vec![running], integrated:true,..Default::default()}); assert_eq!(derive(&p,&f).nodes["a"],NodeState::Broken);
    }
}

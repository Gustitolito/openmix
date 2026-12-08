//! Acyclicity checks across `LayerStack` and `Virtual` reference edges.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::error::CoreError;
use crate::ids::InputId;
use crate::input::InputRecord;

fn edge_map(inputs: &[Arc<InputRecord>]) -> BTreeMap<InputId, Vec<InputId>> {
    inputs
        .iter()
        .map(|record| (record.id, record.reference_edges().collect()))
        .collect()
}

/// True when `goal` is reachable from `start` (including `start == goal`).
pub(crate) fn reaches(inputs: &[Arc<InputRecord>], start: InputId, goal: InputId) -> bool {
    let edges = edge_map(inputs);
    let mut visited = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(node) = stack.pop() {
        if node == goal {
            return true;
        }
        if visited.insert(node)
            && let Some(next) = edges.get(&node)
        {
            stack.extend(next.iter().copied());
        }
    }
    false
}

/// Rejects attaching `target` under `parent` (as a layer or `Virtual` source) when
/// it would create a direct self-reference or a transitive cycle.
pub(crate) fn check_attach(
    inputs: &[Arc<InputRecord>],
    parent: InputId,
    target: InputId,
) -> Result<(), CoreError> {
    if reaches(inputs, target, parent) {
        Err(CoreError::LayerCycleDetected { parent, target })
    } else {
        Ok(())
    }
}

/// Full-graph DFS (in slot order) returning the first back edge `(parent, target)`.
pub(crate) fn find_cycle(inputs: &[Arc<InputRecord>]) -> Option<(InputId, InputId)> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        InProgress,
        Done,
    }

    let edges = edge_map(inputs);
    let mut color: BTreeMap<InputId, Color> = BTreeMap::new();
    for record in inputs {
        if color.contains_key(&record.id) {
            continue;
        }
        let mut stack: Vec<(InputId, usize)> = vec![(record.id, 0)];
        color.insert(record.id, Color::InProgress);
        while let Some(frame) = stack.last_mut() {
            let (node, next_index) = *frame;
            let next = edges
                .get(&node)
                .and_then(|list| list.get(next_index))
                .copied();
            let Some(child) = next else {
                color.insert(node, Color::Done);
                stack.pop();
                continue;
            };
            frame.1 += 1;
            match color.get(&child) {
                Some(Color::InProgress) => return Some((node, child)),
                Some(Color::Done) => {}
                None => {
                    if edges.contains_key(&child) {
                        color.insert(child, Color::InProgress);
                        stack.push((child, 0));
                    }
                }
            }
        }
    }
    None
}

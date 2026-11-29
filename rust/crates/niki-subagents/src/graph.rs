//! The `tasks` tool: labelled jobs with `depends_on` edges, run by wave.

use niki_tools::ToolError;
use serde_json::Value;

/// The name the model calls for a graph of jobs.
pub const GRAPH_TOOL_NAME: &str = "tasks";

/// The most jobs one graph may hold.
pub const MAX_NODES: usize = 8;

/// The most children one graph may run at once; a memory bound, not a style.
pub const MAX_CONCURRENT: usize = 3;

/// One job in the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// The label dependents name and the report prints.
    pub label: String,
    /// The complete instruction for the child.
    pub prompt: String,
    /// Labels that must pass before this node runs.
    pub depends_on: Vec<String>,
}

/// Read and validate the graph the model sent.
///
/// # Errors
///
/// [`ToolError::InvalidArguments`] names the offending position or label.
pub fn parse_nodes(args: &Value) -> Result<Vec<Node>, ToolError> {
    if !args.is_object() {
        return Err(invalid("tool arguments must be a JSON object"));
    }
    let Some(list) = args.get("tasks").and_then(Value::as_array) else {
        return Err(invalid("`tasks` must be an array of jobs"));
    };
    if list.is_empty() || list.len() > MAX_NODES {
        return Err(invalid(format!(
            "`tasks` must hold between 1 and {MAX_NODES} jobs"
        )));
    }
    let mut nodes: Vec<Node> = Vec::with_capacity(list.len());
    for (index, item) in list.iter().enumerate() {
        let label = text(item, "label", index)?.trim().to_owned();
        if label.is_empty() {
            return Err(invalid(format!("job {} has an empty label", index + 1)));
        }
        if nodes.iter().any(|node| node.label == label) {
            return Err(invalid(format!("duplicate label `{label}`")));
        }
        let prompt = text(item, "prompt", index)?.trim().to_owned();
        if prompt.is_empty() {
            return Err(invalid(format!("`{label}` has an empty prompt")));
        }
        let depends_on = match item.get("depends_on") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(deps)) => deps
                .iter()
                .map(|dep| {
                    dep.as_str().map(str::to_owned).ok_or_else(|| {
                        invalid(format!(
                            "`{label}`: every `depends_on` entry must be a string"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => {
                return Err(invalid(format!(
                    "`{label}`: `depends_on` must be an array of labels"
                )));
            }
        };
        nodes.push(Node {
            label,
            prompt,
            depends_on,
        });
    }
    for node in &nodes {
        for dep in &node.depends_on {
            if dep == &node.label {
                return Err(invalid(format!("`{}` depends on itself", node.label)));
            }
            if !nodes.iter().any(|other| &other.label == dep) {
                return Err(invalid(format!(
                    "`{}` depends on `{dep}`, which is not in the list",
                    node.label
                )));
            }
        }
    }
    Ok(nodes)
}

/// Place the nodes in waves: every node of a wave depends only on earlier ones.
///
/// # Errors
///
/// [`ToolError::InvalidArguments`] names the unplaced labels when the edges
/// form a cycle.
pub fn waves(nodes: &[Node]) -> Result<Vec<Vec<usize>>, ToolError> {
    let mut placed = vec![false; nodes.len()];
    let mut rounds: Vec<Vec<usize>> = Vec::new();
    loop {
        let wave: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter(|(index, node)| {
                !placed[*index]
                    && node.depends_on.iter().all(|dep| {
                        nodes
                            .iter()
                            .position(|other| &other.label == dep)
                            .is_some_and(|at| placed[at])
                    })
            })
            .map(|(index, _)| index)
            .collect();
        if wave.is_empty() {
            break;
        }
        for index in &wave {
            placed[*index] = true;
        }
        rounds.push(wave);
    }
    if placed.iter().all(|done| *done) {
        return Ok(rounds);
    }
    let unplaced: Vec<&str> = nodes
        .iter()
        .enumerate()
        .filter(|(index, _)| !placed[*index])
        .map(|(_, node)| node.label.as_str())
        .collect();
    let mut chain = unplaced.join(" → ");
    if let Some(first) = unplaced.first() {
        chain.push_str(" → ");
        chain.push_str(first);
    }
    Err(invalid(format!(
        "the tasks depend on each other in a cycle: {chain}"
    )))
}

fn text<'a>(item: &'a Value, key: &str, index: usize) -> Result<&'a str, ToolError> {
    item.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("job {}: `{key}` must be a string", index + 1)))
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_dependency_orders_the_waves() {
        let nodes = parse_nodes(&json!({
            "tasks": [
                {"label": "api", "prompt": "build the api"},
                {"label": "ui", "prompt": "build the ui", "depends_on": ["api"]}
            ]
        }))
        .expect("nodes");
        assert_eq!(waves(&nodes).expect("waves"), vec![vec![0], vec![1]]);
    }

    #[test]
    fn a_cycle_names_its_labels() {
        let nodes = parse_nodes(&json!({
            "tasks": [
                {"label": "a", "prompt": "a", "depends_on": ["b"]},
                {"label": "b", "prompt": "b", "depends_on": ["a"]}
            ]
        }))
        .expect("nodes");
        let error = waves(&nodes).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("cycle"), "{message}");
        assert!(message.contains("a → b"), "{message}");
    }

    #[test]
    fn labels_must_be_unique_and_dependencies_must_exist() {
        let duplicate = parse_nodes(&json!({
            "tasks": [
                {"label": "x", "prompt": "one"},
                {"label": "x", "prompt": "two"}
            ]
        }))
        .unwrap_err();
        assert!(
            duplicate.to_string().contains("duplicate label"),
            "{duplicate}"
        );

        let unknown = parse_nodes(&json!({
            "tasks": [{"label": "x", "prompt": "one", "depends_on": ["nope"]}]
        }))
        .unwrap_err();
        assert!(unknown.to_string().contains("`nope`"), "{unknown}");

        let empty = parse_nodes(&json!({"tasks": []})).unwrap_err();
        assert!(empty.to_string().contains("between 1 and 8"), "{empty}");
    }
}

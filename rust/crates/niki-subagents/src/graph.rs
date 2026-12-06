//! The `tasks` tool: labelled jobs with `depends_on` edges, run by wave.

use std::future::Future;

use futures_util::{FutureExt, StreamExt};
use niki_agent::{CancelHandle, StopReason};
use niki_tools::{Tool, ToolContext, ToolError, ToolOutput};
use serde_json::{Value, json};

use crate::{SubagentTool, TOOL_NAME};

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

/// What happened to one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeStatus {
    /// The child answered.
    Passed {
        /// The answer the parent keeps.
        answer: String,
        /// Model turns the child took.
        steps: u32,
        /// Tool calls the child made.
        tool_calls: usize,
    },
    /// The child could not finish.
    Failed(String),
    /// The job never ran, and why.
    Skipped(String),
}

/// Run the waves, at most `limit` children at once.
///
/// Every job starts as [`NodeStatus::Skipped`] with the reason `cancelled`, so
/// a wave the graph never reaches leaves an honest row. A job whose dependency
/// failed or was skipped is not run; unrelated jobs in the same wave still are.
pub(crate) async fn schedule<F, Fut>(
    nodes: &[Node],
    waves: &[Vec<usize>],
    limit: usize,
    cancel: &CancelHandle,
    mut run: F,
) -> Vec<NodeStatus>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<(String, u32, usize), String>>,
{
    let mut statuses: Vec<NodeStatus> = nodes
        .iter()
        .map(|_| NodeStatus::Skipped("cancelled".to_owned()))
        .collect();
    for wave in waves {
        if cancel.is_cancelled() {
            break;
        }
        let mut runnable: Vec<usize> = Vec::new();
        for &index in wave {
            let blocked = nodes[index].depends_on.iter().find_map(|dep| {
                let at = nodes.iter().position(|node| &node.label == dep)?;
                match &statuses[at] {
                    NodeStatus::Failed(_) | NodeStatus::Skipped(_) => Some(dep),
                    NodeStatus::Passed { .. } => None,
                }
            });
            match blocked {
                Some(dep) => {
                    statuses[index] = NodeStatus::Skipped(format!("{dep} failed"));
                }
                None => runnable.push(index),
            }
        }
        let results = futures_util::stream::iter(
            runnable
                .into_iter()
                .map(|index| run(index).map(move |result| (index, result))),
        )
        .buffer_unordered(limit.max(1))
        .collect::<Vec<_>>()
        .await;
        for (index, result) in results {
            statuses[index] = match result {
                Ok((answer, steps, tool_calls)) => NodeStatus::Passed {
                    answer,
                    steps,
                    tool_calls,
                },
                Err(reason) => NodeStatus::Failed(reason),
            };
        }
    }
    statuses
}

/// The `tasks` tool: a graph of child agents over the session's `task` tool.
pub struct GraphTool {
    child: SubagentTool,
}

impl GraphTool {
    /// Build the tool over the session's existing `task` tool.
    #[must_use]
    pub fn new(child: SubagentTool) -> Self {
        Self { child }
    }
}

impl Tool for GraphTool {
    fn name(&self) -> &str {
        GRAPH_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Run labelled jobs with `depends_on` edges: independent jobs run together, \
         dependents wait for what they need, and every answer comes back in one report."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_NODES,
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": {
                                "type": "string",
                                "description": "A short unique name dependents refer to."
                            },
                            "prompt": {
                                "type": "string",
                                "description": "The complete instruction for the child; \
                                                it cannot see this conversation."
                            },
                            "depends_on": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Labels that must pass before this job starts."
                            }
                        },
                        "required": ["label", "prompt"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["tasks"],
            "additionalProperties": false
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let nodes = parse_nodes(&args)?;
        let waves = waves(&nodes)?;
        let cancel = self.child.cancel_handle();
        let child = self.child.clone();
        let call = ctx.call.clone();
        let statuses = schedule(&nodes, &waves, MAX_CONCURRENT, &cancel, |index| {
            let child = child.clone();
            let prompt = nodes[index].prompt.clone();
            let call = call.clone();
            async move {
                let agent_id = call
                    .as_ref()
                    .map(|call| crate::graph_agent_id(&call.id, index + 1))
                    .unwrap_or_default();
                let mut agent =
                    child.child_for(&[GRAPH_TOOL_NAME, TOOL_NAME], call.as_ref(), &agent_id)?;
                let mut outcome = agent
                    .run(&prompt, &mut |_| {})
                    .await
                    .map_err(|error| error.to_string())?;
                if matches!(&outcome.stop, StopReason::Other(reason) if reason == "cancelled") {
                    if !outcome.text.trim().is_empty() {
                        outcome.text.push_str("\n\n");
                    }
                    outcome.text.push_str("cancelled before it finished");
                }
                Ok((outcome.text, outcome.steps, outcome.tool_calls))
            }
        })
        .await;
        Ok(ToolOutput::new(render(&nodes, &statuses)))
    }
}

fn render(nodes: &[Node], statuses: &[NodeStatus]) -> String {
    const ANSWER_CAP: usize = 4096;
    const TOTAL_CAP: usize = 32768;
    let mut text = String::new();
    let (mut passed, mut failed, mut skipped) = (0usize, 0usize, 0usize);
    let mut used = 0usize;
    for (node, status) in nodes.iter().zip(statuses) {
        match status {
            NodeStatus::Passed {
                answer,
                steps,
                tool_calls,
            } => {
                passed += 1;
                text.push_str(&format!(
                    "✓ {} — {steps} step{}, {tool_calls} tool call{}\n",
                    node.label,
                    plural(*steps as usize),
                    plural(*tool_calls),
                ));
                let answer = answer.trim();
                if answer.is_empty() {
                    continue;
                }
                let (shown, cut) = clip(answer, ANSWER_CAP);
                if used + shown.len() > TOTAL_CAP {
                    text.push_str("  (omitted; the result reached 32 KiB)\n");
                    continue;
                }
                used += shown.len();
                for line in shown.lines() {
                    text.push_str("  ");
                    text.push_str(line);
                    text.push('\n');
                }
                if cut {
                    text.push_str("  … (truncated at 4 KiB)\n");
                }
            }
            NodeStatus::Failed(reason) => {
                failed += 1;
                text.push_str(&format!("× {} — failed: {reason}\n", node.label));
            }
            NodeStatus::Skipped(reason) => {
                skipped += 1;
                text.push_str(&format!("- {} — skipped: {reason}\n", node.label));
            }
        }
    }
    text.push_str(&format!(
        "tasks: {passed} passed, {failed} failed, {skipped} skipped"
    ));
    text
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn clip(text: &str, cap: usize) -> (&str, bool) {
    if text.len() <= cap {
        return (text, false);
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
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
    use niki_agent::CancelHandle;
    use serde_json::json;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn the_cap_holds_and_independent_nodes_all_finish() {
        let nodes = parse_nodes(&json!({
            "tasks": [
                {"label": "a", "prompt": "a"},
                {"label": "b", "prompt": "b"},
                {"label": "c", "prompt": "c"},
                {"label": "d", "prompt": "d"}
            ]
        }))
        .expect("nodes");
        let waves = waves(&nodes).expect("waves");
        let cancel = CancelHandle::new();
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (live_run, peak_run) = (Arc::clone(&live), Arc::clone(&peak));
        let statuses = schedule(&nodes, &waves, 2, &cancel, |_| {
            let (live, peak) = (Arc::clone(&live_run), Arc::clone(&peak_run));
            async move {
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::task::yield_now().await;
                live.fetch_sub(1, Ordering::SeqCst);
                Ok(("done".to_owned(), 1, 0))
            }
        })
        .await;
        assert_eq!(statuses.len(), 4);
        assert!(
            statuses
                .iter()
                .all(|s| matches!(s, NodeStatus::Passed { .. }))
        );
        assert_eq!(
            peak.load(Ordering::SeqCst),
            2,
            "the limit is reached, not exceeded"
        );
    }

    #[tokio::test]
    async fn a_failure_skips_its_dependents_and_spares_the_rest() {
        let nodes = parse_nodes(&json!({
            "tasks": [
                {"label": "schema", "prompt": "schema"},
                {"label": "api", "prompt": "api", "depends_on": ["schema"]},
                {"label": "docs", "prompt": "docs", "depends_on": ["api"]},
                {"label": "lint", "prompt": "lint"}
            ]
        }))
        .expect("nodes");
        let waves = waves(&nodes).expect("waves");
        let cancel = CancelHandle::new();
        let statuses = schedule(&nodes, &waves, 3, &cancel, |index| async move {
            if index == 0 {
                Err("provider refused".to_owned())
            } else {
                Ok(("done".to_owned(), 1, 0))
            }
        })
        .await;
        assert!(matches!(statuses[0], NodeStatus::Failed(_)));
        assert!(matches!(&statuses[1], NodeStatus::Skipped(reason) if reason.contains("schema")));
        assert!(matches!(&statuses[2], NodeStatus::Skipped(reason) if reason.contains("api")));
        assert!(matches!(statuses[3], NodeStatus::Passed { .. }));
    }

    #[tokio::test]
    async fn a_cancelled_graph_starts_no_later_wave() {
        let nodes = parse_nodes(&json!({
            "tasks": [
                {"label": "first", "prompt": "first"},
                {"label": "second", "prompt": "second", "depends_on": ["first"]}
            ]
        }))
        .expect("nodes");
        let waves = waves(&nodes).expect("waves");
        let cancel = CancelHandle::new();
        let started = Arc::new(AtomicUsize::new(0));
        let started_run = Arc::clone(&started);
        let statuses = schedule(&nodes, &waves, 2, &cancel, |_| {
            let started = Arc::clone(&started_run);
            let cancel = cancel.clone();
            async move {
                started.fetch_add(1, Ordering::SeqCst);
                cancel.cancel();
                Ok(("done".to_owned(), 1, 0))
            }
        })
        .await;
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "the second wave never ran"
        );
        assert!(matches!(&statuses[1], NodeStatus::Skipped(reason) if reason == "cancelled"));
    }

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

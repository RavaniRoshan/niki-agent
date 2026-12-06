use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use niki_agent::{Agent, AgentConfig, CancelHandle};
use niki_hooks::{HookRunner, Outcome, PostToolUse, PreToolUse, UserPrompt};
use niki_provider::{ChatRequest, Provider, ProviderError, StopReason, StreamEvent};
use niki_subagents::SubagentTool;
use niki_tools::{CallOrigin, Registry, Tool, ToolContext, ToolError, ToolOutput};
use serde_json::{Value, json};

/// A provider that replays one scripted turn per request and records what it
/// was asked. No network, so the tool is testable anywhere (RULES.md 8).
#[derive(Clone)]
struct Scripted {
    turns: Arc<Mutex<VecDeque<Vec<StreamEvent>>>>,
    seen: Arc<Mutex<Vec<ChatRequest>>>,
}

impl Scripted {
    fn new(turns: Vec<Vec<StreamEvent>>) -> Self {
        Self {
            turns: Arc::new(Mutex::new(turns.into())),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().expect("lock").clone()
    }
}

impl Provider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn stream(
        &self,
        request: ChatRequest,
    ) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.seen.lock().expect("lock").push(request);
        let events = self
            .turns
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_default();
        futures_util::stream::iter(events.into_iter().map(Ok)).boxed()
    }
}

fn text_turn(text: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta(text.to_owned()),
        StreamEvent::Done(StopReason::EndTurn),
    ]
}

fn tool_turn(id: &str, name: &str, arguments: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::ToolCallDelta {
            index: 0,
            id: Some(id.to_owned()),
            name: Some(name.to_owned()),
            arguments: arguments.to_owned(),
        },
        StreamEvent::Done(StopReason::ToolUse),
    ]
}

/// A tool the child must never reach, standing in for `task` itself.
struct FakeTask;

impl Tool for FakeTask {
    fn name(&self) -> &str {
        "task"
    }

    fn description(&self) -> &str {
        "delegates again"
    }

    fn schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new("a child must not delegate"))
    }
}

fn tool<F>(dir: &std::path::Path, child: Scripted, tools: F) -> SubagentTool
where
    F: Fn() -> Registry + Send + Sync + 'static,
{
    let root = dir.to_path_buf();
    SubagentTool::new(tools, move |registry, budget| {
        let ctx = ToolContext::new(&root).map_err(|error| error.to_string())?;
        let settings = AgentConfig {
            model: "child-model".to_owned(),
            max_steps: budget,
            ..AgentConfig::default()
        };
        Ok(Agent::new(Box::new(child.clone()), ctx, settings).with_registry(registry))
    })
}

fn args() -> Value {
    json!({
        "description": "inspect the tree",
        "prompt": "list the workspace and answer with one sentence"
    })
}

#[tokio::test]
async fn the_childs_answer_is_returned_with_a_summary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ToolContext::new(dir.path()).expect("workspace");
    let child = Scripted::new(vec![text_turn("the tree has three files")]);
    let tool = tool(dir.path(), child, Registry::new);

    let output = tool.run(args(), &ctx).await.expect("run");

    assert!(
        output.text.contains("the tree has three files"),
        "{}",
        output.text
    );
    assert!(
        output
            .text
            .contains("subagent: inspect the tree — 1 steps, 0 tool calls"),
        "{}",
        output.text
    );
    assert!(!output.truncated);
}

#[tokio::test]
async fn the_child_cannot_see_the_task_tool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ToolContext::new(dir.path()).expect("workspace");
    let child = Scripted::new(vec![text_turn("done")]);
    let observed = child.clone();
    let tool = tool(dir.path(), child, || {
        let mut registry = Registry::new();
        registry.register(FakeTask);
        registry
    });

    tool.run(args(), &ctx).await.expect("run");

    let requests = observed.requests();
    assert_eq!(requests.len(), 1);
    let names: Vec<&str> = requests[0]
        .tools
        .iter()
        .map(|spec| spec.name.as_str())
        .collect();
    assert!(!names.contains(&"task"), "{names:?}");
    assert!(names.contains(&"read_file"), "{names:?}");
}

#[tokio::test]
async fn running_out_of_budget_returns_what_the_child_produced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ToolContext::new(dir.path()).expect("workspace");
    let child = Scripted::new(vec![
        tool_turn("c1", "list_dir", r#"{"path":"."}"#),
        tool_turn("c2", "list_dir", r#"{"path":"."}"#),
        text_turn("never reached"),
    ]);
    let tool = tool(dir.path(), child, Registry::new).with_step_budget(2);

    let output = tool.run(args(), &ctx).await.expect("run");

    assert!(
        output
            .text
            .contains("subagent: inspect the tree — 2 steps, 2 tool calls"),
        "{}",
        output.text
    );
    assert!(
        output.text.contains("step budget of 2 ran out"),
        "{}",
        output.text
    );
}

#[tokio::test]
async fn a_cancelled_child_returns_promptly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ToolContext::new(dir.path()).expect("workspace");
    let cancel = CancelHandle::new();
    cancel.cancel();
    let child = Scripted::new(vec![text_turn("never reached")]);
    let observed = child.clone();
    let tool = tool(dir.path(), child, Registry::new).with_cancel(cancel);

    let started = Instant::now();
    let output = tool.run(args(), &ctx).await.expect("run");
    let elapsed = started.elapsed();

    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
    assert!(output.text.contains("cancelled"), "{}", output.text);
    assert!(
        observed.requests().is_empty(),
        "the child never called the model"
    );
}

#[tokio::test]
async fn a_missing_description_is_an_argument_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = ToolContext::new(dir.path()).expect("workspace");
    let child = Scripted::new(Vec::new());
    let tool = tool(dir.path(), child, Registry::new);

    let error = tool
        .run(json!({"prompt": "do it"}), &ctx)
        .await
        .expect_err("no label");

    assert!(
        matches!(error, ToolError::InvalidArguments(ref message) if message.contains("description"))
    );
}

/// A stand-in tool the child is told to drop by name.
struct FakeShell;

impl Tool for FakeShell {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        "runs a command"
    }

    fn schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new("ran"))
    }
}

#[tokio::test]
async fn a_child_built_without_a_name_does_not_advertise_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let child = Scripted::new(vec![text_turn("done")]);
    let observed = child.clone();
    let tool = tool(dir.path(), child, || {
        let mut registry = Registry::new();
        registry.register(FakeShell);
        registry
    });

    let mut agent = tool.child_without(&["shell"]).expect("a child");
    let _ = agent.run("say hi", &mut |_| {}).await.expect("run");

    let requests = observed.requests();
    let names: Vec<&str> = requests[0]
        .tools
        .iter()
        .map(|spec| spec.name.as_str())
        .collect();
    assert!(!names.contains(&"shell"), "{names:?}");
    assert!(names.contains(&"read_file"), "{names:?}");
}

#[test]
fn the_tasks_tool_runs_two_children_and_reports_both() {
    use niki_subagents::GraphTool;

    let workspace = tempfile::tempdir().expect("workspace");
    let turns = vec![text_turn("schema done"), text_turn("api done")];
    let tool = tool(workspace.path(), Scripted::new(turns), Registry::new);
    let graph = GraphTool::new(tool);
    let ctx = ToolContext::new(workspace.path()).expect("workspace");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let output = runtime
        .block_on(graph.run(
            json!({"tasks": [
                {"label": "schema", "prompt": "schema"},
                {"label": "api", "prompt": "api", "depends_on": ["schema"]}
            ]}),
            &ctx,
        ))
        .expect("a result");
    assert!(output.text.contains("schema done"), "{}", output.text);
    assert!(output.text.contains("api done"), "{}", output.text);
    assert!(output.text.contains("tasks: 2 passed"), "{}", output.text);
}

#[test]
fn tasks_without_edges_still_report_every_answer() {
    use niki_subagents::GraphTool;

    let workspace = tempfile::tempdir().expect("workspace");
    let turns = vec![text_turn("left done"), text_turn("right done")];
    let tool = tool(workspace.path(), Scripted::new(turns), Registry::new);
    let graph = GraphTool::new(tool);
    let ctx = ToolContext::new(workspace.path()).expect("workspace");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let output = runtime
        .block_on(graph.run(
            json!({"tasks": [
                {"label": "left", "prompt": "left"},
                {"label": "right", "prompt": "right"}
            ]}),
            &ctx,
        ))
        .expect("a result");
    assert!(output.text.contains("left done"), "{}", output.text);
    assert!(output.text.contains("right done"), "{}", output.text);
    assert!(output.text.contains("tasks: 2 passed"), "{}", output.text);
}

/// `(session_id, agent_id, parent_tool_use_id)` as one hook saw them.
type Identity = (Option<String>, Option<String>, Option<String>);

/// A hook runner that records the identity every `PreToolUse` carried.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<Identity>>,
}

impl HookRunner for Recorder {
    fn user_prompt_submit(&self, _request: &UserPrompt<'_>) -> Outcome {
        Outcome::default()
    }

    fn pre_tool_use(&self, request: &PreToolUse<'_>) -> Outcome {
        self.seen.lock().expect("lock").push((
            request.session_id.map(str::to_owned),
            request.agent.map(|agent| agent.agent_id.to_owned()),
            request
                .agent
                .map(|agent| agent.parent_tool_use_id.to_owned()),
        ));
        Outcome::default()
    }

    fn post_tool_use(&self, _request: &PostToolUse<'_>) -> Outcome {
        Outcome::default()
    }
}

#[tokio::test]
async fn a_childs_hooks_carry_the_session_and_the_parent_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "hi").expect("write");
    let child = Scripted::new(vec![
        tool_turn("child-1", "read_file", r#"{"file_path":"a.txt"}"#),
        text_turn("read it"),
    ]);
    let recorder = Arc::new(Recorder::default());
    let hooks: Arc<dyn HookRunner> = recorder.clone();
    let root = dir.path().to_path_buf();
    let tool = SubagentTool::new(Registry::new, move |registry, budget| {
        let ctx = ToolContext::new(&root).map_err(|error| error.to_string())?;
        let settings = AgentConfig {
            model: "child-model".to_owned(),
            max_steps: budget,
            ..AgentConfig::default()
        };
        Ok(Agent::new(Box::new(child.clone()), ctx, settings)
            .with_registry(registry)
            .with_hooks(Arc::clone(&hooks)))
    });
    let ctx = ToolContext::new(dir.path())
        .expect("workspace")
        .for_call(CallOrigin {
            id: "parent-7".to_owned(),
            session_id: Some("session-1".to_owned()),
        });

    tool.run(args(), &ctx).await.expect("run");

    let seen = recorder.seen.lock().expect("lock").clone();
    assert_eq!(
        seen,
        vec![(
            Some("session-1".to_owned()),
            Some("task-parent-7".to_owned()),
            Some("parent-7".to_owned()),
        )]
    );
}

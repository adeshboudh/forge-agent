//! Several browser steps in one call.
//!
//! Between two calls the model is asked what to do next, and that is where the
//! time goes: a click takes about a second, the question 2 to 30. Typing a word,
//! pressing Enter and looking at the result has nothing to decide in between.
//!
//! **Every step passes the same gate as a call of its own** (`dispatcher::check`,
//! then `execute`), at the moment it runs: what step 3 would click is only known
//! once step 2 has happened. So the batch itself is `ReadOnly`: it does nothing
//! that its steps are not asked about one by one.
//!
//! **A step that needs a question ends the batch** and is not run. The model
//! sends it alone, and the person is asked about that one step, with the page as
//! it is. One yes for a whole list would be a yes to steps nobody has looked at,
//! on a page that may change under them.
//!
//! It stops at the first step that fails, too. The later ones were planned for a
//! page that did not come.
//!
//! Claude in Chrome has the same tool under the same name. The other way is
//! several tool calls in one reply, which forge also runs in order; but the
//! model did not do that by itself in the sessions read, and the calls after a
//! failed one would still run.
//!
//! NAIVE: hooks see one call of `browser_batch`, not its steps, and the limit on
//! tool calls counts it as one.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::providers::provider::ModelToolCall;
use crate::security::commands::CommandRules;
use crate::security::permissions::PermissionDecision;
use crate::tools::dispatcher::{check, execute};
use crate::tools::registry::ToolRegistry;
use crate::tools::tool::{
    BoxFuture, Invocation, PICTURES, Tool, ToolContext, ToolOutcome, ToolRisk,
};

/// Enough for a form. A longer plan is a guess about pages not seen yet.
const MAX_STEPS: usize = 10;

pub struct Batch {
    name: String,
    /// The browser's own tools. This one is not among them, so no batch holds
    /// another.
    tools: ToolRegistry,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    steps: Vec<Step>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Step {
    tool: String,
    args: Value,
}

impl Batch {
    /// `prefix`: what the tools' names begin with, `mcp__browser__`.
    pub fn new(prefix: &str, tools: &[Arc<dyn Tool>]) -> Result<Self, String> {
        let mut registry = ToolRegistry::default();
        for tool in tools {
            registry.register(tool.clone())?;
        }
        Ok(Self {
            name: format!("{prefix}browser_batch"),
            tools: registry,
        })
    }

    /// The model writes `browser_click`; the full name is understood as well.
    fn call(&self, step: &Step, id: &str) -> ModelToolCall {
        let prefix = self.name.trim_end_matches("browser_batch");
        let name = if step.tool.starts_with(prefix) {
            step.tool.clone()
        } else {
            format!("{prefix}{}", step.tool)
        };
        ModelToolCall {
            id: id.to_owned(),
            name,
            args: step.args.clone(),
        }
    }
}

impl Tool for Batch {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Run several browser steps in order with one call, without waiting for you in between. Much \
         faster than one call each: use it whenever you already know the next steps, and end it with \
         what you need to decide what comes after. Example, a guess in a game: browser_type the word, \
         browser_press_key Enter, browser_wait_for 2 seconds if the page animates, browser_snapshot, \
         browser_take_screenshot. Example, a form: browser_type for each field, browser_click the \
         button, browser_snapshot. Each step takes the same arguments as the tool it names. Refs \
         come from the last snapshot you have seen: if a step needs a ref that only appears after an \
         earlier step, end the batch before it. It stops at the first step that fails or that the \
         user has to allow; send such a step on its own."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn parameters(&self) -> Value {
        let prefix = self.name.trim_end_matches("browser_batch");
        let names = self.tools.names();
        let names: Vec<&str> = names.iter().map(|n| n.trim_start_matches(prefix)).collect();
        json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_STEPS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "tool": {"type": "string", "enum": names},
                            "args": {
                                "type": "object",
                                "description": "The arguments of that tool, its `risk` included"
                            }
                        },
                        "required": ["tool", "args"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["steps"],
            "additionalProperties": false
        })
    }

    fn prepare(self: Arc<Self>, args: Value) -> Result<Box<dyn Invocation>, String> {
        let args: Args = serde_json::from_value(args)
            .map_err(|e| format!("Invalid arguments for {}: {e}", self.name))?;
        if args.steps.is_empty() || args.steps.len() > MAX_STEPS {
            return Err(format!("steps: between 1 and {MAX_STEPS}, not {}", args.steps.len()));
        }
        // All of them before the first runs: half a form is worse than none.
        let mut problems = Vec::new();
        for (n, step) in args.steps.iter().enumerate() {
            let call = self.call(step, "");
            let problem = match self.tools.get(&call.name) {
                Some(tool) => tool.prepare(call.args).err(),
                None => Some(format!("there is no tool {:?}", step.tool)),
            };
            problems.extend(problem.map(|p| format!("step {}: {p}", n + 1)));
        }
        if !problems.is_empty() {
            return Err(format!("Nothing was run.\n{}", problems.join("\n")));
        }
        Ok(Box::new(Prepared {
            batch: self,
            steps: args.steps,
        }))
    }
}

struct Prepared {
    batch: Arc<Batch>,
    steps: Vec<Step>,
}

impl Invocation for Prepared {
    fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<ToolOutcome> {
        Box::pin(async move {
            let total = self.steps.len();
            let mut said = Vec::new();
            let mut pictures = Vec::new();
            let mut stopped = false;
            for (n, step) in self.steps.iter().enumerate() {
                let head = format!("Step {} of {total}, {}", n + 1, step.tool);
                let call = self.batch.call(step, &ctx.call_id);
                // The person's command rules are about `bash`. Nothing here is.
                let checked = check(
                    &self.batch.tools,
                    ctx.mode,
                    &CommandRules::default(),
                    None,
                    None,
                    &call,
                );
                let refused = match &checked {
                    Ok(checked) => match &checked.decision {
                        PermissionDecision::Allow => None,
                        PermissionDecision::Ask { reason } => Some(format!(
                            "not run, the user has to allow it: {reason}. Send this step on its own, \
                             not in a batch, and the user is asked"
                        )),
                        PermissionDecision::Deny { reason } => Some(format!("not allowed: {reason}")),
                    },
                    Err(_) => Some("not run, its arguments are not valid".into()),
                };
                let (Ok(checked), None) = (checked, &refused) else {
                    said.push(format!("{head}: {}.", refused.unwrap_or_default()));
                    stopped = true;
                    break;
                };
                let outcome = execute(checked, ctx.clone()).await;
                if let Some(Value::Array(kept)) =
                    outcome.metadata.as_ref().and_then(|m| m.get(PICTURES))
                {
                    pictures.extend(kept.iter().cloned());
                }
                let text = outcome.output.or(outcome.error).unwrap_or_default();
                if !outcome.ok {
                    said.push(format!("{head}: FAILED.\n{text}"));
                    stopped = true;
                    break;
                }
                // What a click in the middle prints is the page's address,
                // which the steps after it tell as well.
                if n + 1 == total || looks(&step.tool) {
                    said.push(format!("{head}: done.\n{text}"));
                } else {
                    said.push(format!("{head}: done."));
                }
            }
            if stopped && said.len() < total {
                said.push(format!(
                    "Steps {} to {total} were not run. Those before step {} were, and are not undone.",
                    said.len() + 1,
                    said.len()
                ));
            }
            let text = said.join("\n\n");
            let mut outcome = if stopped {
                ToolOutcome::fail(text)
            } else {
                ToolOutcome::success(text)
            };
            if !pictures.is_empty() {
                outcome.metadata = Some(json!({ PICTURES: pictures }));
            }
            outcome
        })
    }
}

/// Whether a step is there for what it prints.
fn looks(tool: &str) -> bool {
    [
        "browser_snapshot",
        "browser_take_screenshot",
        "browser_console_messages",
        "browser_network_requests",
    ]
    .iter()
    .any(|name| tool.ends_with(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tool::Connection;
    use crate::mcp::{McpClient, browser};
    use crate::security::permissions::PermissionMode::{self, Auto, Plan, Work};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, split};

    /// A driver that answers every call with one shop page, fails a click on
    /// `e9`, and keeps the names of the calls that reached it.
    fn shop() -> (ToolRegistry, Arc<std::sync::Mutex<Vec<String>>>) {
        let (near, far) = tokio::io::duplex(1 << 16);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let (read, mut write) = split(far);
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let ask: Value = serde_json::from_str(&line).unwrap();
                let Some(id) = ask.get("id") else { continue };
                let result = if ask["method"] == "initialize" {
                    json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "s", "version": "0"}})
                } else {
                    log.lock().unwrap().push(ask["params"]["name"].as_str().unwrap().to_owned());
                    assert!(ask["params"]["arguments"].get("risk").is_none(), "{line}");
                    let page = "### Page\n- Page URL: https://shop.example/\n### Snapshot\n```yaml\n- textbox \"Guess\" [ref=e1]\n- button \"Pay now\" [ref=e2]\n- button \"Gone\" [ref=e9]\n```";
                    let failed = ask["params"]["arguments"]["target"] == "e9";
                    json!({"isError": failed, "content": [{"type": "text", "text": page}]})
                };
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                write.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            }
        });
        let (read, write) = split(near);
        let client = std::sync::Mutex::new(Some(McpClient::from_streams(read, write, None)));
        let connection = Connection::on_demand(Box::new(move || {
            let client = client.lock().unwrap().take();
            Box::pin(async move {
                let mut client = client.ok_or("started twice")?;
                client.initialize().await.map_err(|e| e.to_string())?;
                Ok(client)
            })
        }));
        let mut registry = ToolRegistry::default();
        for tool in browser::offer(&connection) {
            registry.register(tool).unwrap();
        }
        (registry, seen)
    }

    async fn run(tools: &ToolRegistry, mode: PermissionMode, steps: Value) -> ToolOutcome {
        let call = ModelToolCall {
            id: "c".into(),
            name: "mcp__browser__browser_batch".into(),
            args: json!({"steps": steps}),
        };
        let checked = match check(tools, mode, &CommandRules::default(), None, None, &call) {
            Ok(checked) => checked,
            Err(outcome) => return outcome,
        };
        assert_eq!(checked.decision, PermissionDecision::Allow);
        let ctx = ToolContext {
            cwd: ".".into(),
            workspace_root: ".".into(),
            cancel: Default::default(),
            max_output_bytes: 20_000,
            call_id: "c".into(),
            artifacts_dir: None,
            mode,
            write_lock: None,
            confine: None,
        };
        execute(checked, ctx).await
    }

    fn open() -> Value {
        json!({"tool": "browser_navigate", "args": {"url": "https://shop.example/", "risk": "low"}})
    }

    fn look() -> Value {
        json!({"tool": "browser_snapshot", "args": {}})
    }

    fn click(target: &str) -> Value {
        json!({"tool": "browser_click", "args": {"target": target, "risk": "low"}})
    }

    #[tokio::test]
    async fn a_guess_is_one_call_and_only_what_was_asked_to_be_seen_comes_back() {
        let (tools, seen) = shop();
        let guess = json!([
            open(),
            look(),
            {"tool": "browser_type", "args": {"target": "e1", "text": "Galio", "risk": "low"}},
            {"tool": "browser_press_key", "args": {"key": "Enter", "risk": "low"}},
            look(),
        ]);
        let text = run(&tools, Auto, guess).await.output.unwrap();
        println!("{text}");
        let calls = ["navigate", "snapshot", "type", "press_key", "snapshot"];
        assert_eq!(*seen.lock().unwrap(), calls.map(|c| format!("browser_{c}")));
        assert!(text.contains("Step 3 of 5, browser_type: done.\n\nStep 4 of 5"), "{text}");
        assert_eq!(text.matches("Guess").count(), 2, "the two snapshots: {text}");
    }

    /// The button is only known once the page is open, so this cannot be seen
    /// before the batch starts.
    #[tokio::test]
    async fn a_risky_step_ends_the_batch_and_never_reaches_the_browser() {
        let (tools, seen) = shop();
        let outcome = run(&tools, Auto, json!([open(), look(), click("e2"), look()])).await;
        let text = outcome.error.unwrap();
        assert!(text.contains("Step 3 of 4, browser_click: not run, the user has to allow it"), "{text}");
        assert!(text.contains("may spend money") && text.contains("Steps 4 to 4 were not run"), "{text}");
        assert_eq!(*seen.lock().unwrap(), ["browser_navigate", "browser_snapshot"]);
    }

    #[tokio::test]
    async fn it_stops_at_the_first_failure_and_runs_nothing_if_a_step_is_malformed() {
        let (tools, seen) = shop();
        let outcome = run(&tools, Auto, json!([open(), look(), click("e9"), look()])).await;
        assert!(outcome.error.unwrap().contains("Step 3 of 4, browser_click: FAILED"));
        assert_eq!(seen.lock().unwrap().len(), 3);

        for bad in [
            json!({"tool": "browser_click", "args": {"target": "e1"}}),
            json!({"tool": "browser_batch", "args": {"steps": []}}),
            json!({"tool": "browser_evaluate", "args": {}}),
        ] {
            let text = run(&tools, Auto, json!([look(), bad])).await.error.unwrap();
            assert!(text.contains("Nothing was run.\nstep 2: "), "{text}");
        }
        assert_eq!(seen.lock().unwrap().len(), 3, "nothing more reached it");
    }

    #[tokio::test]
    async fn a_batch_is_no_way_around_the_mode() {
        for mode in [Plan, Work] {
            let (tools, seen) = shop();
            let outcome = run(&tools, mode, json!([open(), look()])).await;
            assert!(!outcome.ok && seen.lock().unwrap().is_empty(), "{mode:?}: {outcome:?}");
        }
    }
}

//! The tool contract (ARCHITECTURE.md sections 3.4 and 8.1).
//!
//! This file owns one boundary: where untrusted model output becomes typed
//! data. A tool is used in two steps, `prepare` then `execute`, so that the
//! permission decision can sit between them (section 8.2).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::agent::events::EventPayload;
use crate::mcp::screen::Reach;

/// A boxed, sendable future. Needed wherever a trait object returns async work.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// How dangerous a tool is (section 10). A tool declares this; the permission
/// layer decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRisk {
    ReadOnly,
    WorkspaceWrite,
    /// Runs on this machine and can reach anything from it. A command's text can
    /// still be read, which is how `Destructive` ones are found.
    ExternalEffect,
    /// Runs or sends something somewhere else, or nothing here can tell what it
    /// does: an MCP server, `git push`, `curl ... | sh`.
    RemoteEffect,
    Destructive,
}

/// The key in `ToolOutcome::metadata` for the pictures a tool saved, as a list
/// of `events::Picture`.
pub const PICTURES: &str = "pictures";

/// What a tool returns. Not the `tool.result` event: a tool does not know its
/// call id or duration, so the dispatcher adds those.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    pub ok: bool,
    pub output: Option<String>,
    pub error: Option<String>,
    /// Structured extras. Never shown to the model directly.
    pub metadata: Option<Value>,
}

impl ToolOutcome {
    pub fn success(output: impl Into<String>) -> Self {
        Self {
            ok: true,
            output: Some(output.into()),
            error: None,
            metadata: None,
        }
    }

    pub fn fail(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            output: None,
            error: Some(error.into()),
            metadata: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
    pub workspace_root: PathBuf,
    /// Cooperative: long-running tools must check it.
    pub cancel: CancellationToken,
    /// Never hand the model unbounded output (section 8.3).
    pub max_output_bytes: usize,
    /// The provider's id for this call. Untrusted text.
    pub call_id: String,
    /// Where this session keeps full command output.
    pub artifacts_dir: Option<PathBuf>,
    /// The permission mode this call was judged under. A tool that starts
    /// another agent hands it on, so the worker is never more permitted than
    /// the agent that started it.
    pub mode: crate::security::permissions::PermissionMode,
    /// Which files this agent may change, when it was started with a scope (a
    /// worker). `None` for the agent a person is talking to. Checked by the
    /// tools that write, after the protected-folder rule.
    pub write_lock: Option<std::sync::Arc<crate::security::lock::WriteLock>>,
    /// Limits on any command this call starts. A tool that starts one must
    /// apply them (see `security::confine`).
    pub confine: Option<Arc<crate::security::confine::Confine>>,
}

impl ToolContext {
    /// Where a write to `path` would go: the protected-folder rule first, then,
    /// for an agent with a scope, the lock. Every tool that changes a file asks
    /// here, so the two cannot be checked in one tool and forgotten in another.
    pub fn resolve_for_write(
        &self,
        path: &str,
    ) -> Result<crate::security::paths::Resolved, String> {
        let found = crate::security::paths::resolve_for_write(path, &self.workspace_root)?;
        if let Some(lock) = &self.write_lock {
            lock.check(&found.relative)?;
        }
        Ok(found)
    }
}

/// Cut `text` to the limit and say so. The model must know the view is partial.
pub fn truncate(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    // Slicing a `str` mid-character panics, so step back to a boundary.
    let kept = &text[..text.floor_char_boundary(max_bytes)];
    let notice = truncation_notice(text.len() as u64, max_bytes);
    (format!("{kept}{notice}"), true)
}

pub(crate) fn truncation_notice(bytes: u64, limit: usize) -> String {
    format!("\n\n[truncated: {bytes} bytes exceeded the {limit} byte limit]")
}

/// The registry-facing shape: arguments are still untyped JSON here.
pub trait Tool: Send + Sync {
    /// Borrowed from `self`, not `'static`: a tool that arrives at runtime (an
    /// MCP server's) owns its name. Built-in tools still return literals,
    /// which satisfy the shorter lifetime for free.
    fn name(&self) -> &str;
    /// Written for the model. This is prompt surface.
    fn description(&self) -> &str;
    fn risk(&self) -> ToolRisk;
    /// JSON Schema sent to the model.
    fn parameters(&self) -> Value;
    /// Its point is a picture, so it is no use to a model that cannot see one.
    fn returns_pictures(&self) -> bool {
        false
    }
    /// Parse and validate. Runs nothing.
    fn prepare(self: Arc<Self>, args: Value) -> Result<Box<dyn Invocation>, String>;
}

/// A validated call, ready to run once permitted.
pub trait Invocation: Send {
    fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<ToolOutcome>;

    /// An event to write to the log after the call is permitted and before it
    /// runs, for a tool whose work should be visible while it is still going
    /// (a sub-agent's session id, so a screen can follow it). Almost every
    /// tool has none. `call_id` is the call this belongs to.
    fn announce(&self, _call_id: &str) -> Option<EventPayload> {
        None
    }

    /// The shell command this call would run, for the person's command rules
    /// (`security::commands`). A tool that hands text to a shell must say so.
    fn command(&self) -> Option<&str> {
        None
    }

    /// Why the model wants this command to run outside the person's
    /// confinement (`security::confine`), if it does. It is only a request:
    /// the dispatcher turns it into a question.
    fn unconfined(&self) -> Option<&str> {
        None
    }

    /// What a call to a browser or desktop driver would touch (`mcp::screen`).
    /// The dispatcher uses it in place of the tool's fixed risk.
    fn reach(&self) -> Option<&Reach> {
        None
    }

    /// The person said "always" to what `reach` covers.
    fn grant(&self) {}
}

/// What a tool author writes. Every `TypedTool` is automatically a `Tool`.
pub trait TypedTool: Send + Sync + 'static {
    /// One declaration yields both the schema and the parser, as a Pydantic
    /// model would.
    type Args: DeserializeOwned + JsonSchema + Send + 'static;

    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn risk(&self) -> ToolRisk;

    /// Checks the type cannot express. A schema `range` only *describes* a
    /// limit to the model; it does not enforce it.
    fn validate(&self, _args: &Self::Args) -> Result<(), String> {
        Ok(())
    }

    /// See `Invocation::command`.
    fn command(_args: &Self::Args) -> Option<&str> {
        None
    }

    /// See `Invocation::unconfined`.
    fn unconfined(_args: &Self::Args) -> Option<&str> {
        None
    }

    fn run(&self, args: Self::Args, ctx: ToolContext) -> impl Future<Output = ToolOutcome> + Send;
}

struct Prepared<T: TypedTool> {
    tool: Arc<T>,
    args: T::Args,
}

impl<T: TypedTool> Invocation for Prepared<T> {
    fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<ToolOutcome> {
        Box::pin(async move { self.tool.run(self.args, ctx).await })
    }

    fn command(&self) -> Option<&str> {
        T::command(&self.args)
    }

    fn unconfined(&self) -> Option<&str> {
        T::unconfined(&self.args)
    }
}

/// The blanket implementation: the one place where JSON becomes `T::Args`.
impl<T: TypedTool> Tool for T {
    fn name(&self) -> &'static str {
        TypedTool::name(self)
    }

    fn description(&self) -> &'static str {
        TypedTool::description(self)
    }

    fn risk(&self) -> ToolRisk {
        TypedTool::risk(self)
    }

    fn parameters(&self) -> Value {
        let mut schema = schemars::schema_for!(T::Args).to_value();
        if let Some(object) = schema.as_object_mut() {
            // Spent tokens on every request, and tells the model nothing.
            object.remove("$schema");
            object.remove("title");
        }
        schema
    }

    fn prepare(self: Arc<Self>, args: Value) -> Result<Box<dyn Invocation>, String> {
        let name = TypedTool::name(&*self);
        let invalid = |detail: String| format!("Invalid arguments for {name}: {detail}");

        // serde would also accept an array, filling fields by position.
        if !args.is_object() {
            return Err(invalid("expected a JSON object".into()));
        }
        // The wrapper adds the failing field's name to serde's message.
        let args: T::Args =
            serde_path_to_error::deserialize(args).map_err(|e| invalid(e.to_string()))?;
        self.validate(&args).map_err(invalid)?;
        Ok(Box::new(Prepared { tool: self, args }))
    }
}

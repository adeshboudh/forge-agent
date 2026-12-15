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

/// A boxed, sendable future. Needed wherever a trait object returns async work.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// How dangerous a tool is (section 10). A tool declares this; the permission
/// layer decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRisk {
    ReadOnly,
    WorkspaceWrite,
    ExternalEffect,
    Destructive,
}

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
    fn name(&self) -> &'static str;
    /// Written for the model. This is prompt surface.
    fn description(&self) -> &'static str;
    fn risk(&self) -> ToolRisk;
    /// JSON Schema sent to the model.
    fn parameters(&self) -> Value;
    /// Parse and validate. Runs nothing.
    fn prepare(self: Arc<Self>, args: Value) -> Result<Box<dyn Invocation>, String>;
    /// An extra sentence for the approval prompt, from the call's arguments
    /// (ticket #11: starting an agent program names the missing governance).
    /// Best-effort: `None` (or a failed parse inside) keeps the stock reason.
    fn approval_note(&self, _args: &Value) -> Option<String> {
        None
    }
}

/// A validated call, ready to run once permitted.
pub trait Invocation: Send {
    fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<ToolOutcome>;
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

    /// An extra sentence for the approval prompt, from validated arguments.
    /// The blanket `Tool` impl parses the JSON and delegates here, so authors
    /// write this, not the untyped version above.
    fn approval_note(&self, _args: &Self::Args) -> Option<String> {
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

    fn approval_note(&self, args: &Value) -> Option<String> {
        // A call that would not validate has no note; `prepare` reports the
        // real error and the stock reason stands.
        let parsed: T::Args = serde_path_to_error::deserialize(args).ok()?;
        TypedTool::approval_note(self, &parsed)
    }
}

//! The provider contract (ARCHITECTURE.md sections 3.1 and 7).
//!
//! The runtime speaks this one protocol; vendor wire formats live in adapters.
//! Adding a provider should add one file and change nothing else.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::tools::registry::ToolSchema;

/// A tool call as the model proposed it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelToolCall {
    /// Provider-supplied, or made up by the adapter.
    pub id: String,
    pub name: String,
    /// Untrusted until a tool's `prepare` parses it. If the model sent text
    /// that is not valid JSON, the adapter passes it as a JSON string, so it
    /// fails validation and the model is told.
    pub args: Value,
}

/// The picture formats forge passes on, by the names they have in a log and on
/// the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageKind {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
}

impl ImageKind {
    /// From the first bytes, which every format has its own of.
    pub fn of(data: &[u8]) -> Option<Self> {
        if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if data.starts_with(b"\xff\xd8\xff") {
            Some(Self::Jpeg)
        } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
            Some(Self::Webp)
        } else {
            None
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }
}

/// A picture for the model to look at. It holds the bytes, so an adapter never
/// reads a session's files. `Arc`: a retry clones the whole request, and that
/// must not copy every picture in it.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub kind: ImageKind,
    pub data: Arc<[u8]>,
}

/// By hand: the derived one would print every byte into a log or a failed test.
impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Image({}, {} bytes)", self.kind.mime(), self.data.len())
    }
}

/// The normalized conversation.
///
/// NAIVE: text and tool calls sit side by side with no order between them.
/// pi and Anthropic use an ordered list of content blocks, which can express
/// "said, called, said more" and carry reasoning. We change this when a model
/// interleaves reasoning with tool calls.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelMessage {
    System {
        content: String,
    },
    User {
        content: String,
    },
    Assistant {
        content: String,
        tool_calls: Vec<ModelToolCall>,
    },
    Tool {
        /// Matches the `ModelToolCall` it answers.
        tool_call_id: String,
        content: String,
        /// Adapters with no error channel prefix the text instead.
        ok: bool,
        /// What the tool returned to look at. Each adapter puts it where its
        /// API allows. Empty for a model that takes no pictures: the caller
        /// checks (`PriceBook::sees_images`), the adapter does not.
        images: Vec<Image>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    pub messages: Vec<ModelMessage>,
    pub tools: Vec<ToolSchema>,
    pub model: String,
    pub max_tokens: Option<u32>,
    /// How hard to think, in the provider's own word ("low", "xhigh"). `None`
    /// leaves it to the model.
    pub effort: Option<String>,
}

/// Why one API response ended. Not the run's `StopReason`: "the model wants
/// tools" is not "the agent finished".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelStopReason {
    Stop,
    ToolCalls,
    /// Hit the output cap: the reply is incomplete.
    MaxTokens,
    ContentFilter,
    Error,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Prompt-cache hits. `None` means not reported, which is not zero.
    pub cached_input_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelResponse {
    pub text: String,
    pub tool_calls: Vec<ModelToolCall>,
    pub stop_reason: ModelStopReason,
    pub usage: Option<ModelUsage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub tool_calling: bool,
    pub streaming: bool,
    pub reasoning: bool,
    pub vision: bool,
    pub max_context_tokens: Option<u64>,
}

/// Categories the runtime treats differently (section 18). Each adapter maps
/// its vendor's errors onto these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    Auth(String),
    /// Rate limits, 5xx and broken connections: the loop asks again.
    Transient(String),
    Cancelled,
    Other(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth(detail) => write!(f, "authentication failed: {detail}"),
            Self::Transient(detail) => write!(f, "provider unavailable: {detail}"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Other(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for ProviderError {}

/// The future borrows the provider, hence the lifetime.
pub type GenerateFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ModelResponse, ProviderError>> + Send + 'a>>;

pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> ProviderCapabilities;
    /// The model this provider wants used, when the choice is not the run's
    /// to make. Only the `Switchboard` answers: `/connect` picks the model
    /// together with the provider, after the run was configured.
    fn model(&self) -> Option<String> {
        None
    }
    /// How hard that model is to think, chosen in the same place.
    fn effort(&self) -> Option<String> {
        None
    }
    /// Must return `ProviderError::Cancelled` promptly once `cancel` fires.
    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_>;

    /// Like `generate`, but also sends each piece of text as it arrives. The
    /// returned response is still the whole reply, so the loop decides
    /// everything from that and deltas are only for showing.
    ///
    /// The default suits an adapter that cannot stream: it sends nothing.
    fn generate_streaming(
        &self,
        request: ModelRequest,
        deltas: mpsc::Sender<String>,
        cancel: CancellationToken,
    ) -> GenerateFuture<'_> {
        drop(deltas);
        self.generate(request, cancel)
    }
}

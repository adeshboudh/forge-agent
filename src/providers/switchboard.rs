//! One provider the runtime holds for a whole session, pointed at whichever
//! real provider `/connect` last chose.
//!
//! Why it exists: the runtime is given its provider once, but a first-time user
//! has none until they type `/connect` inside the running chat. Rebuilding the
//! runtime mid-session would throw away the conversation. So the runtime holds
//! this, and `/connect` points it somewhere. (Boundary 2 holds: the runtime
//! still sees only `LlmProvider`.)
//!
//! It also owns the model name, because `/connect` chooses the model together
//! with the provider. The runtime asks `model()` for each request (and for the
//! log), so the model it records is the model it used.
//!
//! NAIVE: switching provider mid-session keeps the conversation as it is and
//! hands it to the new provider. Message formats are already provider-neutral,
//! so that works, but a tool-call id or a long history that one vendor accepts
//! another may not. Production harnesses (opencode, pi) restrict or re-validate
//! on a switch; we do not yet.

use std::sync::{Arc, PoisonError, RwLock};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::provider::{
    GenerateFuture, LlmProvider, ModelRequest, ProviderCapabilities, ProviderError,
};

struct Active {
    /// A catalog id, so it can be handed out without borrowing the lock.
    id: &'static str,
    provider: Arc<dyn LlmProvider>,
    model: String,
    /// How hard that model is to think. Beside the model because the words
    /// differ from model to model: one without the other means nothing.
    effort: Option<String>,
}

#[derive(Default)]
pub struct Switchboard {
    active: RwLock<Option<Active>>,
}

impl Switchboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Send every later request to `provider`, asking for `model`. A request
    /// already in flight finishes on the provider it started with.
    pub fn connect(&self, id: &'static str, provider: Arc<dyn LlmProvider>, model: String) {
        self.connect_thinking(id, provider, model, None);
    }

    /// `connect`, and tell the model how hard to think.
    pub fn connect_thinking(
        &self,
        id: &'static str,
        provider: Arc<dyn LlmProvider>,
        model: String,
        effort: Option<String>,
    ) {
        *self.write() = Some(Active {
            id,
            provider,
            model,
            effort,
        });
    }

    /// Back to having no provider.
    pub fn disconnect(&self) {
        *self.write() = None;
    }

    pub fn is_connected(&self) -> bool {
        self.read().is_some()
    }

    // A panic elsewhere must not make the whole chat unusable, and the value
    // is a whole `Option`, never half-updated, so a poisoned lock is safe to use.
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Option<Active>> {
        self.active.read().unwrap_or_else(PoisonError::into_inner)
    }
    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Option<Active>> {
        self.active.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lock is released before this returns, so it is never held across an
    /// await: a slow model call must not block `/connect`.
    fn target(&self) -> Result<Arc<dyn LlmProvider>, ProviderError> {
        match &*self.read() {
            Some(active) => Ok(active.provider.clone()),
            None => Err(ProviderError::Other(
                "no provider is connected. Type /connect to add one.".into(),
            )),
        }
    }
}

impl LlmProvider for Switchboard {
    fn id(&self) -> &str {
        self.read().as_ref().map_or("unconnected", |a| a.id)
    }

    fn model(&self) -> Option<String> {
        self.read().as_ref().map(|a| a.model.clone())
    }

    fn effort(&self) -> Option<String> {
        self.read().as_ref().and_then(|a| a.effort.clone())
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.read()
            .as_ref()
            .map_or_else(ProviderCapabilities::default, |a| a.provider.capabilities())
    }

    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_> {
        Box::pin(async move { self.target()?.generate(request, cancel).await })
    }

    fn generate_streaming(
        &self,
        request: ModelRequest,
        deltas: mpsc::Sender<String>,
        cancel: CancellationToken,
    ) -> GenerateFuture<'_> {
        Box::pin(async move {
            self.target()?
                .generate_streaming(request, deltas, cancel)
                .await
        })
    }
}

pub mod catalog;
pub mod credentials;
pub mod fake;
pub mod kinds;
pub mod openai_compatible;
pub mod openai_responses;
pub mod pricing;
pub mod provider;
pub mod qualify;
pub mod released;
pub mod secret_store;
pub mod selection;
pub mod switchboard;
pub mod vault;

use std::sync::Arc;

/// The adapter for a provider, by the protocol the catalog says it speaks.
/// `endpoint` is where requests, and the key, go.
pub fn connect(
    provider: &catalog::ProviderInfo,
    endpoint: &str,
    key: Option<String>,
) -> Result<Arc<dyn provider::LlmProvider>, provider::ProviderError> {
    Ok(match provider.protocol {
        catalog::Protocol::Chat => {
            Arc::new(openai_compatible::OpenAiCompatible::new(provider.id, endpoint, key)?)
        }
        catalog::Protocol::Responses => {
            Arc::new(openai_responses::OpenAiResponses::new(provider.id, endpoint, key)?)
        }
    })
}

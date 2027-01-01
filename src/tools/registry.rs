//! The tool registry. It answers "does this tool exist and what is its shape",
//! never "may the model run it" (ARCHITECTURE.md section 5).

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use super::tool::Tool;

/// A tool as described to a model, in provider-neutral form. Adapters reshape
/// it for their wire format.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Default)]
pub struct ToolRegistry {
    /// A `Vec` keeps registration order, which is what the model sees. A
    /// handful of tools does not need a hash map.
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    /// A duplicate is a startup bug: the model would be told about one tool
    /// while another runs.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), String> {
        if self.get(tool.name()).is_some() {
            return Err(format!("tool \"{}\" is already registered", tool.name()));
        }
        self.tools.push(tool);
        Ok(())
    }

    /// `None` for an unknown name. Models invent tool names, and the dispatcher
    /// turns that into a failed result they can learn from.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.iter().find(|t| t.name() == name).cloned()
    }

    pub fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name()).collect()
    }

    /// Sorted by name, so the prompt prefix is the same bytes on every request
    /// and the provider's cache can reuse it.
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.schemas_for(true)
    }

    /// Without the tools that only return pictures, for a model that cannot
    /// see. Asked for each request, since `/model` can change the model.
    pub fn schemas_for(&self, sees_images: bool) -> Vec<ToolSchema> {
        let mut schemas: Vec<ToolSchema> = self
            .tools
            .iter()
            .filter(|t| sees_images || !t.returns_pictures())
            .map(|t| ToolSchema {
                name: t.name().to_owned(),
                description: t.description().to_owned(),
                parameters: t.parameters(),
            })
            .collect();
        schemas.sort_by(|a, b| a.name.cmp(&b.name));
        schemas
    }
}

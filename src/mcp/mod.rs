//! MCP (Model Context Protocol) client. See `docs/notes/mcp.md`.
//!
//! This module speaks to a tool server. It does not know about the agent
//! loop, the registry or permissions: turning a remote tool into a `Tool`
//! that goes through validate -> permit -> execute -> record is the next slice.

pub mod client;

pub use client::{McpClient, McpError, McpTool, McpToolResult};

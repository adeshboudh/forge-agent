//! MCP (Model Context Protocol) client. See `docs/notes/mcp.md`.
//!
//! - `client`: the protocol, over one child process's stdin and stdout. Knows
//!   nothing about the agent.
//! - `config`: which servers to start (`~/.forge-agent/mcp.json`, user only).
//! - `tool`: a remote tool as a `Tool`, so it goes through the same
//!   permission boundary as every other tool.
//! - `screen`: for a browser or desktop driver, what a call would touch.
//! - `servers`: start each configured server and collect its tools.

pub mod client;
pub mod config;
pub mod screen;
pub mod servers;
pub mod tool;

pub use client::{McpClient, McpError, McpTool, McpToolResult};

//! MCP (Model Context Protocol) client. See `docs/notes/mcp.md`.
//!
//! - `client`: the protocol, over one child process's stdin and stdout. Knows
//!   nothing about the agent.
//! - `config`: which servers to start (`~/.forge-agent/mcp.json`, user only).
//! - `tool`: a remote tool as a `Tool`, so it goes through the same
//!   permission boundary as every other tool.
//! - `screen`: for a browser or desktop driver, what a call would touch.
//! - `browser`: the browser every agent has, with nothing to configure.
//! - `servers`: start each configured server and collect its tools.

mod batch;
pub mod browser;
pub mod client;
pub mod config;
pub mod risk;
pub mod screen;
pub mod servers;
pub mod tool;

pub use client::{McpClient, McpError, McpTool, McpToolResult};

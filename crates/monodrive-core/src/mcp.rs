//! `monodrive mcp`: a Model Context Protocol server on stdin and stdout.
//! `server` speaks the protocol, `session` holds what a session's tools
//! share, `contract` holds the shapes every reply shares, and each module in
//! `tools` decodes a tool's arguments, calls one service and replies. What
//! agents may rely on is in `docs/mcp.md`, and `contract/v1.json` holds it so a
//! test can tell a break from an addition.
//!
//! Only GPUI's app serves it. The Blood desktop has its own, in `app/mcp.blood`.

mod contract;
mod reading;
mod server;
mod session;
mod tools;

pub use contract::{Change, Code, Page, Profile, ToolError};
pub use reading::{Item, Listed, Part, Seen, Short, archive_at, local, local_one};
pub use server::{Server, serve_stdio};
pub use session::Session;
pub use tools::{TOOLS, Tool};

#[cfg(test)]
mod tests;

//! Conversations between the user and several AI agents: one message goes to every selected
//! agent, each can read, question and answer the others, and the user steps in at any time.
//!
//! - [`message`]: the message envelope every participant uses.
//! - [`store`]: a session on disk (append-only logs, safe with several writers).
//! - [`context`]: shared, versioned context; agents' opinions never become facts.
//! - [`prompt`]: what an agent is sent (only what it hasn't seen).
//! - [`activity`]: what an agent is doing while it works.
//! - [`adapter`]: how an agent is run (Claude Code, Codex CLI, any command, by hand).
//! - [`engine`]: who speaks when: modes, rounds, limits, cancellation, recovery.
//! - [`command`]: the `/all`, `/debate`, … command line.
//! - [`bridge`]: optional local HTTP endpoint for agents rma cannot run.
//!
//! Design and usage: docs/COLLABORATION.md.

pub mod activity;
pub mod adapter;
pub mod ask;
pub mod bridge;
pub mod command;
pub mod context;
pub mod engine;
pub mod message;
pub mod models;
pub mod privacy;
pub mod prompt;
pub mod store;

pub use engine::{Control, Engine, Event};
pub use message::{Kind, Message, USER};
pub use store::Store;

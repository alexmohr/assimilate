// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The virtual machine helper: `assimilate-agent vm-helper`, a small process
//! that runs as root and takes the snapshots an agent without root asks for.
//!
//! systemd listens on the helper's socket and starts it when the agent
//! connects; it exits once there is nothing left to do. It has no network,
//! and answers only the user it was installed for.
//!
//! What the agent may ask is deliberately little: list the domains, stage
//! them, stop. The folder and the domains come from the host's policy, which
//! the helper reads itself, so an agent that has been taken over can make it
//! back up what the host's admin listed, and nothing else. It never takes a
//! command, a path to use or a domain definition.

pub mod client;
mod host;
pub mod install;
mod lock;
mod protocol;
mod server;
mod staging;
#[cfg(test)]
pub(crate) mod tests;

pub use self::{
    host::{HelperError, HelperHost},
    lock::{SnapshotLock, VM_LOCK_FILE},
    server::{Helper, listener_from_stdin},
};

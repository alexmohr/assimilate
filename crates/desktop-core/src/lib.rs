// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Building blocks of the Assimilate desktop app that don't depend on the
//! window toolkit, so each can be tested on its own: where the app keeps its
//! files, how it keeps its secrets, and the `PostgreSQL` instance it runs.

/// One copy of the app per data folder.
pub mod instance;
/// Where the desktop app keeps its data on each platform.
pub mod paths;
/// Loopback TCP ports: a free one for the database, and the one the local
/// server says it got.
pub mod ports;
/// The embedded `PostgreSQL` instance backing the local server.
pub mod postgres;
/// Child processes the app starts, and stops in order.
pub mod process;
/// Logging in to the local server and registering the local agent.
pub mod provision;
/// The whole desktop stack, brought up and down in dependency order.
pub mod runtime;
/// Generated secrets and the OS keychain they live in.
pub mod secrets;
/// How the backups are doing, for the tray icon.
pub mod status;
/// What the tray icon's menu offers and says.
pub mod tray;

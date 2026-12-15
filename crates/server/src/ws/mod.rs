// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! WebSocket protocol handlers for agent and UI connections.

/// The encrypted channel every agent connection opens with.
pub mod channel;
/// Broadcast bus for operation completion events.
pub mod completion_bus;
/// Agent WebSocket connection handler and message routing.
pub mod handler;
/// Archive sync that follows every finished backup run.
pub mod post_backup_sync;
/// What an agent connection may cost before it has authenticated.
pub mod pre_auth;
/// Agent connection registry and message dispatch.
pub mod registry;
/// SSH agent forwarding relay over WebSocket.
pub mod ssh_relay;
/// Settling a backup that ends without a completion report.
pub mod stopped_backup;
/// Which live UI events one signed-in user may receive.
pub mod ui_audience;
/// Broadcast channel for UI-facing real-time events.
pub mod ui_broadcast;
/// WebSocket upgrade handler for UI client connections.
pub mod ui_handler;
/// Which web origins may open the UI WebSocket.
pub mod ui_origin;

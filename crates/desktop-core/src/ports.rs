// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::Path,
    time::Duration,
};

/// How often to look for the address a starting server announces.
const ANNOUNCE_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Asks the OS for a TCP port on 127.0.0.1 that is free right now.
///
/// The listener is dropped before returning, so another process could take
/// the port in between. That is safe only for a program that then fails to start
/// and takes the app's start down with it, as `PostgreSQL` does; the server
/// picks its own port instead, see [`announced_port`].
///
/// # Errors
///
/// Fails if no loopback port can be bound.
pub fn free_loopback_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

/// Waits for a server to write the address it listens on to `file`, and
/// returns its port. The server writes it once the port is its own, so no other
/// program can be answering there while that server runs.
///
/// Waits forever for a server that never does: bound it with a timeout and the
/// server's exit.
///
/// # Errors
///
/// Fails if the file can't be read or holds no address.
pub async fn announced_port(file: &Path) -> std::io::Result<u16> {
    loop {
        match tokio::fs::read_to_string(file).await {
            Ok(addr) => {
                let addr = addr.parse::<SocketAddr>();
                return addr
                    .map(|addr| addr.port())
                    .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                tokio::time::sleep(ANNOUNCE_POLL_INTERVAL).await;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waits_for_the_server_to_announce_its_port() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.addr");
        let announce = async {
            tokio::time::sleep(ANNOUNCE_POLL_INTERVAL * 3).await;
            let partial = dir.path().join("partial");
            tokio::fs::write(&partial, "127.0.0.1:4321").await.unwrap();
            tokio::fs::rename(&partial, &file).await.unwrap();
        };

        let (port, ()) = tokio::join!(announced_port(&file), announce);

        assert_eq!(port.unwrap(), 4321);
    }

    #[tokio::test]
    async fn a_file_without_an_address_or_that_cannot_be_read_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.addr");
        tokio::fs::write(&file, "4321").await.unwrap();

        let garbage = announced_port(&file).await;
        let directory = announced_port(dir.path()).await;

        assert_eq!(garbage.unwrap_err().kind(), ErrorKind::InvalidData);
        assert!(directory.is_err());
    }

    #[test]
    fn returns_a_bindable_non_zero_port() {
        let port = free_loopback_port().unwrap();
        assert_ne!(port, 0);
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    }
}

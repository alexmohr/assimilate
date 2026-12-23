// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{ffi::OsString, net::SocketAddr, path::Path};

use tokio::net::TcpListener;

/// Names a file the server writes the address it listens on to. A program that
/// starts the server on port 0 learns the port from it, which nothing but this
/// server can be listening on.
pub const ADDR_FILE_VAR: &str = "ASSIMILATE_LISTEN_ADDR_FILE";

/// Binds `addr` and returns the listener with the address it got, which
/// differs from `addr` when that asks for port 0. With `addr_file` set, the
/// address is also written there, only once the port is taken.
///
/// # Errors
///
/// Fails if the address can't be bound or the file can't be written.
pub async fn bind(
    addr: SocketAddr,
    addr_file: Option<OsString>,
) -> std::io::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    if let Some(file) = addr_file {
        announce(addr, Path::new(&file)).await?;
    }
    Ok((listener, addr))
}

/// Writes beside `file` and renames, so that a reader never sees part of an
/// address: a port cut short is still a port.
async fn announce(addr: SocketAddr, file: &Path) -> std::io::Result<()> {
    let mut partial = file.as_os_str().to_owned();
    partial.push(".partial");
    tokio::fs::write(&partial, addr.to_string()).await?;
    tokio::fs::rename(&partial, file).await
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const ANY_PORT: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    #[tokio::test]
    async fn the_address_it_got_is_returned_and_written_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.addr");
        tokio::fs::write(&file, "127.0.0.1:1").await.unwrap();

        let (listener, addr) = bind(ANY_PORT, Some(file.clone().into())).await.unwrap();

        assert_ne!(addr.port(), 0);
        assert_eq!(listener.local_addr().unwrap(), addr);
        let written = tokio::fs::read_to_string(&file).await.unwrap();
        assert_eq!(written, addr.to_string());
        let partial = dir.path().join("server.addr.partial");
        assert!(!tokio::fs::try_exists(partial).await.unwrap());
    }

    #[tokio::test]
    async fn a_port_taken_by_someone_else_is_never_announced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.addr");
        let (_squatter, taken) = bind(ANY_PORT, None).await.unwrap();

        let refused = bind(taken, Some(file.clone().into())).await;

        assert_eq!(
            refused.map_err(|e| e.kind()).unwrap_err(),
            std::io::ErrorKind::AddrInUse
        );
        assert!(!tokio::fs::try_exists(&file).await.unwrap());
    }

    #[tokio::test]
    async fn an_address_file_that_cannot_be_written_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("missing").join("server.addr");

        assert!(bind(ANY_PORT, Some(file.into())).await.is_err());
    }
}

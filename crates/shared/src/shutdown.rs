// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The signals that ask the server or the agent to stop.

use std::fmt;

#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};
#[cfg(windows)]
use tokio::signal::windows::{CtrlC, ctrl_c};

/// A signal that asks the process to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownSignal {
    /// Ctrl+C, or SIGINT.
    Interrupt,
    /// SIGTERM, which only Unix has.
    Terminate,
}

impl fmt::Display for ShutdownSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Interrupt => "Ctrl+C",
            Self::Terminate => "SIGTERM",
        })
    }
}

/// The handlers for Ctrl+C and, on Unix, SIGTERM.
///
/// Until a handler is installed, either signal ends the process on the spot,
/// without a graceful shutdown. So install them before starting anything that
/// needs one; a signal that arrives before [`Self::received`] is waited for is
/// kept.
#[derive(Debug)]
pub struct ShutdownSignals {
    #[cfg(unix)]
    interrupt: Signal,
    #[cfg(unix)]
    terminate: Signal,
    #[cfg(windows)]
    ctrl_c: CtrlC,
}

impl ShutdownSignals {
    /// # Errors
    ///
    /// Returns the system's error if it refuses a handler.
    #[cfg(unix)]
    pub fn install() -> std::io::Result<Self> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// # Errors
    ///
    /// Returns the system's error if it refuses a handler.
    #[cfg(windows)]
    pub fn install() -> std::io::Result<Self> {
        Ok(Self { ctrl_c: ctrl_c()? })
    }

    /// Waits for the first signal since [`Self::install`].
    #[cfg(unix)]
    pub async fn received(mut self) -> ShutdownSignal {
        tokio::select! {
            _ = self.interrupt.recv() => ShutdownSignal::Interrupt,
            _ = self.terminate.recv() => ShutdownSignal::Terminate,
        }
    }

    /// Waits for the first signal since [`Self::install`].
    #[cfg(windows)]
    pub async fn received(mut self) -> ShutdownSignal {
        self.ctrl_c.recv().await;
        ShutdownSignal::Interrupt
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::time::Duration;

    use tokio::process::Command;

    use super::*;

    /// Sends `name` to this process, which has a handler for it by now.
    async fn send_to_self(name: &str) {
        let sent = Command::new("sh")
            .args(["-c", &format!("kill -{name} {}", std::process::id())])
            .status()
            .await
            .unwrap();
        assert!(sent.success(), "{sent:?}");
    }

    /// One test for both, because each signal reaches every handler in the process.
    #[tokio::test]
    async fn a_signal_from_before_the_wait_is_not_lost() {
        for (name, expected, shown) in [
            ("TERM", ShutdownSignal::Terminate, "SIGTERM"),
            ("INT", ShutdownSignal::Interrupt, "Ctrl+C"),
        ] {
            let signals = ShutdownSignals::install().unwrap();
            send_to_self(name).await;
            let signal = tokio::time::timeout(Duration::from_secs(10), signals.received())
                .await
                .unwrap();
            assert_eq!(signal, expected);
            assert_eq!(signal.to_string(), shown);
        }
    }
}

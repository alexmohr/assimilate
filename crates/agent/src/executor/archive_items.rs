// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Going through what an archive holds, one item at a time.

use serde::de::DeserializeOwned;
use shared::borg::CommandLine;
use tokio::io::{AsyncBufReadExt as _, BufReader};

use crate::{
    borg::{Borg, StreamingBorg},
    database::read_tail,
};

/// The items of an archive that `patterns` select, or all of them if there
/// are none, as `borg list` names them.
pub(super) struct Items<'a> {
    pub(super) archive_name: &'a str,
    pub(super) patterns: &'a [String],
    /// The keys borg fills in, as its `--format` takes them.
    pub(super) format: &'a str,
}

impl Items<'_> {
    /// Hands each item to `on_item`, whose first error ends it at once. An
    /// archive can hold millions of files, so the list itself is never kept.
    pub(super) async fn for_each<T: DeserializeOwned>(
        &self,
        borg: &Borg,
        env: &[(String, String)],
        mut on_item: impl FnMut(T) -> Result<(), String>,
    ) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("failed to list the archive: {e}");
        let line = CommandLine::of(env).map_err(failed)?;
        let archive = line.archive("", self.archive_name);
        let flags = [
            "list",
            "--log-json",
            "--json-lines",
            "--format",
            self.format,
            &archive,
        ];
        let args = line.args(Borg::args_with_positional(&flags, self.patterns));
        let StreamingBorg {
            mut child,
            stdout,
            stderr,
        } = borg.spawn(&args, env).map_err(failed)?;
        let reading = async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(line) = lines.next_line().await.map_err(failed)? {
                on_item(serde_json::from_str(&line).map_err(|e| failed(e.into()))?)?;
            }
            Ok::<(), String>(())
        };
        // An error ends this at once, and dropping the child stops borg, which
        // may have hours of listing left.
        let said = async { Ok(read_tail(stderr).await) };
        let ((), said) = tokio::try_join!(reading, said)?;
        match child.wait().await.map_err(failed)?.code() {
            Some(0 | 1) => Ok(()),
            code => {
                let code = code.unwrap_or(-1);
                Err(format!("borg list failed (exit {code}): {}", said.trim()))
            }
        }
    }
}

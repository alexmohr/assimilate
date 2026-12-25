// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keys in RFC 4716 format inside an `authorized_keys` file.
//!
//! A Hetzner Storage Box reads this format for its SFTP service on port 22,
//! out of the same file that holds the OpenSSH lines. The format has no
//! options, so a key written this way cannot carry a forced command: next to
//! a restricted OpenSSH line it is a way around the restriction.

use std::{ops::RangeInclusive, str::FromStr};

use ssh_key::PublicKey;

/// The lines a key in RFC 4716 format sits between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Begin,
    End,
}

impl FromStr for Marker {
    type Err = ();

    fn from_str(line: &str) -> Result<Self, ()> {
        match line.trim() {
            "---- BEGIN SSH2 PUBLIC KEY ----" => Ok(Self::Begin),
            "---- END SSH2 PUBLIC KEY ----" => Ok(Self::End),
            _ => Err(()),
        }
    }
}

/// The base64 text between the markers: `body` without its headers, which
/// hold a colon and go on in the next line after a backslash.
fn key_text(body: &[&str]) -> String {
    let mut continued = false;
    body.iter()
        .filter(|line| {
            let header = continued || line.contains(':');
            continued = header && line.trim_end().ends_with('\\');
            !header
        })
        .map(|line| line.trim())
        .collect()
}

/// The lines of every block that holds `key`, markers included.
fn blocks_of(lines: &[&str], key: &PublicKey) -> Vec<RangeInclusive<usize>> {
    let openssh = key.to_openssh().unwrap_or_default();
    let Some(wanted) = openssh.split_whitespace().nth(1) else {
        return Vec::new();
    };
    let markers: Vec<(usize, Marker)> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| Some((index, line.parse().ok()?)))
        .collect();
    markers
        .iter()
        .zip(markers.iter().skip(1))
        .filter(|((_, first), (_, second))| *first == Marker::Begin && *second == Marker::End)
        .map(|((begin, _), (end, _))| *begin..=*end)
        .filter(|block| {
            lines
                .get(block.start().saturating_add(1)..*block.end())
                .is_some_and(|body| key_text(body) == wanted)
        })
        .collect()
}

/// Whether the file holds `key` in RFC 4716 format.
pub(super) fn holds(text: &str, key: &PublicKey) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    !blocks_of(&lines, key).is_empty()
}

/// The file's lines without the blocks that hold `key`.
pub(super) fn lines_without<'a>(text: &'a str, key: &PublicKey) -> Vec<&'a str> {
    let lines: Vec<&str> = text.lines().collect();
    let blocks = blocks_of(&lines, key);
    lines
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !blocks.iter().any(|block| block.contains(index)))
        .map(|(_, line)| line)
        .collect()
}

/// `key` as `ssh-keygen -e` writes it.
#[cfg(test)]
pub(super) fn block(key: &PublicKey) -> String {
    let openssh = key.to_openssh().unwrap();
    let base64 = openssh.split_whitespace().nth(1).unwrap();
    let (first, rest) = base64.split_at(base64.len().min(70));
    format!(
        "---- BEGIN SSH2 PUBLIC KEY ----\nComment: \"256-bit ED25519, \\\nconverted by \
         root\"\n{first}\n{rest}\n---- END SSH2 PUBLIC KEY ----\n"
    )
}

#[cfg(test)]
mod tests {
    use rand::{rand_core::UnwrapErr, rngs::SysRng};
    use ssh_key::{Algorithm, PrivateKey};

    use super::*;

    fn key() -> PublicKey {
        PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone()
    }

    #[test]
    fn a_key_is_found_and_taken_out_without_touching_the_rest() {
        let (ours, alice) = (key(), key());
        let text = format!("# mine\n{}{}# end\n", block(&alice), block(&ours));

        assert!(holds(&text, &ours));
        assert_eq!(
            lines_without(&text, &ours).join("\n"),
            format!("# mine\n{}# end", block(&alice))
        );
    }

    #[test]
    fn an_openssh_line_is_not_a_block() {
        let ours = key();
        let text = ours.to_openssh().unwrap();
        assert!(!holds(&text, &ours));
        assert_eq!(lines_without(&text, &ours), [text.as_str()]);
    }

    #[test]
    fn a_block_that_never_ends_does_not_reach_into_the_next() {
        let (ours, alice) = (key(), key());
        let text = format!(
            "---- BEGIN SSH2 PUBLIC KEY ----\n{}{}",
            block(&ours),
            block(&alice).replace("---- END SSH2 PUBLIC KEY ----\n", "")
        );
        assert!(holds(&text, &ours));
        assert!(!holds(&text, &alice));
        assert_eq!(
            lines_without(&text, &ours).first(),
            Some(&"---- BEGIN SSH2 PUBLIC KEY ----")
        );
    }
}

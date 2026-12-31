// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What makes a build acceptable: a minisign signature from the release key
//! whose trusted comment says which build it is, for this platform, and
//! newer than the build running now.
//!
//! The trusted comment is covered by the signature, so it cannot be changed
//! without the release key: `assimilate-agent version=<version>
//! target=<os>-<arch>`, optionally followed by ` commit=<count>`.

use std::{cmp::Ordering, fmt, str::FromStr};

use minisign_verify::{PublicKey, Signature};

/// The first word of every release signature's trusted comment.
const COMMENT_PREFIX: &str = "assimilate-agent";

/// The longest version or target a trusted comment may carry.
const MAX_FIELD_LEN: usize = 64;

/// The key builds are signed with.
#[derive(Debug, Clone)]
pub struct ReleaseKey {
    key: PublicKey,
    fingerprint: String,
}

/// Why a release key could not be read.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("not a minisign public key: {0}")]
    Invalid(minisign_verify::Error),
    #[error("a minisign public key file has a comment line and a key line")]
    #[cfg(any(unix, test))]
    MissingKeyLine,
}

impl ReleaseKey {
    /// The key from its base64 form, the second line of a minisign `.pub`
    /// file.
    pub fn from_base64(line: &str) -> Result<Self, KeyError> {
        let line = line.trim();
        let key = PublicKey::from_base64(line).map_err(KeyError::Invalid)?;
        // The base64 form starts with the algorithm and the key id, the way
        // `minisign` prints a public key, so its head is a fingerprint an
        // admin can compare by eye.
        let fingerprint = line.chars().take(14).collect();
        Ok(Self { key, fingerprint })
    }

    /// The key from a minisign `.pub` file: an untrusted comment line, then
    /// the key.
    #[cfg(any(unix, test))]
    pub fn from_pub_file(text: &str) -> Result<Self, KeyError> {
        let line = text.lines().nth(1).ok_or(KeyError::MissingKeyLine)?;
        Self::from_base64(line)
    }

    /// The key built into this agent, if its build had one.
    pub fn built_in() -> Option<Result<Self, KeyError>> {
        option_env!("ASSIMILATE_RELEASE_PUBLIC_KEY")
            .filter(|key| !key.trim().is_empty())
            .map(Self::from_base64)
    }

    /// A short fingerprint of the key, for the UI.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

/// The platform a build is for, as `<os>-<arch>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target(String);

impl Target {
    /// The platform this agent runs on.
    pub fn current() -> Self {
        Self(format!(
            "{}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which build a binary is: the running one, or the one a signature names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildIdentity {
    /// The release version, without a `+sha` suffix.
    pub version: String,
    pub target: Target,
    /// The commit count of the build, when it recorded one.
    pub commit: Option<u32>,
}

impl BuildIdentity {
    /// This binary.
    pub fn running() -> Self {
        Self {
            version: base_version(env!("APP_VERSION")).to_owned(),
            target: Target::current(),
            commit: env!("GIT_COMMIT_COUNT")
                .parse::<u32>()
                .ok()
                .filter(|&n| n > 0),
        }
    }

    /// Whether this build replaces `running`: a later commit when both
    /// recorded one, else a later version. Two versions that cannot be
    /// ordered never count as newer, so a host never takes a build it
    /// cannot tell is not a downgrade.
    pub fn is_newer_than(&self, running: &Self) -> bool {
        match (self.commit, running.commit) {
            (Some(signed), Some(own)) => signed > own,
            (Some(_) | None, None) | (None, Some(_)) => matches!(
                compare_versions(&self.version, &running.version),
                Some(Ordering::Greater)
            ),
        }
    }
}

/// Orders two release versions, dot-separated numbers with an optional
/// `-<pre-release>` after them, a pre-release coming before its release.
/// `None` when either is not such a version, or when both are different
/// pre-releases of one release, whose order is not known.
fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a_release, a_pre) = split_release(a)?;
    let (b_release, b_pre) = split_release(b)?;
    match (a_release.cmp(&b_release), a_pre, b_pre) {
        (Ordering::Equal, None, None) => Some(Ordering::Equal),
        (Ordering::Equal, None, Some(_)) => Some(Ordering::Greater),
        (Ordering::Equal, Some(_), None) => Some(Ordering::Less),
        (Ordering::Equal, Some(a_pre), Some(b_pre)) => (a_pre == b_pre).then_some(Ordering::Equal),
        (order, _, _) => Some(order),
    }
}

/// The numbers of a release version and its pre-release, if it has one.
fn split_release(version: &str) -> Option<(Vec<u64>, Option<&str>)> {
    let (release, pre) = version
        .split_once('-')
        .map_or((version, None), |(release, pre)| (release, Some(pre)));
    let numbers = release
        .split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    Some((numbers, pre))
}

/// A version without its `+<sha>` build suffix.
pub fn base_version(version: &str) -> &str {
    version.split_once('+').map_or(version, |(base, _)| base)
}

/// Why a trusted comment does not name a build.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the signature's trusted comment does not name an agent build (expected `{COMMENT_PREFIX} \
     version=<version> target=<os>-<arch> [commit=<count>]`)"
)]
pub struct NotABuild;

fn field<'a>(word: Option<&'a str>, key: &str) -> Result<&'a str, NotABuild> {
    let value = word.and_then(|w| w.strip_prefix(key)).ok_or(NotABuild)?;
    let valid = !value.is_empty()
        && value.len() <= MAX_FIELD_LEN
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    valid.then_some(value).ok_or(NotABuild)
}

impl FromStr for BuildIdentity {
    type Err = NotABuild;

    fn from_str(comment: &str) -> Result<Self, Self::Err> {
        let mut words = comment.split(' ');
        if words.next() != Some(COMMENT_PREFIX) {
            return Err(NotABuild);
        }
        let version = field(words.next(), "version=")?;
        let target = field(words.next(), "target=")?;
        let commit = words
            .next()
            .map(|word| {
                field(Some(word), "commit=")?
                    .parse::<u32>()
                    .map_err(|_| NotABuild)
            })
            .transpose()?;
        if words.next().is_some() {
            return Err(NotABuild);
        }
        Ok(Self {
            version: version.to_owned(),
            target: Target(target.to_owned()),
            commit,
        })
    }
}

/// Why a build is refused.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error("the signature is not text")]
    SignatureNotText,
    #[error("the signature is malformed: {0}")]
    Malformed(minisign_verify::Error),
    #[error("the build does not carry a valid signature from the release key: {0}")]
    BadSignature(minisign_verify::Error),
    #[error(transparent)]
    NotABuild(#[from] NotABuild),
    #[error("the build is for {signed}, but this agent runs on {own}")]
    WrongTarget { signed: Target, own: Target },
    #[error("the build is {signed}, not newer than the running {own}")]
    NotNewer { signed: String, own: String },
    #[error("the build is {signed}, but version {requested} was requested")]
    NotRequested { signed: String, requested: String },
}

/// The build `signature` vouches for, if it is a valid signature of `build`
/// by `key`. Says nothing about whether the build should be installed.
pub fn verify(key: &ReleaseKey, build: &[u8], signature: &[u8]) -> Result<BuildIdentity, Refusal> {
    let text = std::str::from_utf8(signature).map_err(|_| Refusal::SignatureNotText)?;
    let signature = Signature::decode(text).map_err(Refusal::Malformed)?;
    key.key
        .verify(build, &signature, false)
        .map_err(Refusal::BadSignature)?;
    Ok(signature.trusted_comment().parse()?)
}

/// Whether the build `signed` names may replace `running`, and is the
/// version the server asked for, when it asked for one.
pub fn accept(
    signed: &BuildIdentity,
    running: &BuildIdentity,
    requested: Option<&str>,
) -> Result<(), Refusal> {
    if signed.target != running.target {
        return Err(Refusal::WrongTarget {
            signed: signed.target.clone(),
            own: running.target.clone(),
        });
    }
    if let Some(requested) = requested
        && base_version(requested) != base_version(&signed.version)
    {
        return Err(Refusal::NotRequested {
            signed: signed.version.clone(),
            requested: requested.to_owned(),
        });
    }
    if !signed.is_newer_than(running) {
        return Err(Refusal::NotNewer {
            signed: describe(signed),
            own: describe(running),
        });
    }
    Ok(())
}

fn describe(build: &BuildIdentity) -> String {
    build.commit.map_or_else(
        || build.version.clone(),
        |commit| format!("{} (commit {commit})", build.version),
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub const BUILD: &[u8] = include_bytes!("testdata/agent.bin");
    pub const PUBLIC_KEY: &str = include_str!("testdata/release.pub");
    pub const X86_64: &str = include_str!("testdata/x86_64-commit.minisig");
    const AARCH64: &str = include_str!("testdata/aarch64-commit.minisig");
    const NO_COMMIT: &str = include_str!("testdata/x86_64-no-commit.minisig");
    const LEGACY: &str = include_str!("testdata/legacy.minisig");
    const OTHER_KEY: &str = include_str!("testdata/other-key.minisig");
    const NOT_A_BUILD: &str = include_str!("testdata/bad-comment.minisig");

    pub fn key() -> ReleaseKey {
        ReleaseKey::from_pub_file(PUBLIC_KEY).unwrap()
    }

    /// A Windows package of three small files, signed with a key of its own.
    pub const PACKAGE: &[u8] = include_bytes!("testdata/windows.zip");
    pub const PACKAGE_SIGNATURE: &[u8] = include_bytes!("testdata/windows.minisig");
    const PACKAGE_KEY: &str = include_str!("testdata/windows.pub");

    pub fn package_key() -> ReleaseKey {
        ReleaseKey::from_pub_file(PACKAGE_KEY).unwrap()
    }

    /// A running build [`PACKAGE`] is newer than.
    pub fn older_windows() -> BuildIdentity {
        BuildIdentity {
            target: Target("windows-x86_64".to_owned()),
            ..older_x86_64()
        }
    }

    /// A running build the signed test vectors are newer than.
    pub fn older_x86_64() -> BuildIdentity {
        BuildIdentity {
            version: "0.9.3".to_owned(),
            target: Target("linux-x86_64".to_owned()),
            commit: Some(1200),
        }
    }

    #[test]
    fn a_trusted_comment_names_the_build() {
        let build: BuildIdentity = "assimilate-agent version=0.9.4 target=linux-x86_64 commit=1234"
            .parse()
            .unwrap();
        assert_eq!(build.version, "0.9.4");
        assert_eq!(build.target, Target("linux-x86_64".to_owned()));
        assert_eq!(build.commit, Some(1234));

        let build: BuildIdentity = "assimilate-agent version=1.0.0 target=linux-aarch64"
            .parse()
            .unwrap();
        assert_eq!(build.commit, None);
    }

    #[test]
    fn anything_else_is_not_a_build() {
        for comment in [
            "",
            "timestamp:1700000000\tfile:agent",
            "assimilate-agent",
            "assimilate-server version=0.9.4 target=linux-x86_64",
            "assimilate-agent target=linux-x86_64 version=0.9.4",
            "assimilate-agent version= target=linux-x86_64",
            "assimilate-agent version=0.9.4 target=linux-x86_64 commit=many",
            "assimilate-agent version=0.9.4 target=linux-x86_64 commit=1 extra",
            "assimilate-agent version=0.9.4  target=linux-x86_64",
            "assimilate-agent version=0.9.4/../x target=linux-x86_64",
        ] {
            assert_eq!(
                comment.parse::<BuildIdentity>(),
                Err(NotABuild),
                "{comment}"
            );
        }
    }

    #[test]
    fn newer_means_a_later_commit_when_both_have_one() {
        let running = older_x86_64();
        let build = |version: &str, commit| BuildIdentity {
            version: version.to_owned(),
            commit,
            ..older_x86_64()
        };

        assert!(build("0.9.4", Some(1201)).is_newer_than(&running));
        assert!(!build("0.9.4", Some(1200)).is_newer_than(&running));
        assert!(!build("1.0.0", Some(1100)).is_newer_than(&running));
        assert!(build("0.9.4", None).is_newer_than(&running));
        assert!(!build("0.9.3", None).is_newer_than(&running));
        let unrecorded = BuildIdentity {
            commit: None,
            ..older_x86_64()
        };
        assert!(build("0.9.4", Some(1)).is_newer_than(&unrecorded));
        assert!(!build("0.9.3", Some(1)).is_newer_than(&unrecorded));
    }

    /// Without commit counts to go by, only a later version is newer: a
    /// different but older one is a downgrade, and one whose order is not
    /// known is refused as if it were.
    #[test]
    fn without_commit_counts_only_a_later_version_is_newer() {
        let running = BuildIdentity {
            commit: None,
            ..older_x86_64()
        };
        let build = |version: &str| BuildIdentity {
            version: version.to_owned(),
            ..running.clone()
        };

        assert!(build("0.10.0").is_newer_than(&running));
        assert!(build("1.0.0").is_newer_than(&running));
        assert!(!build("0.9.2").is_newer_than(&running));
        assert!(!build("0.9.3-rc.1").is_newer_than(&running));
        assert!(!build("nightly").is_newer_than(&running));
        assert!(!build("0.9.x").is_newer_than(&running));
    }

    #[test]
    fn versions_order_by_their_numbers_then_by_pre_release() {
        assert_eq!(compare_versions("0.10.0", "0.9.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("0.9.3", "0.9.3"), Some(Ordering::Equal));
        assert_eq!(
            compare_versions("1.0.0", "1.0.0-rc.1"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_versions("1.0.0-rc.1", "1.0.0"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_versions("1.0.0-rc.1", "1.0.0-rc.1"),
            Some(Ordering::Equal)
        );
        assert_eq!(compare_versions("1.0.0-rc.2", "1.0.0-rc.1"), None);
        assert_eq!(
            compare_versions("1.0.1-rc.1", "1.0.0"),
            Some(Ordering::Greater)
        );
        assert_eq!(compare_versions("v1.0.0", "1.0.0"), None);
        assert_eq!(compare_versions("1.0.0", "1..0"), None);
    }

    #[test]
    fn a_build_suffix_is_not_part_of_the_version() {
        assert_eq!(base_version("0.9.4+abc1234"), "0.9.4");
        assert_eq!(base_version("0.9.4"), "0.9.4");
    }

    #[test]
    fn a_valid_signature_names_its_build() {
        let build = verify(&key(), BUILD, X86_64.as_bytes()).unwrap();

        assert_eq!(
            build,
            BuildIdentity {
                version: "0.9.4".to_owned(),
                target: Target("linux-x86_64".to_owned()),
                commit: Some(1234),
            }
        );
        assert!(accept(&build, &older_x86_64(), Some("0.9.4+abc1234")).is_ok());
        assert!(accept(&build, &older_x86_64(), None).is_ok());
        let no_commit = verify(&key(), BUILD, NO_COMMIT.as_bytes()).unwrap();
        assert_eq!(no_commit.commit, None);
    }

    #[test]
    fn a_changed_build_is_refused() {
        let mut tampered = BUILD.to_vec();
        tampered.push(0);

        assert!(matches!(
            verify(&key(), &tampered, X86_64.as_bytes()),
            Err(Refusal::BadSignature(_))
        ));
    }

    #[test]
    fn a_changed_trusted_comment_is_refused() {
        let forged = X86_64.replace("version=0.9.4", "version=9.9.9");

        assert!(matches!(
            verify(&key(), BUILD, forged.as_bytes()),
            Err(Refusal::BadSignature(_))
        ));
    }

    #[test]
    fn a_signature_by_another_key_is_refused() {
        assert!(matches!(
            verify(&key(), BUILD, OTHER_KEY.as_bytes()),
            Err(Refusal::BadSignature(_))
        ));
    }

    #[test]
    fn a_legacy_signature_is_refused() {
        assert!(matches!(
            verify(&key(), BUILD, LEGACY.as_bytes()),
            Err(Refusal::BadSignature(_))
        ));
    }

    #[test]
    fn a_signed_comment_that_names_no_build_is_refused() {
        assert!(matches!(
            verify(&key(), BUILD, NOT_A_BUILD.as_bytes()),
            Err(Refusal::NotABuild(_))
        ));
        assert!(matches!(
            verify(&key(), BUILD, b"garbage"),
            Err(Refusal::Malformed(_))
        ));
    }

    #[test]
    fn a_build_for_another_platform_is_refused() {
        let build = verify(&key(), BUILD, AARCH64.as_bytes()).unwrap();

        assert!(matches!(
            accept(&build, &older_x86_64(), None),
            Err(Refusal::WrongTarget { .. })
        ));
    }

    #[test]
    fn an_older_or_unrequested_build_is_refused() {
        let build = verify(&key(), BUILD, X86_64.as_bytes()).unwrap();
        let newer = BuildIdentity {
            commit: Some(2000),
            ..older_x86_64()
        };

        assert!(matches!(
            accept(&build, &newer, None),
            Err(Refusal::NotNewer { .. })
        ));
        assert!(matches!(
            accept(&build, &older_x86_64(), Some("0.9.5")),
            Err(Refusal::NotRequested { .. })
        ));
    }

    #[test]
    fn the_key_fingerprint_is_the_head_of_the_key() {
        assert_eq!(key().fingerprint(), "RWSWjkosadSOin");
        assert!(ReleaseKey::from_base64("not a key").is_err());
        assert!(matches!(
            ReleaseKey::from_pub_file("untrusted comment: only"),
            Err(KeyError::MissingKeyLine)
        ));
    }

    #[test]
    fn the_running_build_is_this_platform_and_version() {
        let running = BuildIdentity::running();

        assert_eq!(running.target, Target::current());
        assert_eq!(
            running.target.to_string(),
            format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
        );
        assert_eq!(running.version, base_version(env!("APP_VERSION")));
        assert!(!running.version.contains('+'));
    }

    #[test]
    fn a_refusal_names_both_builds() {
        let aarch64 = verify(&key(), BUILD, AARCH64.as_bytes()).unwrap();
        let wrong = accept(&aarch64, &older_x86_64(), None).unwrap_err();
        assert_eq!(
            wrong.to_string(),
            "the build is for linux-aarch64, but this agent runs on linux-x86_64"
        );

        let unrecorded = verify(&key(), BUILD, NO_COMMIT.as_bytes()).unwrap();
        let running = BuildIdentity {
            version: unrecorded.version.clone(),
            commit: None,
            ..older_x86_64()
        };
        let not_newer = accept(&unrecorded, &running, None).unwrap_err();
        assert_eq!(
            not_newer.to_string(),
            "the build is 0.9.4, not newer than the running 0.9.4"
        );
    }
}

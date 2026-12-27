// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Copies from a stand-in repository host to an S3 server in memory.

mod fake_s3;
pub(super) mod runs;

use std::{collections::BTreeMap, net::SocketAddr, time::Duration};

use axum::body::Bytes;
use object_store::{ObjectStoreExt as _, path::Path};
use sha2::{Digest as _, Sha256};

use self::fake_s3::FakeS3;
use super::{
    bucket::{CopyRecord, CopyState, Progress},
    copy::copy,
    *,
};
use crate::ssh::append_only_tests::{Fixture, HostOptions};

const REPO: &str = "/srv/borg/web";
const FOLDER: &str = "borg/web/";
const ID: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";

const QUICK: LockWait = LockWait {
    look_every: Duration::from_millis(5),
    looks: 3,
};

const NO_RETRY: RetryConfig = RetryConfig {
    backoff: object_store::BackoffConfig {
        init_backoff: Duration::from_millis(1),
        max_backoff: Duration::from_millis(1),
        base: 2.0,
    },
    max_retries: 0,
    retry_timeout: Duration::from_secs(1),
};

fn config(id: &str) -> Vec<u8> {
    format!("[repository]\nversion = 1\nsegments_per_dir = 1000\nid = {id}\n").into_bytes()
}

/// A repository host with one repository, and what it should hold.
struct Repo {
    host: Fixture,
    files: BTreeMap<String, Vec<u8>>,
}

impl Repo {
    /// A repository after transaction 3, with a lock's leftovers and a file
    /// of someone else's in its directory.
    async fn start() -> Self {
        let mut repo = Self {
            host: Fixture::start(HostOptions::default()).await,
            files: BTreeMap::new(),
        };
        repo.put("config", config(ID), 1);
        repo.put("README", b"This is a Borg Backup repository.".to_vec(), 1);
        repo.put("nonce", b"0000000000000010".to_vec(), 3);
        for segment in 0..4 {
            repo.put(&format!("data/0/{segment}"), vec![b's'; 1000], segment);
        }
        repo.commit(3);
        repo.host
            .put(&format!("{REPO}/lock.roster"), b"{}".to_vec(), 3);
        repo.host
            .put(&format!("{REPO}/data/lost+found/1"), b"x".to_vec(), 3);
        repo
    }

    fn put(&mut self, path: &str, bytes: Vec<u8>, mtime: u32) {
        self.host
            .put(&format!("{REPO}/{path}"), bytes.clone(), mtime);
        self.files.insert(path.to_owned(), bytes);
    }

    fn remove(&mut self, path: &str) {
        self.host.remove(&format!("{REPO}/{path}"));
        self.files.remove(path);
    }

    /// The index files of `transaction` in place of all others.
    fn commit(&mut self, transaction: u32) {
        let files: Vec<String> = self.files.keys().cloned().collect();
        for kind in ["index", "hints", "integrity"] {
            for old in files.iter().filter(|f| f.starts_with(kind)) {
                self.remove(old);
            }
            let name = format!("{kind}.{transaction}");
            self.put(&name, name.clone().into_bytes(), transaction);
        }
    }

    /// Another backup: a new segment, index and nonce.
    fn back_up(&mut self, transaction: u32) {
        self.put(
            &format!("data/0/{transaction}"),
            vec![b'n'; 500],
            transaction,
        );
        self.put(
            "nonce",
            format!("{transaction:016}").into_bytes(),
            transaction,
        );
        self.commit(transaction);
    }

    fn at<'a>(&self, repo_path: &'a str) -> SourceHost<'a> {
        SourceHost {
            host: "127.0.0.1",
            port: self.host.port,
            user: "borg",
            host_key: None,
            repo_path,
        }
    }

    async fn copy_to(&self, bucket: &Bucket, lost_data: LostData) -> Result<Copied, CopyError> {
        self.host
            .scoped(async {
                let source = Source::open(self.at(REPO)).await?;
                copy(&source, bucket, lost_data, QUICK).await
            })
            .await
    }

    async fn copy(&self, s3: &FakeS3) -> Result<Copied, CopyError> {
        self.copy_to(&bucket(s3), LostData::Refuse).await
    }

    /// Checks that the bucket has a complete copy of exactly this repository.
    fn assert_copied(&self, s3: &FakeS3) {
        let record = record(s3);
        assert_eq!(record.state, CopyState::Complete);
        assert_eq!(restored(&s3.objects()), self.files);
        let sums: BTreeMap<String, String> = record
            .files
            .into_iter()
            .map(|(file, copied)| (file.to_string(), copied.sha256))
            .collect();
        let expected = self
            .files
            .iter()
            .map(|(path, bytes)| (path.clone(), hex::encode(Sha256::digest(bytes))))
            .collect();
        assert_eq!(sums, expected);
    }
}

fn target(url: &reqwest::Url, addrs: &[SocketAddr], prefix: &str) -> Bucket {
    Bucket::new(
        &S3Settings {
            endpoint: url,
            addrs,
            region: "us-east-1",
            bucket: "backups",
            prefix,
            access_key_id: "minioadmin",
            secret_access_key: "minioadmin",
        },
        NO_RETRY,
    )
    .unwrap()
}

fn bucket(s3: &FakeS3) -> Bucket {
    target(&s3.url(), &[s3.addr], FOLDER.trim_end_matches('/'))
}

/// The files a restore gets: what the record lists.
fn restored(objects: &fake_s3::Objects) -> BTreeMap<String, Vec<u8>> {
    let record: CopyRecord = json(objects, "assimilate-copy.json");
    record
        .files
        .keys()
        .map(|file| {
            let object = format!("{FOLDER}repository/{file}");
            (file.to_string(), objects.get(&object).unwrap().to_vec())
        })
        .collect()
}

fn json<T: serde::de::DeserializeOwned>(objects: &fake_s3::Objects, name: &str) -> T {
    serde_json::from_slice(objects.get(&format!("{FOLDER}{name}")).unwrap()).unwrap()
}

fn record(s3: &FakeS3) -> CopyRecord {
    json(&s3.objects(), "assimilate-copy.json")
}

/// The files uploaded since the last call, by their path in the repository.
fn uploaded(s3: &FakeS3) -> Vec<String> {
    s3.with(|held| std::mem::take(&mut held.written))
        .into_iter()
        .filter_map(|key| {
            key.strip_prefix("borg/web/repository/")
                .map(ToOwned::to_owned)
        })
        .collect()
}

#[tokio::test]
async fn a_restored_copy_is_identical_to_the_repository() {
    let mut repo = Repo::start().await;
    // Longer than one part, and not a multiple of it.
    let large: Vec<u8> = (0..17 * 1024 * 1024u32)
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect();
    repo.put("data/1/1000", large, 2);
    let s3 = FakeS3::start().await;

    let copied = repo.copy(&s3).await.unwrap();

    repo.assert_copied(&s3);
    assert_eq!(copied.files, repo.files.len());
    assert_eq!(copied.uploaded_bytes, copied.bytes);
    assert_eq!(
        copied.bytes,
        repo.files
            .values()
            .map(|b| u64::try_from(b.len()).unwrap())
            .sum::<u64>()
    );
    s3.with(|held| {
        assert_eq!(held.multipart_uploads, 1);
        assert!(held.uploads.is_empty());
        let signed = held.authorization.clone().unwrap();
        assert!(signed.starts_with("AWS4-HMAC-SHA256"), "{signed}");
        assert_eq!(
            held.objects.len(),
            repo.files.len() + 1,
            "the files and the record, but no progress"
        );
    });
}

#[tokio::test]
async fn segments_go_first_and_the_config_after_the_index() {
    let repo = Repo::start().await;
    let s3 = FakeS3::start().await;

    repo.copy(&s3).await.unwrap();

    let written = uploaded(&s3);
    let at = |path: &str| written.iter().position(|p| p == path).unwrap();
    for segment in 0..4 {
        for kind in ["index", "hints", "integrity"] {
            assert!(at(&format!("data/0/{segment}")) < at(&format!("{kind}.3")));
        }
    }
    assert!(at("index.3") < at("config"));
}

#[tokio::test]
async fn the_next_copy_uploads_only_what_changed_and_deletes_what_is_gone() {
    let mut repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();
    uploaded(&s3);

    // A backup, and compaction dropping a segment.
    repo.back_up(4);
    repo.remove("data/0/1");
    repo.copy(&s3).await.unwrap();

    repo.assert_copied(&s3);
    let mut new = uploaded(&s3);
    new.sort();
    assert_eq!(
        new,
        ["data/0/4", "hints.4", "index.4", "integrity.4", "nonce"]
    );
    let objects = s3.objects();
    assert!(!objects.contains_key("borg/web/repository/data/0/1"));
    assert!(!objects.contains_key("borg/web/repository/index.3"));

    let again = repo.copy(&s3).await.unwrap();
    assert_eq!(again.uploaded_bytes, 0);
    assert_eq!(uploaded(&s3), Vec::<String>::new());
}

#[tokio::test]
async fn an_object_missing_from_the_bucket_is_uploaded_again() {
    let repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();
    s3.with(|held| held.objects.remove("borg/web/repository/data/0/2"));

    repo.copy(&s3).await.unwrap();

    repo.assert_copied(&s3);
}

#[tokio::test]
async fn an_interrupted_first_copy_is_not_a_copy_and_goes_on_later() {
    let repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    s3.with(|held| held.refuse_writes_of = Some("/index.3".to_owned()));

    let error = repo.copy(&s3).await.unwrap_err();

    assert!(matches!(error, CopyError::Store(_)), "{error}");
    assert_eq!(error.outcome(), OffsiteCopyOutcome::Failed);
    let objects = s3.objects();
    assert!(!objects.contains_key("borg/web/assimilate-copy.json"));
    assert!(!objects.contains_key("borg/web/repository/config"));
    let progress: Progress = json(&objects, "assimilate-progress.json");
    assert!(progress.files.len() >= 4);

    s3.with(|held| held.refuse_writes_of = None);
    uploaded(&s3);
    repo.copy(&s3).await.unwrap();

    repo.assert_copied(&s3);
    assert!(
        !uploaded(&s3).iter().any(|path| path.starts_with("data/")),
        "the segments were there already"
    );
}

#[tokio::test]
async fn an_interrupted_later_copy_leaves_the_last_one_whole() {
    let mut repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();
    let before = restored(&s3.objects());
    let recorded = record(&s3);
    repo.back_up(4);
    repo.remove("data/0/1");
    s3.with(|held| held.refuse_writes_of = Some("/integrity.4".to_owned()));

    repo.copy(&s3).await.unwrap_err();

    assert_eq!(record(&s3), recorded);
    assert_eq!(restored(&s3.objects()), before);
}

#[tokio::test]
async fn while_files_of_the_last_copy_are_replaced_the_record_says_so() {
    let mut repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();
    repo.back_up(4);
    s3.with(|held| held.refuse_writes_of = Some("/nonce".to_owned()));

    repo.copy(&s3).await.unwrap_err();

    let left = record(&s3);
    assert_eq!(left.state, CopyState::Updating);
    assert!(!left.files.keys().any(|file| *file == RepoFile::Nonce));

    s3.with(|held| held.refuse_writes_of = None);
    repo.copy(&s3).await.unwrap();
    repo.assert_copied(&s3);
}

#[tokio::test]
async fn a_failed_multipart_upload_is_given_up() {
    let mut repo = Repo::start().await;
    repo.put("data/1/1000", vec![7; 17 * 1024 * 1024], 2);
    repo.host
        .fault(|faults| faults.fail_reads_of = Some(format!("{REPO}/data/1/1000")));
    let s3 = FakeS3::start().await;

    let error = repo.copy(&s3).await.unwrap_err();
    assert!(matches!(error, CopyError::Read { .. }), "{error}");

    repo.host.fault(|faults| faults.fail_reads_of = None);
    for refuse_aborts in [false, true] {
        s3.with(|held| {
            held.refuse_writes_of = Some("/1000".to_owned());
            held.refuse_aborts = refuse_aborts;
        });
        let error = repo.copy(&s3).await.unwrap_err();
        assert!(matches!(error, CopyError::Store(_)), "{error}");
        s3.with(|held| assert_eq!(held.uploads.is_empty(), !refuse_aborts));
    }
}

#[tokio::test]
async fn a_write_from_elsewhere_during_the_copy_makes_it_not_count() {
    let mut repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    let appears = |repo: &Repo, opened: &str, path: &str| {
        let pair = (format!("{REPO}/{opened}"), format!("{REPO}/{path}"));
        repo.host.fault(|faults| faults.appears_with = Some(pair));
    };

    appears(&repo, "data/0/3", "data/0/4");
    let error = repo.copy(&s3).await.unwrap_err();
    assert!(matches!(error, CopyError::Changed), "{error}");
    assert!(!s3.objects().contains_key("borg/web/assimilate-copy.json"));

    // Borg takes its lock during a later copy, right before the last files.
    repo.files.insert("data/0/4".to_owned(), b"new".to_vec());
    repo.copy(&s3).await.unwrap();
    repo.assert_copied(&s3);
    repo.back_up(5);
    appears(&repo, "nonce", "lock.exclusive");
    let error = repo.copy(&s3).await.unwrap_err();
    assert!(matches!(error, CopyError::Changed), "{error}");
    assert_eq!(record(&s3).state, CopyState::Updating);
}

#[tokio::test]
async fn a_locked_repository_is_waited_for_and_then_reported() {
    let repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    let lock = format!("{REPO}/lock.exclusive/host.1-0");
    repo.host.put(&lock, Vec::new(), 3);

    let error = repo.copy(&s3).await.unwrap_err();
    assert!(matches!(error, CopyError::Locked), "{error}");
    assert!(s3.objects().is_empty());

    repo.host.remove(&lock);
    repo.copy(&s3).await.unwrap();
    repo.assert_copied(&s3);
}

#[tokio::test]
async fn an_empty_or_broken_source_never_touches_the_copy() {
    let mut repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();
    let before = s3.objects();

    let whole = repo.files.clone();
    let mut break_with = async |gone: &[&str], message: &str| {
        for path in gone {
            repo.remove(path);
        }
        let error = repo
            .copy_to(&bucket(&s3), LostData::Accept)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
        assert_eq!(s3.objects(), before);
    };
    break_with(&["index.3"], "no index").await;
    break_with(
        &["data/0/0", "data/0/1", "data/0/2", "data/0/3"],
        "no data files",
    )
    .await;
    break_with(&["config"], "failed to read").await;
    let all: Vec<&str> = whole.keys().map(String::as_str).collect();
    break_with(&all, "failed to read").await;

    // The directory itself is gone, as with a disk that is not mounted.
    for path in ["lock.roster", "data/lost+found/1"] {
        repo.host.remove(&format!("{REPO}/{path}"));
    }
    let error = repo.copy(&s3).await.unwrap_err();
    assert!(error.to_string().contains("does not exist"), "{error}");
    assert_eq!(s3.objects(), before);
}

#[tokio::test]
async fn a_repository_that_lost_data_is_copied_only_once_confirmed() {
    type Damage = fn(&mut Repo);
    let cases: [(Damage, &str); 4] = [
        (|repo| repo.commit(2), "went back from transaction 3 to 2"),
        (|repo| repo.remove("data/0/1"), "1 data file(s) are missing"),
        (
            |repo| repo.put("data/0/1", vec![b'x'; 1000], 9),
            "1 data file(s) that borg never changes",
        ),
        (
            |repo| {
                for segment in 0..3 {
                    repo.remove(&format!("data/0/{segment}"));
                }
                repo.commit(4);
            },
            "the repository shrank",
        ),
    ];
    for (damage, message) in cases {
        let mut repo = Repo::start().await;
        let s3 = FakeS3::start().await;
        repo.copy(&s3).await.unwrap();
        let before = s3.objects();
        damage(&mut repo);

        let error = repo.copy(&s3).await.unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
        assert_eq!(error.outcome(), OffsiteCopyOutcome::NeedsConfirmation);
        assert_eq!(s3.objects(), before);

        repo.copy_to(&bucket(&s3), LostData::Accept).await.unwrap();
        repo.assert_copied(&s3);
    }
}

#[tokio::test]
async fn leftovers_of_an_interrupted_transaction_may_change() {
    let mut repo = Repo::start().await;
    repo.put("data/0/4", vec![b'u'; 10], 4);
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();

    repo.back_up(4);
    repo.copy(&s3).await.unwrap();

    repo.assert_copied(&s3);
}

#[tokio::test]
async fn a_folder_of_another_repository_or_with_other_files_is_refused() {
    let mut repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    let stray = "borg/web/repository/photo.jpg".to_owned();
    s3.with(|held| held.objects.insert(stray.clone(), Bytes::from_static(b"x")));
    let error = repo.copy(&s3).await.unwrap_err();
    assert!(matches!(error, CopyError::FolderInUse), "{error}");
    s3.with(|held| held.objects.remove(&stray));

    // Claimed by an unfinished copy as well as by a complete one.
    s3.with(|held| held.refuse_writes_of = Some("/config".to_owned()));
    repo.copy(&s3).await.unwrap_err();
    repo.put("config", config(&ID.replace('a', "b")), 1);
    s3.with(|held| held.refuse_writes_of = None);
    let error = repo
        .copy_to(&bucket(&s3), LostData::Accept)
        .await
        .unwrap_err();
    assert!(matches!(error, CopyError::OtherRepository), "{error}");
}

#[tokio::test]
async fn a_record_that_cannot_be_read_stops_the_copy() {
    let repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();
    let newer = serde_json::to_vec(&CopyRecord {
        version: 2,
        ..record(&s3)
    })
    .unwrap();
    for (bytes, message) in [(newer, "format 2"), (b"{".to_vec(), "cannot be read")] {
        s3.with(|held| {
            held.objects
                .insert("borg/web/assimilate-copy.json".to_owned(), bytes.into())
        });
        let error = repo.copy(&s3).await.unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
}

#[tokio::test]
async fn a_borg_2_repository_is_refused() {
    let mut repo = Repo::start().await;
    repo.put("config", b"[repository]\nversion = 2\n".to_vec(), 1);
    let s3 = FakeS3::start().await;

    let error = repo.copy(&s3).await.unwrap_err();

    assert!(error.to_string().contains("borg 1.x"), "{error}");
    assert!(s3.objects().is_empty());
}

#[tokio::test]
async fn files_that_cannot_be_deleted_do_not_fail_the_copy() {
    let mut repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.copy(&s3).await.unwrap();
    repo.back_up(4);
    s3.with(|held| held.refuse_deletes = true);

    repo.copy(&s3).await.unwrap();

    repo.assert_copied(&s3);
    assert!(s3.objects().contains_key("borg/web/repository/index.3"));
    s3.with(|held| held.refuse_deletes = false);
    repo.copy(&s3).await.unwrap();
    assert!(!s3.objects().contains_key("borg/web/repository/index.3"));
}

#[tokio::test]
async fn a_host_that_only_runs_borg_or_denies_listing_is_reported() {
    let repo = Repo::start().await;
    let s3 = FakeS3::start().await;
    repo.host
        .fault(|faults| faults.deny_listing = Some(REPO.to_owned()));
    let error = repo.copy(&s3).await.unwrap_err();
    assert!(error.to_string().contains("failed to list"), "{error}");

    let public = tokio::fs::read_to_string(repo.host.key_dir().join("id_ed25519.pub"))
        .await
        .unwrap();
    repo.host
        .set_authorized_keys(&format!("command=\"borg serve\",restrict {public}"));
    let error = repo.copy(&s3).await.unwrap_err();
    assert!(matches!(error, CopyError::NoFileAccess(_)), "{error}");
}

#[tokio::test]
async fn an_unreachable_bucket_is_reported_without_the_secret() {
    let repo = Repo::start().await;
    let closed: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let bucket = target(&"http://127.0.0.1:1".parse().unwrap(), &[closed], "web");

    let error = repo.copy_to(&bucket, LostData::Refuse).await.unwrap_err();

    assert!(matches!(error, CopyError::Store(_)), "{error}");
    assert!(!error.to_string().contains("minioadmin"), "{error}");
}

/// The same copy, change and restore against a real S3 server, whose address
/// is in `ASSIMILATE_TEST_S3_ENDPOINT` and which has a bucket `backups` that
/// `minioadmin` may use.
#[ignore = "requires ASSIMILATE_TEST_S3_ENDPOINT"]
#[tokio::test]
async fn a_real_s3_server_gives_back_an_identical_repository() {
    let Ok(endpoint) = std::env::var("ASSIMILATE_TEST_S3_ENDPOINT") else {
        return;
    };
    let url: reqwest::Url = endpoint.parse().unwrap();
    let addrs = url.socket_addrs(|| None).unwrap();
    let folder = format!("test/{}", uuid::Uuid::new_v4());
    let bucket = target(&url, &addrs, &folder);
    let mut repo = Repo::start().await;
    repo.put("data/1/1000", vec![7; 33 * 1024 * 1024 + 5], 2);
    repo.copy_to(&bucket, LostData::Refuse).await.unwrap();
    repo.back_up(1001);
    repo.remove("data/0/1");
    repo.copy_to(&bucket, LostData::Refuse).await.unwrap();

    let record = bucket.record().await.unwrap().unwrap();
    assert_eq!(record.state, CopyState::Complete);
    let mut downloaded = BTreeMap::new();
    for file in record.files.keys() {
        let object = Path::from(format!("{folder}/repository/{file}"));
        let bytes = bucket.store().get(&object).await.unwrap().bytes().await;
        downloaded.insert(file.to_string(), bytes.unwrap().to_vec());
    }
    assert!(downloaded == repo.files, "the restored files differ");
    assert_eq!(bucket.objects().await.unwrap().len(), repo.files.len());
    assert_eq!(bucket.progress().await.unwrap(), None);
}

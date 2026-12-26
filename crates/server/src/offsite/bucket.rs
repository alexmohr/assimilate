// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The bucket side of a copy: the S3 client and the objects in the
//! repository's folder.
//!
//! ```text
//! <prefix>/assimilate-copy.json      what the last complete copy consists of
//! <prefix>/assimilate-progress.json  what an unfinished copy uploaded so far
//! <prefix>/repository/...            the repository's files under their own names
//! ```

use std::{collections::BTreeMap, future::Future, net::SocketAddr, pin::Pin, sync::Arc};

use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use object_store::{
    ObjectStore, ObjectStoreExt as _, PutPayload, RetryConfig,
    aws::AmazonS3Builder,
    client::{
        HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse,
        HttpResponseBody, HttpService,
    },
    path::Path,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use shared::time::Timestamp;

use super::{
    CopyError,
    layout::{FileStamp, RepoFile},
};
use crate::notifications::net::{self, HttpTimeouts};

const RECORD: &str = "assimilate-copy.json";
const PROGRESS: &str = "assimilate-progress.json";
const FILES: &str = "repository";

/// The format of [`CopyRecord`] this version writes and reads.
pub(super) const RECORD_VERSION: u32 = 1;

/// How long one request to the bucket may take. The longest carries one part
/// of a file, which a connection of 250 kbit/s uploads in this time.
const TIMEOUTS: HttpTimeouts = HttpTimeouts {
    connect: std::time::Duration::from_secs(10),
    request: std::time::Duration::from_mins(10),
};

/// Whether the objects under `repository/` are what [`CopyRecord::files`]
/// says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CopyState {
    /// They are: the copy can be restored.
    Complete,
    /// Objects of the last copy are being replaced.
    Updating,
}

/// A file as it was uploaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CopiedFile {
    #[serde(flatten)]
    pub(super) stamp: FileStamp,
    pub(super) sha256: String,
}

pub(super) type CopiedFiles = BTreeMap<RepoFile, CopiedFile>;

/// What a copy consists of. Writing it is what completes a copy: S3 replaces
/// an object as a whole or not at all, so the bucket always describes one
/// complete copy or says that there is none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CopyRecord {
    pub(super) version: u32,
    pub(super) state: CopyState,
    /// Borg's ID of the repository the folder belongs to.
    pub(super) repository_id: String,
    /// The last transaction in the copy.
    pub(super) transaction: u64,
    pub(super) bytes: u64,
    /// When the repository was read.
    pub(super) taken_at: Timestamp,
    pub(super) files: CopiedFiles,
}

/// The files an unfinished copy uploaded, so the next one goes on from there.
/// It also claims the folder for the repository before the first upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Progress {
    pub(super) repository_id: String,
    pub(super) files: CopiedFiles,
}

/// Where in S3 a repository is copied to.
pub(super) struct S3Settings<'a> {
    /// The endpoint, which [`net::validate_endpoint_url`] checked.
    pub(super) endpoint: &'a reqwest::Url,
    /// The addresses the endpoint resolved to; the only ones connected to.
    pub(super) addrs: &'a [SocketAddr],
    pub(super) region: &'a str,
    pub(super) bucket: &'a str,
    pub(super) prefix: &'a str,
    pub(super) access_key_id: &'a str,
    pub(super) secret_access_key: &'a str,
}

/// A repository's folder in a bucket.
pub(super) struct Bucket {
    store: Arc<dyn ObjectStore>,
    prefix: Path,
}

impl Bucket {
    pub(super) fn new(settings: &S3Settings<'_>, retry: RetryConfig) -> Result<Self, CopyError> {
        let host = settings.endpoint.host_str().unwrap_or_default();
        let client = net::pinned_client(host, settings.addrs, TIMEOUTS)
            .map_err(|e| CopyError::Settings(e.to_string()))?;
        let store = AmazonS3Builder::new()
            .with_http_connector(PinnedConnector(client))
            .with_endpoint(settings.endpoint.as_str().trim_end_matches('/'))
            .with_allow_http(true)
            .with_region(settings.region)
            .with_bucket_name(settings.bucket)
            .with_access_key_id(settings.access_key_id)
            .with_secret_access_key(settings.secret_access_key)
            .with_retry(retry)
            .build()?;
        Ok(Self {
            store: Arc::new(store),
            prefix: Path::parse(settings.prefix).map_err(object_store::Error::from)?,
        })
    }

    pub(super) fn store(&self) -> &dyn ObjectStore {
        self.store.as_ref()
    }

    /// The object a repository file is kept in.
    pub(super) fn object(&self, file: RepoFile) -> Path {
        file.to_string().split('/').fold(self.files(), Path::join)
    }

    fn files(&self) -> Path {
        self.prefix.clone().join(FILES)
    }

    pub(super) async fn record(&self) -> Result<Option<CopyRecord>, CopyError> {
        let record: Option<CopyRecord> = self.read_json(RECORD).await?;
        match record {
            Some(record) if record.version != RECORD_VERSION => Err(CopyError::Bucket(format!(
                "{RECORD} has format {}, which this version cannot read",
                record.version
            ))),
            record => Ok(record),
        }
    }

    pub(super) async fn write_record(&self, record: &CopyRecord) -> Result<(), CopyError> {
        self.write_json(RECORD, record).await
    }

    pub(super) async fn progress(&self) -> Result<Option<Progress>, CopyError> {
        self.read_json(PROGRESS).await
    }

    pub(super) async fn write_progress(&self, progress: &Progress) -> Result<(), CopyError> {
        self.write_json(PROGRESS, progress).await
    }

    async fn read_json<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>, CopyError> {
        let bytes = match self.store.get(&self.prefix.clone().join(name)).await {
            Ok(found) => found.bytes().await?,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| CopyError::Bucket(format!("{name} cannot be read: {e}")))
    }

    async fn write_json(&self, name: &str, value: &impl Serialize) -> Result<(), CopyError> {
        let json = serde_json::to_vec(value)
            .map_err(|e| CopyError::Bucket(format!("{name} cannot be written: {e}")))?;
        self.store
            .put(&self.prefix.clone().join(name), PutPayload::from(json))
            .await?;
        Ok(())
    }

    /// The size of every object under `repository/`.
    pub(super) async fn objects(&self) -> Result<BTreeMap<Path, u64>, CopyError> {
        Ok(self
            .store
            .list(Some(&self.files()))
            .map_ok(|object| (object.location, object.size))
            .try_collect()
            .await?)
    }

    /// Deletes `objects`, and the progress file now that it is of no use.
    pub(super) async fn remove(&self, objects: Vec<Path>) -> Result<(), CopyError> {
        let progress = self.prefix.clone().join(PROGRESS);
        let all = objects.into_iter().chain([progress]).map(Ok);
        self.store
            .delete_stream(stream::iter(all).boxed())
            .try_for_each(|_| std::future::ready(Ok(())))
            .await?;
        Ok(())
    }
}

/// Has the S3 client send its requests through the HTTP client the server
/// uses for every URL an admin enters: it connects only to the addresses that
/// were checked and follows no redirect.
#[derive(Debug)]
struct PinnedConnector(reqwest::Client);

impl HttpConnector for PinnedConnector {
    fn connect(
        &self,
        _options: &object_store::ClientOptions,
    ) -> Result<HttpClient, object_store::Error> {
        Ok(HttpClient::new(PinnedService(self.0.clone())))
    }
}

#[derive(Debug)]
struct PinnedService(reqwest::Client);

impl HttpService for PinnedService {
    fn call<'a, 'b>(
        &'a self,
        request: HttpRequest,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'b>>
    where
        'a: 'b,
        Self: 'b,
    {
        Box::pin(async move {
            let request =
                reqwest::Request::try_from(request.map(reqwest::Body::wrap)).map_err(http_error)?;
            let mut response = self.0.execute(request).await.map_err(http_error)?;
            let (status, headers) = (response.status(), std::mem::take(response.headers_mut()));
            // A copy only ever asks for small answers: listings and its record.
            let body = response.bytes().await.map_err(http_error)?;
            let mut answer = HttpResponse::new(HttpResponseBody::from(body));
            *answer.status_mut() = status;
            *answer.headers_mut() = headers;
            Ok(answer)
        })
    }
}

/// Tells the S3 client which failures are worth another try. The URL is left
/// out: it names the object, which the client adds itself.
fn http_error(error: reqwest::Error) -> HttpError {
    let kind = if error.is_timeout() {
        HttpErrorKind::Timeout
    } else if error.is_connect() {
        HttpErrorKind::Connect
    } else {
        HttpErrorKind::Interrupted
    };
    HttpError::new(kind, error.without_url())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn failure(client: &reqwest::Client, url: String) -> HttpErrorKind {
        http_error(client.get(url).send().await.unwrap_err()).kind()
    }

    #[tokio::test]
    async fn the_s3_client_learns_what_kind_of_failure_it_was() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());

        // Accepted by the kernel, never answered.
        let kind = failure(&client, url.clone()).await;
        assert!(matches!(kind, HttpErrorKind::Timeout), "{kind:?}");

        let hang_up = tokio::spawn(async move {
            loop {
                drop(listener.accept().await);
            }
        });
        let kind = failure(&client, url.clone()).await;
        assert!(matches!(kind, HttpErrorKind::Interrupted), "{kind:?}");

        hang_up.abort();
        assert!(hang_up.await.unwrap_err().is_cancelled());
        let kind = failure(&client, url).await;
        assert!(matches!(kind, HttpErrorKind::Connect), "{kind:?}");
    }
}

// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! An S3 server in memory with the requests a copy makes, and the ways it can
//! let one down.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};

use crate::test_support::serve_on_loopback;

pub(super) type Objects = BTreeMap<String, Bytes>;

#[derive(Default)]
pub(super) struct Held {
    pub(super) objects: Objects,
    /// The keys of the objects written, in order.
    pub(super) written: Vec<String>,
    pub(super) uploads: HashMap<String, BTreeMap<u32, Bytes>>,
    pub(super) multipart_uploads: usize,
    /// Refuses to store objects whose key ends in this.
    pub(super) refuse_writes_of: Option<String>,
    pub(super) refuse_deletes: bool,
    pub(super) refuse_aborts: bool,
    /// The `Authorization` header of the last write.
    pub(super) authorization: Option<String>,
}

impl Held {
    fn refuses(&self, key: &str) -> bool {
        self.refuse_writes_of
            .as_ref()
            .is_some_and(|end| key.ends_with(end.as_str()))
    }

    fn write(&mut self, key: &str, bytes: Bytes) {
        self.objects.insert(key.to_owned(), bytes);
        self.written.push(key.to_owned());
    }
}

type Shared = Arc<Mutex<Held>>;
type Params = Query<HashMap<String, String>>;

/// The bucket `backups` on a loopback port.
pub(super) struct FakeS3 {
    held: Shared,
    pub(super) addr: std::net::SocketAddr,
}

impl FakeS3 {
    pub(super) async fn start() -> Self {
        let held = Shared::default();
        let app = Router::new()
            .route("/backups", get(list).post(delete_many))
            .route(
                "/backups/{*key}",
                put(store).get(fetch).post(multipart).delete(abort),
            )
            .layer(DefaultBodyLimit::disable())
            .with_state(Arc::clone(&held));
        Self {
            held,
            addr: serve_on_loopback(app).await,
        }
    }

    pub(super) fn url(&self) -> reqwest::Url {
        format!("http://{}", self.addr).parse().unwrap()
    }

    pub(super) fn with<T>(&self, look: impl FnOnce(&mut Held) -> T) -> T {
        look(&mut self.held.lock().unwrap())
    }

    pub(super) fn objects(&self) -> Objects {
        self.with(|held| held.objects.clone())
    }
}

fn xml(body: String) -> Response {
    ([(header::CONTENT_TYPE, "application/xml")], body).into_response()
}

fn denied() -> Response {
    (
        StatusCode::FORBIDDEN,
        "<Error><Code>AccessDenied</Code><Message>no</Message></Error>",
    )
        .into_response()
}

async fn list(State(held): State<Shared>, Query(query): Params) -> Response {
    let prefix = query.get("prefix").map_or("", String::as_str);
    let mut body = String::from("<ListBucketResult><IsTruncated>false</IsTruncated>");
    for (key, bytes) in &held.lock().unwrap().objects {
        if key.starts_with(prefix) {
            write!(
                body,
                "<Contents><Key>{key}</Key><Size>{}</Size><LastModified>2026-01-01T00:00:00.000Z</\
                 LastModified></Contents>",
                bytes.len()
            )
            .unwrap();
        }
    }
    xml(body + "</ListBucketResult>")
}

async fn delete_many(State(held): State<Shared>, body: String) -> Response {
    let mut held = held.lock().unwrap();
    if held.refuse_deletes {
        return denied();
    }
    let mut answer = String::from("<DeleteResult>");
    for part in body.split("<Key>").skip(1) {
        let key = part.split("</Key>").next().unwrap();
        held.objects.remove(key);
        write!(answer, "<Deleted><Key>{key}</Key></Deleted>").unwrap();
    }
    xml(answer + "</DeleteResult>")
}

async fn store(
    State(held): State<Shared>,
    Path(key): Path<String>,
    Query(query): Params,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut held = held.lock().unwrap();
    if held.refuses(&key) {
        return denied();
    }
    held.authorization = headers
        .get(header::AUTHORIZATION)
        .map(|value| value.to_str().unwrap().to_owned());
    match query.get("partNumber") {
        Some(part) => {
            let part = part.parse().unwrap();
            held.uploads.get_mut(&key).unwrap().insert(part, body);
        }
        None => held.write(&key, body),
    }
    [(header::ETAG, "\"tag\"")].into_response()
}

async fn fetch(State(held): State<Shared>, Path(key): Path<String>) -> Response {
    match held.lock().unwrap().objects.get(&key) {
        Some(bytes) => (
            [
                (header::ETAG, "\"tag\""),
                (header::LAST_MODIFIED, "Thu, 01 Jan 2026 00:00:00 GMT"),
            ],
            bytes.clone(),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchKey</Code><Message>none</Message></Error>",
        )
            .into_response(),
    }
}

/// Starts a multipart upload or completes one.
async fn multipart(
    State(held): State<Shared>,
    Path(key): Path<String>,
    Query(query): Params,
) -> Response {
    let mut held = held.lock().unwrap();
    if query.contains_key("uploads") {
        held.uploads.insert(key, BTreeMap::new());
        return xml("<InitiateMultipartUploadResult><UploadId>1</UploadId></\
                    InitiateMultipartUploadResult>"
            .to_owned());
    }
    let parts = held.uploads.remove(&key).unwrap();
    held.multipart_uploads = held.multipart_uploads.saturating_add(1);
    held.write(&key, parts.into_values().flatten().collect());
    xml(
        "<CompleteMultipartUploadResult><ETag>tag</ETag></CompleteMultipartUploadResult>"
            .to_owned(),
    )
}

async fn abort(State(held): State<Shared>, Path(key): Path<String>) -> Response {
    let mut held = held.lock().unwrap();
    if held.refuse_aborts {
        return denied();
    }
    held.uploads.remove(&key);
    StatusCode::NO_CONTENT.into_response()
}

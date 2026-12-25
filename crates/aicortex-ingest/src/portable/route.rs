//! `POST /scopes/{id}/export`: an archive over HTTP (spec 042 B-3, B-9, D-38).
//!
//! The export is a task of its own that hands its bytes to the response body
//! through a channel of one. A caller who reads slowly slows it, and one who
//! leaves or stops reading ends it. An export that fails breaks the response
//! off, so a client sees an incomplete download and not a short archive.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use aicortex_api::capture::now;
use aicortex_api::dto::ScopeRef;
use aicortex_api::events::{ApiEvent, EventData, Events, scope_label};
use aicortex_api::{Api, ApiError, ApiResult, ApiRoute, ApiScope, Caller};
use aicortex_types::Scope;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use futures_core::Stream;
use rahi_types::{Error, Sub};
use serde::Deserialize;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use super::{ArchiveSink, ExportOptions, export};
use crate::adapter::BoxFuture;

/// The path of the route, under the API prefix.
pub const PATH: &str = "/scopes/{id}/export";

/// The `event` name of an export's progress on `GET /events`.
pub const EVENT_EXPORT: &str = "export";

/// The response header that names the export as its events do.
pub const EXPORT_ID: HeaderName = HeaderName::from_static("x-aicortex-export");

/// How many exports one subject may have under way on a node: what the chassis
/// allows an identity in open streams.
pub const MAX_PER_SUBJECT: usize = 4;

/// How long an export waits for a caller who takes nothing.
pub const STALLED_AFTER: Duration = Duration::from_secs(5 * 60);

/// An event says that the export goes on after every so many bytes.
const PROGRESS_BYTES: usize = 16 * 1024 * 1024;

/// The most bytes a request may carry.
const MAX_REQUEST_BYTES: usize = 1024;

/// The route, for the app to hand to `Api::with_routes`.
#[must_use]
pub fn routes() -> Vec<ApiRoute> {
    routes_with(Arc::new(|| Box::pin(tokio::time::sleep(STALLED_AFTER))))
}

/// Ends once a caller has taken nothing for too long. It is started anew for
/// every piece of the archive that has to wait.
pub type Stalled = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The same, with another way to tell that a caller has stopped reading.
#[must_use]
pub fn routes_with(stalled: Stalled) -> Vec<ApiRoute> {
    let running = Running::default();
    let handler =
        move |State(api): State<Api>, caller: Caller, Path(id): Path<String>, body: Bytes| {
            let running = running.clone();
            let stalled = Arc::clone(&stalled);
            async move { start(&running, stalled, &api, &caller, &id, &body).await }
        };
    vec![ApiRoute::new(PATH, ApiScope::MemoryRead, post(handler))]
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportBody {
    /// Include the active model's vectors.
    #[serde(default)]
    embeddings: bool,
}

/// The scope a path names: `personal`, `project:<key>`, or `shared:<key>`, of
/// the caller. No other scope can be written down, so none is told apart from
/// one that does not exist.
fn scope_of(id: &str, caller: &Sub) -> ApiResult<Scope> {
    let (kind, key) = id
        .split_once(':')
        .map_or((id, None), |(kind, key)| (kind, Some(key.to_owned())));
    let mut named = ScopeRef {
        kind: kind.to_owned(),
        ..ScopeRef::personal()
    };
    if kind == "shared" {
        named.share = key;
    } else {
        named.project = key;
    }
    named.resolve(caller)
}

async fn start(
    running: &Running,
    stalled: Stalled,
    api: &Api,
    caller: &Caller,
    id: &str,
    body: &Bytes,
) -> ApiResult<Response> {
    let scope = scope_of(id, caller.sub())?;
    if body.len() > MAX_REQUEST_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            format!("an export request is at most {MAX_REQUEST_BYTES} bytes"),
        ));
    }
    let request: ExportBody = if body.is_empty() {
        ExportBody::default()
    } else {
        serde_json::from_slice(body).map_err(|error| {
            ApiError::invalid(format!("the export request is malformed: {error}"))
        })?
    };
    let Some(slot) = running.enter(caller.sub()) else {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_exports",
            format!("{MAX_PER_SUBJECT} exports of this subject are under way"),
        ));
    };

    let (sender, mut chunks) = channel(1);
    let complete = Arc::new(AtomicBool::new(false));
    let completed = Arc::clone(&complete);
    let progress = Progress {
        events: api.events.clone(),
        scope: scope.clone(),
        id: format!("export-{}", uuid::Uuid::now_v7().simple()),
    };
    let name = HeaderValue::from_str(&progress.id)
        .map_err(|error| Error::Integrity(format!("an export id is not a header: {error}")))?;
    let store = api.app.store().clone();
    let options = ExportOptions {
        embeddings: request.embeddings,
        ..ExportOptions::default()
    };
    tokio::spawn(async move {
        let _slot = slot;
        progress.publish("running");
        let mut sink = Sink {
            sender,
            stalled,
            progress: &progress,
            unreported: 0,
        };
        match export(&store, &scope, &options, now(), &mut sink).await {
            Ok(_) => {
                completed.store(true, Ordering::Release);
                progress.publish("completed");
            }
            Err(error) => {
                progress.publish("failed");
                // Before the first bytes there is room, and it is the answer.
                // Later the body breaks off without it.
                let _ = sink.sender.try_send(Err(error));
            }
        }
    });

    // Until the first bytes there is still a status to answer with.
    let first = chunks
        .recv()
        .await
        .ok_or_else(|| Error::Io("the export ended before it began".to_owned()))??;
    let body = Body::from_stream(Chunks {
        first: Some(first),
        rest: chunks,
        complete,
    });
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-tar"),
        ),
        (
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"aicortex-export.tar\""),
        ),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (EXPORT_ID, name),
    ];
    Ok((headers, body).into_response())
}

/// The exports under way on this node, by subject.
#[derive(Clone, Default)]
struct Running(Arc<Mutex<HashMap<Sub, usize>>>);

impl Running {
    /// Take a place, or `None` when `subject` has none left.
    fn enter(&self, subject: &Sub) -> Option<Slot> {
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = counts.entry(subject.clone()).or_default();
        if *count >= MAX_PER_SUBJECT {
            return None;
        }
        *count += 1;
        Some(Slot {
            running: self.clone(),
            subject: subject.clone(),
        })
    }
}

/// A place taken, given back when it is dropped.
struct Slot {
    running: Running,
    subject: Sub,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = self
            .running
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.subject) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.subject);
            }
        }
    }
}

/// Says on the event stream where an export is.
struct Progress {
    events: Events,
    scope: Scope,
    id: String,
}

impl Progress {
    fn publish(&self, state: &str) {
        self.events.publish(ApiEvent {
            owner: self.scope.owner.clone(),
            name: EVENT_EXPORT,
            data: EventData {
                scope: scope_label(&self.scope),
                id: Some(self.id.clone()),
                state: state.to_owned(),
                reason_code: None,
                counts: None,
            },
        });
    }
}

/// The export's end of the channel.
struct Sink<'a> {
    sender: Sender<Result<Vec<u8>, Error>>,
    stalled: Stalled,
    progress: &'a Progress,
    unreported: usize,
}

impl ArchiveSink for Sink<'_> {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            let length = bytes.len();
            // A reader who took something is asked about first.
            tokio::select! {
                biased;
                sent = self.sender.send(Ok(bytes)) => sent
                    .map_err(|_| Error::Io("the reader of the export went away".to_owned()))?,
                () = (self.stalled)() => {
                    return Err(Error::Io("the reader of the export stopped reading".to_owned()));
                }
            }
            self.unreported += length;
            if self.unreported >= PROGRESS_BYTES {
                self.unreported = 0;
                self.progress.publish("running");
            }
            Ok(())
        })
    }
}

/// The response body's end of it. It ends cleanly only when the export said
/// that it is complete, so a cut archive never reads as a whole one, however
/// late its reader comes and whatever ended the export.
struct Chunks {
    first: Option<Vec<u8>>,
    rest: Receiver<Result<Vec<u8>, Error>>,
    complete: Arc<AtomicBool>,
}

impl Stream for Chunks {
    type Item = Result<Vec<u8>, Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.first.take() {
            Some(first) => Poll::Ready(Some(Ok(first))),
            None => self.rest.poll_recv(context).map(|chunk| {
                // `complete` is set before the sender goes, which ends this.
                if chunk.is_none() && !self.complete.swap(true, Ordering::AcqRel) {
                    return Some(Err(Error::Io(
                        "the export ended before it was complete".to_owned(),
                    )));
                }
                chunk
            }),
        }
    }
}

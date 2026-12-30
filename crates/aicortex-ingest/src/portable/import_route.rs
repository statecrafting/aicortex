//! `POST /scopes/{id}/import`: an archive that was staged as an upload becomes
//! memories of the scope (spec 042 B-4, D-43), and
//! `GET /scopes/{id}/import/{archive}`: how far that import is.
//!
//! The archive is verified to its end before the answer, which names the import
//! by the archive's content digest. The import itself goes on after it. What it
//! commits stays: when it stops, the same request goes on where it stopped.

use std::collections::{BTreeMap, HashMap};
use std::io::BufReader;
use std::sync::{Arc, Mutex, PoisonError};

use aicortex_api::capture::now;
use aicortex_api::coordination::sender;
use aicortex_api::dto::ScopeRef;
use aicortex_api::events::{ApiEvent, EventData, Events, scope_label};
use aicortex_api::{Api, ApiError, ApiResult, ApiRoute, ApiScope, Caller};
use aicortex_store::coordination_history::{erasure_of, kept_of};
use aicortex_store::{Presence, ScopeId};
use aicortex_types::{Scope, ScopeKind};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use rahi_types::{Error, Sub};
use serde::{Deserialize, Serialize};

use super::Kind;
use super::import::{Destination, ImportError, ImportReport, import, left_out, progress};
use super::import_coordination::{has_section, import_coordination};
use super::read::{Verified, verify};
use crate::upload::{Staging, UploadId};

/// The path that starts an import, under the API prefix.
pub const PATH: &str = "/scopes/{id}/import";

/// The path of an import's report, under the API prefix.
pub const REPORT_PATH: &str = "/scopes/{id}/import/{archive}";

/// The `event` name of an import's progress on `GET /events`.
pub const EVENT_IMPORT: &str = "import";

/// The most bytes a request may carry.
const MAX_REQUEST_BYTES: usize = 1024;

/// The routes, for the app to hand to `Api::with_routes`. `staging` is where
/// `POST /uploads` puts a file, and `extractor_version` that of the extractor
/// the cell runs (D-35).
///
/// An import writes memories and can remove one that it stored (D-36), so it
/// asks for both permissions.
#[must_use]
pub fn routes(staging: Arc<Staging>, extractor_version: u32) -> Vec<ApiRoute> {
    let running = Running::default();
    let imports = Imports {
        staging,
        extractor_version,
        running: running.clone(),
    };
    let begin =
        move |State(api): State<Api>, caller: Caller, Path(id): Path<String>, body: Bytes| {
            let imports = imports.clone();
            async move { start(&imports, &api, &caller, &id, &body).await }
        };
    let show = move |State(api): State<Api>,
                     caller: Caller,
                     Path((id, archive)): Path<(String, String)>| {
        let running = running.clone();
        async move { report(&running, &api, &caller, &id, &archive).await }
    };
    vec![
        ApiRoute::new(PATH, ApiScope::MemoryWrite, post(begin)).and(ApiScope::MemoryDelete),
        ApiRoute::new(REPORT_PATH, ApiScope::MemoryRead, get(show)),
    ]
}

#[derive(Clone)]
struct Imports {
    staging: Arc<Staging>,
    extractor_version: u32,
    running: Running,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportBody {
    /// What `POST /uploads` answered for the archive.
    upload_id: String,
    /// Import the coordination section although the scope was erased (045 D-46).
    #[serde(default)]
    coordination: Option<Again>,
}

/// That a person decided so.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Again {
    Again,
}

/// What a start answers.
#[derive(Debug, Serialize)]
struct Started {
    /// The archive's content digest, which names the import.
    archive: String,
    state: &'static str,
    /// How many records of each kind the archive has that no import reads.
    left_out: BTreeMap<&'static str, u64>,
    /// What becomes of the coordination section, when the archive has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    coordination: Option<&'static str>,
}

/// What an import does with the coordination section (045 D-46).
#[derive(Debug)]
enum Section {
    /// There is none that this build reads.
    Absent,
    /// The caller may not write coordination, or the scope has none.
    LeftOut,
    /// The scope was erased, and nobody said to import again.
    ScopeErased,
    /// Its events are imported, though the scope was erased when that is named.
    Imported { after: Option<String> },
}

impl Section {
    async fn of(
        api: &Api,
        caller: &Caller,
        scope: &Scope,
        archive: &Verified,
        again: bool,
    ) -> ApiResult<Self> {
        let project = matches!(scope.kind, ScopeKind::Project { .. });
        if !has_section(archive) {
            return Ok(Self::Absent);
        }
        if !project || !caller.holds(ApiScope::CoordinationWrite) {
            return Ok(Self::LeftOut);
        }
        let after = erasure_of(api.app.store(), scope).await?;
        Ok(if after.is_some() && !again {
            Self::ScopeErased
        } else {
            Self::Imported { after }
        })
    }

    const fn label(&self) -> Option<&'static str> {
        match self {
            Self::Absent => None,
            Self::LeftOut => Some("left_out"),
            Self::ScopeErased => Some("scope_erased"),
            Self::Imported { after: None } => Some("imported"),
            Self::Imported { after: Some(_) } => Some("imported_again"),
        }
    }
}

/// How often a note was made.
#[derive(Debug, Serialize)]
struct NoteCount {
    records: u64,
    occurrences: u64,
}

/// An import as its report has it.
#[derive(Debug, Serialize)]
struct Report {
    archive: String,
    state: &'static str,
    stored: u64,
    merged: u64,
    notes: BTreeMap<&'static str, NoteCount>,
    /// Coordination events that the scope keeps from this archive.
    #[serde(skip_serializing_if = "Option::is_none")]
    history: Option<u64>,
}

impl Report {
    fn new(report: ImportReport, state: &'static str, history: u64) -> Self {
        let notes = report.notes.into_iter().map(|(note, noted)| {
            let count = NoteCount {
                records: noted.records,
                occurrences: noted.occurrences,
            };
            (note.label(), count)
        });
        Self {
            archive: report.archive,
            state,
            stored: report.stored,
            merged: report.merged,
            notes: notes.collect(),
            history: Some(history).filter(|kept| *kept > 0),
        }
    }
}

async fn start(
    imports: &Imports,
    api: &Api,
    caller: &Caller,
    id: &str,
    body: &Bytes,
) -> ApiResult<(StatusCode, Json<Started>)> {
    let scope = ScopeRef::in_path(id, caller.sub())?;
    if body.len() > MAX_REQUEST_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            format!("an import request is at most {MAX_REQUEST_BYTES} bytes"),
        ));
    }
    let request: ImportBody = serde_json::from_slice(body)
        .map_err(|error| ApiError::invalid(format!("the import request is malformed: {error}")))?;
    let upload = UploadId::parse(&request.upload_id).map_err(|_| ApiError::not_found())?;
    let by = sender(caller);
    let again = request.coordination.is_some();
    if again && by.presence != Presence::Person {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "interactive_principal_required",
            "a person has to decide to import coordination again",
        ));
    }
    let slot = imports.running.enter(caller.sub()).ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "import_running",
            "an import of this subject is under way",
        )
    })?;

    let (staging, from) = (
        Arc::clone(&imports.staging),
        (scope.clone(), upload.clone()),
    );
    let read = tokio::task::spawn_blocking(move || {
        let mut file = staging.open(&from.0, &from.1)?;
        let verified = verify(BufReader::new(&mut file));
        Ok::<_, Error>((file, verified))
    });
    let (mut file, verified) = read
        .await
        .map_err(|error| Error::Io(format!("an archive was not verified: {error}")))??;
    let archive = verified.map_err(|error| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "archive_refused",
            error.to_string(),
        )
    })?;

    let digest = archive.manifest().content_digest.clone();
    slot.name(&scope, &digest);
    let section = Section::of(api, caller, &scope, &archive, again).await?;
    let left_out = left_out(&archive).into_iter().filter(|(kind, _)| {
        !matches!(section, Section::Imported { .. }) || *kind != Kind::CoordinationEvents
    });
    let answer = Started {
        archive: digest.clone(),
        state: "running",
        left_out: left_out
            .map(|(kind, count)| (kind.label(), count))
            .collect(),
        coordination: section.label(),
    };
    let (store, gate) = (api.app.store().clone(), Arc::clone(&api.gate));
    let (principal, events) = (caller.sub().clone(), api.events.clone());
    let (staging, extractor_version) = (Arc::clone(&imports.staging), imports.extractor_version);
    tokio::spawn(async move {
        publish(&events, &scope, &digest, "running", None);
        let to = Destination {
            scope: &scope,
            principal: &principal,
            extractor_version,
        };
        let mut done = import(&store, &gate, &archive, &mut file, to, now())
            .await
            .map(drop);
        if let (Ok(()), Section::Imported { after }) = (&done, &section) {
            let to = (&scope, &by, after.as_deref());
            done = import_coordination(&store, &archive, &mut file, to, now()).await;
        }
        // Its place is free before it says that it ended.
        drop(slot);
        match done {
            Ok(()) => {
                staging.delete(&scope, &upload);
                publish(&events, &scope, &digest, "completed", None);
            }
            // The upload stays, so the same request can go on.
            Err(error) => {
                publish(&events, &scope, &digest, "failed", Some(reason(&error)));
            }
        }
    });
    Ok((StatusCode::ACCEPTED, Json(answer)))
}

/// Why an import stopped, as an event may say it.
const fn reason(error: &ImportError) -> &'static str {
    match error {
        ImportError::Archive(_) => "archive_unreadable",
        ImportError::Store(Error::Conflict(_)) => "conflict",
        ImportError::Store(_) => "store_failed",
    }
}

async fn report(
    running: &Running,
    api: &Api,
    caller: &Caller,
    id: &str,
    archive: &str,
) -> ApiResult<Json<Report>> {
    let scope = ScopeRef::in_path(id, caller.sub())?;
    // Asked first: an import that ends in between is not called stopped.
    let runs = running.runs(caller.sub(), &scope, archive);
    let (report, finished) = progress(api.app.store(), &scope, archive)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let history = kept_of(api.app.store(), &scope, archive).await?;
    let state = match (finished, runs) {
        // The memories can be finished and the coordination not (045 D-46).
        (_, true) => "running",
        (true, false) => "completed",
        (false, false) => "stopped",
    };
    Ok(Json(Report::new(report, state, history)))
}

fn publish(
    events: &Events,
    scope: &Scope,
    archive: &str,
    state: &str,
    reason: Option<&'static str>,
) {
    events.publish(ApiEvent {
        owner: scope.owner.clone(),
        name: EVENT_IMPORT,
        data: EventData {
            scope: scope_label(scope),
            id: Some(archive.to_owned()),
            state: state.to_owned(),
            reason_code: reason.map(str::to_owned),
            counts: None,
        },
    });
}

type Named = Option<(ScopeId, String)>;

/// The imports under way on this node: one for a subject, and which it is once
/// its archive is verified.
#[derive(Clone, Default)]
struct Running(Arc<Mutex<HashMap<Sub, Named>>>);

impl Running {
    fn enter(&self, subject: &Sub) -> Option<Slot> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if all.contains_key(subject) {
            return None;
        }
        all.insert(subject.clone(), None);
        Some(Slot {
            running: self.clone(),
            subject: subject.clone(),
        })
    }

    fn runs(&self, subject: &Sub, scope: &Scope, archive: &str) -> bool {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let named = all.get(subject).and_then(Option::as_ref);
        named.is_some_and(|(of, digest)| *of == ScopeId::of(scope) && digest == archive)
    }
}

/// A place taken, given back when it is dropped.
struct Slot {
    running: Running,
    subject: Sub,
}

impl Slot {
    fn name(&self, scope: &Scope, archive: &str) {
        let mut all = self
            .running
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let named = (ScopeId::of(scope), archive.to_owned());
        all.insert(self.subject.clone(), Some(named));
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut all = self
            .running
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.remove(&self.subject);
    }
}

//! Read-later archives (spec 031 B-6, D-8).
//!
//! An export file of saved items: a JSON array, or an object whose `items` is
//! one. Each item (`id`, `url`, `title`, `excerpt`, `saved_at`, `highlights`)
//! becomes a `Reference` memory, and each highlight (`id`, `text`, `note`,
//! `created_at`) a child: its own memory that names the reference it was taken
//! from in `derived_from`, so erasing the reference reaches its highlights
//! (014). Nothing is fetched: the saved page is not downloaded and no
//! credential for the service is held (B-1, B-8).

use std::sync::Arc;

use aicortex_types::{ExtractorVersion, MemoryKind};
use rahi_types::UnixSeconds;
use serde_json::{Value, json};

use super::{Loaded, page_of, time_of};
use crate::adapter::{
    AdapterContext, AdapterError, AdapterResult, Author, BoxFuture, Candidate, MAX_LOCATOR_BYTES,
    Page, Probe, RawItem, SourceAdapter, SourceId, SourceKind,
};
use crate::cursor::Cursor;
use crate::upload::Staging;

/// The name the adapter registers under.
pub const SOURCE: &str = "read-later";

/// The extractor a highlight is recorded as derived by.
pub const HIGHLIGHT_EXTRACTOR: &str = "read-later-highlight";

/// The most saved items of one export read; a longer export is cut and its
/// remainder is not imported, as the vault and chat export cut theirs.
const MAX_ITEMS: usize = 50_000;

/// The most highlights of one saved item read.
const MAX_HIGHLIGHTS: usize = 1_000;

/// The longest saved item id a highlight's id can extend.
const MAX_PARENT_ID_BYTES: usize = 440;

/// The longest highlight key, in bytes: a parent of
/// [`MAX_PARENT_ID_BYTES`], `#h` and the key stay within
/// [`MAX_EXTERNAL_ID_BYTES`](crate::adapter::MAX_EXTERNAL_ID_BYTES).
const MAX_KEY_BYTES: usize = 40;

const _: () =
    assert!(MAX_PARENT_ID_BYTES + 2 + MAX_KEY_BYTES <= crate::adapter::MAX_EXTERNAL_ID_BYTES);

/// A highlight's key without control characters, `%` and `#` escaped as
/// [`item_id`](super::item_id) escapes them (so the key adds no bare `#`),
/// cut on a character boundary to at most [`MAX_KEY_BYTES`] bytes.
fn key_of(raw: &str) -> String {
    let mut key = String::new();
    for c in raw.chars().filter(|c| !c.is_control()) {
        let mut buf = [0; 4];
        let part = match c {
            '%' => "%25",
            '#' => "%23",
            c => c.encode_utf8(&mut buf),
        };
        if key.len() + part.len() > MAX_KEY_BYTES {
            break;
        }
        key.push_str(part);
    }
    key
}

/// The read-later adapter.
#[derive(Debug)]
pub struct ReadLater {
    staging: Arc<Staging>,
    loaded: Loaded,
}

impl ReadLater {
    /// An adapter reading uploads from `staging`.
    #[must_use]
    pub fn new(staging: Arc<Staging>) -> Self {
        Self {
            staging,
            loaded: Loaded::default(),
        }
    }

    fn items(&self, ctx: &AdapterContext) -> AdapterResult<Arc<Vec<RawItem>>> {
        self.loaded.items(&self.staging, ctx, true, items_of)
    }
}

impl SourceAdapter for ReadLater {
    fn id(&self) -> SourceId {
        SourceId::new(SOURCE).unwrap_or_else(|_| unreachable!("a constant valid name"))
    }

    fn kind(&self) -> SourceKind {
        SourceKind::Export
    }

    fn probe<'a>(&'a self, ctx: &'a AdapterContext) -> BoxFuture<'a, AdapterResult<Probe>> {
        Box::pin(async move {
            let items = self.items(ctx)?;
            Ok(Probe {
                label: "read-later export".to_owned(),
                estimated_items: Some(items.len() as u64),
            })
        })
    }

    fn page<'a>(
        &'a self,
        ctx: &'a AdapterContext,
        cursor: Option<&'a Cursor>,
    ) -> BoxFuture<'a, AdapterResult<Page>> {
        Box::pin(async move { page_of(&self.items(ctx)?, ctx, cursor) })
    }

    fn finish<'a>(&'a self, ctx: &'a AdapterContext, completed: bool) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if completed && let Ok((scope, id)) = super::upload_of(ctx) {
                self.staging.delete(&scope, &id);
            }
            self.loaded.clear();
        })
    }

    fn map(&self, item: &RawItem) -> AdapterResult<Candidate> {
        let payload = &item.payload;
        let unmapped = |why: &str| AdapterError::Fatal(why.to_owned());
        let text = payload
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| unmapped("an item with no text"))?;
        let candidate = match payload.get("highlight_of").and_then(Value::as_str) {
            Some(parent) => {
                let extractor = ExtractorVersion::new(HIGHLIGHT_EXTRACTOR, "1")
                    .map_err(|error| unmapped(&error.to_string()))?;
                Candidate::new(MemoryKind::Observation, text).derived_from_item(parent, extractor)
            }
            None => Candidate::new(MemoryKind::Reference, text),
        };
        let candidate = candidate.by(Author::User);
        Ok(match payload.get("title").and_then(Value::as_str) {
            Some(title) => candidate.with_title(title),
            None => candidate,
        })
    }
}

fn string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// Every saved item, each followed by its highlights, in export order.
fn items_of(bytes: &[u8]) -> AdapterResult<Vec<RawItem>> {
    let root: Value = serde_json::from_slice(bytes)
        .map_err(|_| AdapterError::Fatal("the upload is not a JSON export".to_owned()))?;
    let list = match &root {
        Value::Array(list) => list,
        Value::Object(map) => map.get("items").and_then(Value::as_array).ok_or_else(|| {
            AdapterError::Fatal("the upload is not a read-later export".to_owned())
        })?,
        _ => {
            return Err(AdapterError::Fatal(
                "the upload is not a read-later export".to_owned(),
            ));
        }
    };
    let mut items = Vec::new();
    for (index, raw) in list.iter().take(MAX_ITEMS).enumerate() {
        let url = string(raw.get("url"));
        let title = string(raw.get("title"));
        let shown = string(raw.get("id")).or_else(|| url.clone());
        // A refusal's id starts with `#`, which no escaped source id holds.
        let refuse = |why: &str| {
            RawItem::new(
                format!("#refused:{index}"),
                UnixSeconds::new(0),
                json!({ "refused": why }),
            )
        };
        let (Some(shown), true) = (shown, url.is_some() || title.is_some()) else {
            items.push(refuse("item"));
            continue;
        };
        let id = super::item_id(&shown);
        // Escaping can triple an id; one too long to be an external id is
        // delivered as a refusal, counted, and never stored.
        if id.len() > crate::adapter::MAX_EXTERNAL_ID_BYTES {
            items.push(refuse("id"));
            continue;
        }
        let at = raw
            .get("saved_at")
            .or_else(|| raw.get("created_at"))
            .and_then(time_of)
            .unwrap_or(0);
        let mut text = title.clone().unwrap_or_else(|| shown.clone());
        if let Some(url) = &url {
            text.push('\n');
            text.push_str(url);
        }
        if let Some(excerpt) = string(raw.get("excerpt")).or_else(|| string(raw.get("summary"))) {
            text.push_str("\n\n");
            text.push_str(&excerpt);
        }
        let parent_ok = id.len() <= MAX_PARENT_ID_BYTES;
        let mut parent = RawItem::new(
            id.clone(),
            UnixSeconds::new(at),
            json!({ "title": title, "text": text }),
        );
        if let Some(url) = url.filter(|url| url.len() <= MAX_LOCATOR_BYTES) {
            parent = parent.with_locator(url);
        }
        items.push(parent);
        if !parent_ok {
            continue;
        }
        let highlights = raw
            .get("highlights")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (n, highlight) in highlights.iter().take(MAX_HIGHLIGHTS).enumerate() {
            let Some(quote) = string(highlight.get("text")) else {
                continue;
            };
            let mut body = quote;
            if let Some(note) = string(highlight.get("note")) {
                body.push_str("\n\nNote: ");
                body.push_str(&note);
            }
            // A highlight is keyed by its own id (`#h<id>`) or, with no
            // usable id (none, or only control characters), by its position
            // (`#p<n>`). The two forms never meet, so a positional key cannot
            // collide with a highlight whose id is a number.
            let key = string(highlight.get("id"))
                .map(|raw| key_of(&raw))
                .filter(|key| !key.is_empty())
                .map_or_else(|| format!("p{}", n + 1), |key| format!("h{key}"));
            let at = highlight.get("created_at").and_then(time_of).unwrap_or(at);
            items.push(RawItem::new(
                format!("{id}#{key}"),
                UnixSeconds::new(at),
                json!({ "highlight_of": id, "text": body }),
            ));
        }
    }
    Ok(items)
}

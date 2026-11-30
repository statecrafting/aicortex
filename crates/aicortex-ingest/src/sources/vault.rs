//! The note vault (spec 031 B-5, D-8).
//!
//! A vault arrives as an uploaded bundle, never as a path on the server (B-1):
//! `{"vault": "notes", "files": [{"path": "a/b.md", "modified": ..., "content":
//! "..."}]}`, which a client packs from a directory of markdown. Each `.md`
//! file is one memory. Its front matter maps to typed fields (`title`, `kind`,
//! and the time of `modified`, `created` or `date`), and its `[[wiki links]]`
//! become `related_to` edges between concepts through [`WikiLinkExtractor`]
//! (017), which runs in the graph's extraction worker.
//!
//! A re-run reconciles: a file whose content changed supersedes the memory it
//! was imported as (030 B-4), and a file no longer in the bundle expires its
//! memory ([`crate::Reconciliation`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aicortex_graph::{
    EdgeProposal, EntityKind, Extraction, Extractor, KnownEntity, MentionProposal, ObjectProposal,
};
use aicortex_types::MemoryKind;
use rahi_types::UnixSeconds;
use serde_json::{Value, json};

use super::{Loaded, page_of, time_of};
use crate::adapter::{
    AdapterContext, AdapterError, AdapterResult, Author, BoxFuture, Candidate, Page, Probe,
    RawItem, Reconciliation, SourceAdapter, SourceId, SourceKind,
};
use crate::cursor::Cursor;
use crate::upload::Staging;

/// The name the adapter registers under.
pub const SOURCE: &str = "note-vault";

/// The most files of one vault read.
const MAX_FILES: usize = 50_000;

/// The longest vault-relative path, in bytes.
const MAX_PATH_BYTES: usize = 400;

/// The note vault adapter.
#[derive(Debug)]
pub struct Vault {
    staging: Arc<Staging>,
    loaded: Loaded,
}

impl Vault {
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

impl SourceAdapter for Vault {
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
                label: "note vault".to_owned(),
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

    fn reconcile(&self, ctx: &AdapterContext) -> Option<Reconciliation> {
        let items = self.items(ctx).ok()?;
        // The vault is named by the bundle, not by its first note: a bundle
        // with no notes left still reconciles, and expires every note the
        // vault had (D-8). A bundle that does not parse reconciles nothing.
        let vault = match items
            .first()
            .and_then(|item| item.payload.get("vault"))
            .and_then(Value::as_str)
        {
            Some(vault) => vault.to_owned(),
            None => {
                let (scope, id) = super::upload_of(ctx).ok()?;
                let bytes = super::blocking(|| self.staging.read(&scope, &id)).ok()?;
                vault_of(&serde_json::from_slice(&bytes).ok()?)?.to_owned()
            }
        };
        let prefix = format!("{vault}:");
        Some(Reconciliation {
            prefix,
            keep: items.iter().map(|item| item.external_id.clone()).collect(),
        })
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
            .ok_or_else(|| unmapped("a file that is not a note"))?;
        let kind = payload
            .get("kind")
            .and_then(Value::as_str)
            .and_then(|label| MemoryKind::all().into_iter().find(|k| k.label() == label))
            .unwrap_or(MemoryKind::Observation);
        let mut candidate = Candidate::new(kind, text).by(Author::User);
        if let Some(title) = payload.get("title").and_then(Value::as_str) {
            candidate = candidate.with_title(title);
        }
        Ok(candidate)
    }
}

/// One file of the bundle, as read.
struct File {
    path: String,
    modified: Option<u64>,
    content: String,
}

/// Every note of the bundle as an item, in path order. A path that cannot be a
/// note is delivered as a refusal so the run counts it.
fn items_of(bytes: &[u8]) -> AdapterResult<Vec<RawItem>> {
    let root: Value = serde_json::from_slice(bytes)
        .map_err(|_| AdapterError::Fatal("the upload is not a JSON vault bundle".to_owned()))?;
    let vault = vault_of(&root).ok_or_else(|| {
        AdapterError::Fatal("a vault bundle names its vault in a-z, 0-9, - _ .".to_owned())
    })?;
    let list = root
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| AdapterError::Fatal("the upload is not a vault bundle".to_owned()))?;
    let mut files: BTreeMap<String, File> = BTreeMap::new();
    let mut refused = Vec::new();
    for raw in list.iter().take(MAX_FILES) {
        let (Some(path), Some(content)) = (
            raw.get("path").and_then(Value::as_str),
            raw.get("content").and_then(Value::as_str),
        ) else {
            refused.push(refusal(vault, refused.len(), "file"));
            continue;
        };
        if !path.to_ascii_lowercase().ends_with(".md") {
            // An attachment or a config file: not a note, not counted.
            continue;
        }
        if !valid_path(path) {
            refused.push(refusal(vault, refused.len(), "path"));
            continue;
        }
        files.entry(path.to_owned()).or_insert_with(|| File {
            path: path.to_owned(),
            modified: raw.get("modified").and_then(time_of),
            content: content.to_owned(),
        });
    }
    let mut items: Vec<RawItem> = files.into_values().map(|file| note(vault, &file)).collect();
    items.extend(refused);
    Ok(items)
}

/// The vault a bundle names, when the name is one a vault may have.
fn vault_of(root: &Value) -> Option<&str> {
    root.get("vault")
        .and_then(Value::as_str)
        .filter(|name| valid_vault(name))
}

fn valid_vault(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

fn valid_path(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES
        && !path.starts_with('/')
        && !path.chars().any(char::is_control)
        && path.trim() == path
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn refusal(vault: &str, index: usize, why: &str) -> RawItem {
    RawItem::new(
        format!("{vault}:refused:{index}:{why}"),
        UnixSeconds::new(0),
        json!({ "refused": why, "vault": vault }),
    )
}

fn note(vault: &str, file: &File) -> RawItem {
    let (front, body) = front_matter(&file.content);
    let stem = file
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&file.path)
        .trim_end_matches(".md")
        .trim_end_matches(".MD")
        .to_owned();
    let title = front
        .get("title")
        .and_then(Front::first)
        .filter(|title| !title.is_empty())
        .unwrap_or(&stem)
        .to_owned();
    let text = if first_heading(body).is_some() {
        body.trim().to_owned()
    } else {
        format!("# {title}\n\n{}", body.trim())
    };
    let at = file
        .modified
        .or_else(|| {
            ["modified", "created", "date"].iter().find_map(|key| {
                front
                    .get(*key)
                    .and_then(Front::first)
                    .and_then(|t| time_of(&Value::String(t.to_owned())))
            })
        })
        .unwrap_or(0);
    let kind = front
        .get("kind")
        .or_else(|| front.get("type"))
        .and_then(Front::first)
        .map(str::to_owned);
    RawItem::new(
        format!("{vault}:{}", file.path),
        UnixSeconds::new(at),
        json!({
            "vault": vault,
            "path": file.path,
            "title": title,
            "kind": kind,
            "text": text,
        }),
    )
    .with_locator(file.path.clone())
}

/// A front matter value.
#[derive(Debug)]
enum Front {
    Text(String),
    List(Vec<String>),
}

impl Front {
    fn first(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text.as_str()),
            Self::List(list) => list.first().map(String::as_str),
        }
    }
}

/// The front matter of a note (a leading `---` block of `key: value` lines,
/// inline `[a, b]` lists and `- item` lists) and the rest of the file. A file
/// whose block never closes has no front matter.
fn front_matter(content: &str) -> (BTreeMap<String, Front>, &str) {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut front = BTreeMap::new();
    let Some(rest) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return (front, content);
    };
    let mut offset = 0;
    let mut open: Option<(String, Vec<String>)> = None;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed == "..." {
            if let Some((key, list)) = open.take() {
                front.insert(key, Front::List(list));
            }
            return (front, rest.get(offset..).unwrap_or(""));
        }
        if let Some(item) = trimmed.trim_start().strip_prefix("- ")
            && let Some((_, list)) = open.as_mut()
        {
            list.push(unquote(item));
            continue;
        }
        if let Some((key, list)) = open.take() {
            front.insert(key, Front::List(list));
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if key.is_empty() {
            continue;
        }
        if value.is_empty() {
            open = Some((key, Vec::new()));
        } else if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let list = inner
                .split(',')
                .map(unquote)
                .filter(|item| !item.is_empty())
                .collect();
            front.insert(key, Front::List(list));
        } else {
            front.insert(key, Front::Text(unquote(value)));
        }
    }
    (BTreeMap::new(), content)
}

fn unquote(text: &str) -> String {
    let text = text.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = text.strip_prefix(quote).and_then(|t| t.strip_suffix(quote)) {
            return inner.to_owned();
        }
    }
    text.to_owned()
}

/// Whether a note's lines are inside a fenced code block. A fence opens on
/// a line starting with three or more backticks or tildes and closes on a
/// line starting with at least as many of the same character, so a `~~~`
/// inside a backtick block (or the reverse) does not close it.
#[derive(Default)]
struct Fence(Option<(u8, usize)>);

impl Fence {
    /// Feed `line`; whether it was a fence line (opening or closing).
    fn at(&mut self, line: &str) -> bool {
        let line = line.trim_start();
        let Some(mark) = line.bytes().next().filter(|b| matches!(b, b'`' | b'~')) else {
            return false;
        };
        let run = line.bytes().take_while(|b| *b == mark).count();
        if run < 3 {
            return false;
        }
        match self.0 {
            None => {
                self.0 = Some((mark, run));
                true
            }
            Some((open, len)) if open == mark && run >= len => {
                self.0 = None;
                true
            }
            Some(_) => false,
        }
    }

    const fn open(&self) -> bool {
        self.0.is_some()
    }
}

/// The text of the first `# ` heading and its byte span.
fn first_heading(text: &str) -> Option<(usize, usize, &str)> {
    let mut offset = 0;
    let mut fence = Fence::default();
    for line in text.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim_end();
        if fence.at(line) || fence.open() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let title = rest.trim();
            if !title.is_empty() {
                let at = start + 2 + (rest.len() - rest.trim_start().len());
                return Some((at, at + title.len(), title));
            }
        }
    }
    None
}

/// The wiki links of a note: the target and the byte span of the whole
/// `[[...]]`. The target is the part before a `|` alias or a `#` heading; an
/// embed (`![[...]]`) and a link inside a fenced block are not links.
#[must_use]
pub fn wiki_links(text: &str) -> Vec<(String, usize, usize)> {
    let mut links = Vec::new();
    let mut offset = 0;
    let mut fence = Fence::default();
    for line in text.split_inclusive('\n') {
        let base = offset;
        offset += line.len();
        if fence.at(line) || fence.open() {
            continue;
        }
        let mut from = 0;
        while let Some(open) = line.get(from..).and_then(|rest| rest.find("[[")) {
            let open = from + open;
            let Some(close) = line.get(open + 2..).and_then(|rest| rest.find("]]")) else {
                break;
            };
            let close = open + 2 + close;
            from = close + 2;
            if line.get(..open).is_some_and(|before| before.ends_with('!')) {
                continue;
            }
            let inner = line.get(open + 2..close).unwrap_or("");
            let target = inner.split(['|', '#']).next().unwrap_or("").trim();
            if !target.is_empty() && !inner.contains("[[") {
                links.push((target.to_owned(), base + open, base + from));
            }
        }
    }
    links
}

/// Turns a note's wiki links into `related_to` edges (017 B-8): the note's
/// first heading is the subject, each link's target an object, all concepts.
/// Deterministic and local; the graph's worker runs it beside the default
/// extractor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WikiLinkExtractor;

impl WikiLinkExtractor {
    /// The recorded name.
    pub const NAME: &'static str = "wiki-links";
    /// The recorded version.
    pub const VERSION: u32 = 1;
}

impl Extractor for WikiLinkExtractor {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn version(&self) -> u32 {
        Self::VERSION
    }

    fn extract(&self, text: &str, _known: &[KnownEntity]) -> Extraction {
        let mut out = Extraction::default();
        let Some((start, end, title)) = first_heading(text) else {
            return out;
        };
        out.mentions.push(MentionProposal {
            surface: title.to_owned(),
            kind: EntityKind::Concept,
            start,
            end,
            confidence: 1000,
        });
        let mut linked = BTreeSet::new();
        for (target, from, to) in wiki_links(text) {
            if target.eq_ignore_ascii_case(title) {
                continue;
            }
            out.mentions.push(MentionProposal {
                surface: target.clone(),
                kind: EntityKind::Concept,
                start: from,
                end: to,
                confidence: 1000,
            });
            if linked.insert(target.to_lowercase()) {
                out.edges.push(EdgeProposal {
                    subject: title.to_owned(),
                    subject_kind: EntityKind::Concept,
                    predicate: "related_to".to_owned(),
                    object: ObjectProposal::Entity {
                        surface: target,
                        kind: EntityKind::Concept,
                    },
                    confidence: 1000,
                });
            }
        }
        out
    }
}

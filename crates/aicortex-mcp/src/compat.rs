//! What named clients need that the protocol does not say (B-7).
//!
//! A documented list, not folklore: each [`Quirk`] names the client, the
//! behavior observed or documented by its vendor, and what this crate does
//! about it. An entry with no client and no behavior does not belong here.
//!
//! The one structural accommodation is the `search` and `fetch` pair. A client
//! that requires exactly that pair reads one text block holding a JSON
//! document, so [`Shape::SearchFetch`] renders the same two tools that way, on
//! its own path ([`COMPAT_PATH`]) so the standard surface is untouched and the
//! tool list stays the seven of D-1. The rendering keeps spec 019: a title is
//! never taken from stored text (it is derived from the id), and the whole
//! framed response, framing statement and envelope, is the `text` member.

use serde_json::{Value, json};

/// Where the search and fetch shape is mounted, beside `/mcp`.
pub const COMPAT_PATH: &str = "/mcp/compat/search-fetch";

/// One documented accommodation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quirk {
    /// The client that needs it.
    pub client: &'static str,
    /// The behavior it has, and where that is documented.
    pub behavior: &'static str,
    /// What this crate does about it.
    pub accommodation: &'static str,
}

/// Every accommodation, one entry each.
pub const QUIRKS: [Quirk; 1] = [Quirk {
    client: "OpenAI ChatGPT connectors and deep research",
    behavior: "Documented by OpenAI for remote MCP servers: the server must expose a `search` \
tool taking one `query` string and a `fetch` tool taking one `id` string, each returning a single \
text content item whose text is a JSON document (`results` of `id`, `title`, `url` for search; \
`id`, `title`, `text`, `url`, `metadata` for fetch).",
    accommodation: "The same two tools served at COMPAT_PATH render their result as that \
document (Shape::SearchFetch), with the framed response as `text` and a title derived from the id.",
}];

/// How a tool result's text block is rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// The framed response, serialized as it is.
    Standard,
    /// The `search` and `fetch` document shape (see the module comment).
    SearchFetch,
}

impl Shape {
    /// The text block for `payload`, the API's answer to `tool`.
    ///
    /// Only an answered search or fetch has a document of its own. Any other
    /// tool's answer, and a refusal, is the payload as it is.
    #[must_use]
    pub fn text(self, tool: &str, payload: &Value, is_error: bool) -> String {
        match (self, tool) {
            (Self::SearchFetch, "search") if !is_error => search_text(payload),
            (Self::SearchFetch, "fetch") if !is_error => fetch_text(payload),
            _ => payload.to_string(),
        }
    }
}

/// The URL a memory is cited by: its id, in this server's own scheme.
fn url(id: &str) -> String {
    format!("aicortex://memory/{id}")
}

/// A title that is derived from the id and never from stored text (019 B-6).
fn title(id: &str) -> String {
    format!("Memory {id}")
}

/// The ids of the entries under `member`, which are bare identifiers by 019
/// B-6.
fn ids<'a>(payload: &'a Value, member: &str) -> impl Iterator<Item = &'a str> {
    payload
        .get(member)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("id").and_then(Value::as_str))
}

/// The document of a search: what it found, best first, by id. The content is
/// read with a fetch.
fn search_text(payload: &Value) -> String {
    let results: Vec<Value> = ids(payload, "hits")
        .map(|id| json!({ "id": id, "title": title(id), "url": url(id) }))
        .collect();
    json!({ "results": results }).to_string()
}

/// The document of a fetch. `text` is the whole framed response serialized, so
/// the framing statement precedes the envelope inside it.
fn fetch_text(payload: &Value) -> String {
    let Some(id) = ids(payload, "items").next() else {
        return payload.to_string();
    };
    json!({
        "id": id,
        "title": title(id),
        "text": payload.to_string(),
        "url": url(id),
        "metadata": { "framing_version": payload.get("framing_version") },
    })
    .to_string()
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_quirk_names_its_client_and_behavior() {
        for quirk in QUIRKS {
            assert!(!quirk.client.is_empty() && !quirk.behavior.is_empty());
            assert!(!quirk.accommodation.is_empty());
        }
    }

    #[test]
    fn a_single_item_renders_as_a_fetch_document_with_a_derived_title() {
        let payload = json!({
            "framing": "frame",
            "framing_version": 1,
            "memories": [],
            "items": [{ "id": "abc" }],
        });
        let text = Shape::SearchFetch.text("fetch", &payload, false);
        let document: Value = serde_json::from_str(&text).expect("a document");
        assert_eq!(document["id"], "abc");
        assert_eq!(document["title"], "Memory abc");
        assert_eq!(document["url"], "aicortex://memory/abc");
        let inner: Value = serde_json::from_str(document["text"].as_str().expect("text"))
            .expect("the framed response");
        assert_eq!(inner, payload);
    }

    #[test]
    fn hits_render_as_search_results_in_their_order() {
        let payload = json!({ "hits": [{ "id": "b" }, { "id": "a" }] });
        let text = Shape::SearchFetch.text("search", &payload, false);
        let document: Value = serde_json::from_str(&text).expect("a document");
        assert_eq!(document["results"][0]["title"], "Memory b");
        assert_eq!(document["results"][1]["id"], "a");
        assert_eq!(document["results"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn a_refusal_is_rendered_whole() {
        let refusal = json!({ "code": "not_found" });
        for tool in ["search", "fetch"] {
            let text = Shape::SearchFetch.text(tool, &refusal, true);
            assert_eq!(text, refusal.to_string(), "{tool}");
        }
    }
}

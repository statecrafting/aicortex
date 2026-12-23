//! The reader (spec 042 B-2, FR-003): every export of the writer's tests goes
//! through it, and each refusal has a test on an archive written by hand from
//! `format.md`.

use std::io::{Cursor, Read};

use aicortex_ingest::portable::read::{
    MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_LINE_BYTES, MAX_MANIFEST_BYTES, MAX_TRAILER_BYTES, Position,
    ReadError, Record, Verified, verify,
};
use aicortex_ingest::portable::{
    ClaimRecord, ClaimRelationRecord, ClaimRetractionRecord, ContradictionRecord, EdgeRecord,
    EmbeddingRecord, EntityMergeRecord, EntityRecord, LifecycleRecord, Manifest, MemoryRecord,
    MentionRecord, ProvenanceRecord,
};
use serde::Serialize;
use serde_json::{Value as Json, json};

use super::{Archive, KINDS, sha256};

/// Every record of one kind, as the lines the reader's values write again.
fn lines<T: Record + Serialize>(archive: &Verified, bytes: &[u8], into: &mut Vec<String>) {
    for item in archive.records::<T, _>(Cursor::new(bytes), Position::default()) {
        into.push(serde_json::to_string(&item.unwrap().1).unwrap());
    }
}

/// What the writer wrote, the reader verifies and yields, byte for byte.
pub fn round_trips(bytes: &[u8], written: &Manifest) {
    let archive = verify(bytes).unwrap();
    assert_eq!(archive.manifest(), written);
    let hand = Archive::read(bytes);
    for kind in KINDS {
        let mut read = Vec::new();
        let into = &mut read;
        match kind {
            "memories" => lines::<MemoryRecord>(&archive, bytes, into),
            "provenance" => lines::<ProvenanceRecord>(&archive, bytes, into),
            "lifecycle" => lines::<LifecycleRecord>(&archive, bytes, into),
            "entities" => lines::<EntityRecord>(&archive, bytes, into),
            "entity_merges" => lines::<EntityMergeRecord>(&archive, bytes, into),
            "mentions" => lines::<MentionRecord>(&archive, bytes, into),
            "edges" => lines::<EdgeRecord>(&archive, bytes, into),
            "contradictions" => lines::<ContradictionRecord>(&archive, bytes, into),
            "claims" => lines::<ClaimRecord>(&archive, bytes, into),
            "claim_relations" => lines::<ClaimRelationRecord>(&archive, bytes, into),
            "claim_retractions" => lines::<ClaimRetractionRecord>(&archive, bytes, into),
            "embeddings" => lines::<EmbeddingRecord>(&archive, bytes, into),
            other => panic!("unknown kind {other}"),
        }
        let stored: Vec<String> = hand
            .paths
            .iter()
            .filter(|path| path.starts_with(&format!("{kind}/")) && path.ends_with(".ndjson"))
            .flat_map(|path| std::str::from_utf8(&hand.files[path]).unwrap().lines())
            .map(str::to_owned)
            .collect();
        assert_eq!(read, stored, "{kind}");
    }
    for (path, content) in &hand.files {
        if let Some(number) = path
            .strip_prefix("embeddings/")
            .and_then(|file| file.strip_suffix(".f32"))
        {
            let number = number.parse().unwrap();
            let vectors = archive.vectors(Cursor::new(bytes), number).unwrap();
            assert_eq!(vectors.as_ref(), Some(content), "{path}");
        }
    }
}

pub type Files = Vec<(String, Vec<u8>)>;

fn memory(id: &str) -> Json {
    json!({"schema_version": 1, "id": id, "kind": "fact", "status": "active", "created": 1,
        "updated": 1, "origin_erased": false, "history_truncated": false, "text": "SECRET"})
}

pub fn ndjson(records: &[Json]) -> Vec<u8> {
    records
        .iter()
        .flat_map(|record| format!("{record}\n").into_bytes())
        .collect()
}

pub fn file(path: &str, bytes: Vec<u8>) -> (String, Vec<u8>) {
    (path.to_owned(), bytes)
}

fn two_files() -> Files {
    vec![
        file(
            "memories/000001.ndjson",
            ndjson(&[memory("a"), memory("b")]),
        ),
        file("memories/000002.ndjson", ndjson(&[memory("c")])),
    ]
}

/// The manifest `format.md` asks for over `files`.
fn manifest(files: &Files) -> Json {
    let mut counts: serde_json::Map<String, Json> = KINDS
        .iter()
        .map(|kind| ((*kind).to_owned(), 0.into()))
        .collect();
    let mut list = String::new();
    let mut entries = Vec::new();
    for (path, bytes) in files {
        let (directory, name) = path.split_once('/').unwrap();
        let newlines = bytes.iter().filter(|byte| **byte == b'\n').count();
        let (kind, records) = if name.ends_with(".f32") {
            ("embedding_vectors", bytes.len() / 8)
        } else {
            let held = counts.get(directory).and_then(Json::as_u64);
            if let Some(held) = held {
                counts.insert(directory.to_owned(), (held + newlines as u64).into());
            }
            (directory, newlines)
        };
        let digest = sha256(bytes);
        list.push_str(&format!("{digest}  {path}\n"));
        entries.push(json!({"path": path, "kind": kind, "records": records,
            "bytes": bytes.len(), "sha256": digest}));
    }
    json!({"format": "aicortex-archive", "format_version": "1.0",
        "produced_by": {"name": "hand", "version": "0"}, "exported_at": 1,
        "scope": {"owner": "alice", "kind": "personal"}, "counts": counts, "files": entries,
        "content_digest": sha256(list.as_bytes())})
}

/// One tar entry with `name` written into the header as it is.
fn entry(out: &mut Vec<u8>, name: &str, kind: tar::EntryType, size: u64, content: &[u8]) {
    let mut header = tar::Header::new_ustar();
    header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    header.set_entry_type(kind);
    header.set_size(size);
    header.set_cksum();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(content);
    out.resize(out.len().next_multiple_of(512), 0);
}

fn plain(out: &mut Vec<u8>, name: &str, content: &[u8]) {
    entry(
        out,
        name,
        tar::EntryType::Regular,
        content.len() as u64,
        content,
    );
}

fn archive_of(files: &Files, manifest: &Json) -> Vec<u8> {
    let mut out = Vec::new();
    for (path, bytes) in files {
        plain(&mut out, path, bytes);
    }
    plain(&mut out, "manifest.json", manifest.to_string().as_bytes());
    out.resize(out.len() + 1024, 0);
    out
}

pub fn good(files: &Files) -> Vec<u8> {
    archive_of(files, &manifest(files))
}

fn refusal(bytes: &[u8]) -> ReadError {
    let error = verify(bytes).map(|_| ()).unwrap_err();
    let shown = error.to_string();
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(shown.chars().all(|c| !c.is_control()), "{shown}");
    error
}

/// The refusal of the good two files with the manifest changed.
fn altered(change: impl FnOnce(&mut Json)) -> ReadError {
    let files = two_files();
    let mut manifest = manifest(&files);
    change(&mut manifest);
    refusal(&archive_of(&files, &manifest))
}

fn ids(archive: &Verified, bytes: &[u8], from: Position) -> Vec<(Position, String)> {
    archive
        .records::<MemoryRecord, _>(Cursor::new(bytes), from)
        .map(|item| item.map(|(at, record)| (at, record.id)).unwrap())
        .collect()
}

#[test]
fn records_come_in_order_and_resume_after_any_one() {
    let bytes = good(&two_files());
    let archive = verify(&bytes[..]).unwrap();
    let all = ids(&archive, &bytes, Position::default());
    let names: Vec<&str> = all.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(names, ["a", "b", "c"]);
    for (index, (at, _)) in all.iter().enumerate() {
        assert_eq!(ids(&archive, &bytes, *at), all[index + 1..], "after {at:?}");
    }
}

#[test]
fn a_copy_that_changed_after_verification_is_refused() {
    let bytes = good(&two_files());
    let archive = verify(&bytes[..]).unwrap();
    let mut changed = bytes.clone();
    let at = changed.windows(6).position(|w| w == b"SECRET").unwrap();
    changed[at] = b'X';
    let mut records = archive.records::<MemoryRecord, _>(Cursor::new(changed), Position::default());
    let error = records.next().unwrap().unwrap_err();
    assert!(matches!(error, ReadError::DigestMismatch { .. }), "{error}");
    assert!(records.next().is_none());
}

#[test]
fn fr003_an_unknown_major_is_refused_and_unknown_additions_are_read() {
    let error = altered(|manifest| {
        manifest["format_version"] = "2.0".into();
        manifest["files"] = "a later shape".into();
    });
    assert_eq!(error, ReadError::UnknownMajor { major: 2 });
    assert!(error.to_string().contains("major version 2"), "{error}");
    // The version is judged before records this build cannot read.
    let files = vec![file("memories/000001.ndjson", ndjson(&[json!({"new": 1})]))];
    let mut later = manifest(&files);
    later["format_version"] = "2.0".into();
    let error = refusal(&archive_of(&files, &later));
    assert_eq!(error, ReadError::UnknownMajor { major: 2 });

    let mut record = memory("a");
    record["mood"] = "new".into();
    record["status"] = "a new value".into();
    record["schema_version"] = 2.into();
    let files = vec![
        file("memories/000001.ndjson", ndjson(&[record])),
        file("moods/000001.ndjson", b"not looked at\n".to_vec()),
        file("memories/000001.idx", b"nor this".to_vec()),
    ];
    let mut later = manifest(&files);
    later["format_version"] = "1.7".into();
    later["mood"] = json!({"of": "the archive"});
    later["counts"]["moods"] = 1.into();
    let bytes = archive_of(&files, &later);
    let archive = verify(&bytes[..]).unwrap();
    assert_eq!(ids(&archive, &bytes, Position::default()).len(), 1);
}

/// A good archive with one more entry ahead of its manifest.
fn with_entry(name: &str, kind: tar::EntryType) -> ReadError {
    let mut bytes = Vec::new();
    entry(&mut bytes, name, kind, 0, b"");
    bytes.extend(good(&two_files()));
    refusal(&bytes)
}

#[test]
fn an_absolute_path_is_refused() {
    let error = with_entry("/etc/passwd", tar::EntryType::Regular);
    assert!(matches!(error, ReadError::AbsolutePath { .. }), "{error}");
}

#[test]
fn a_parent_component_is_refused() {
    let error = with_entry("memories/../../x", tar::EntryType::Regular);
    assert!(
        matches!(error, ReadError::ParentComponent { .. }),
        "{error}"
    );
}

#[test]
fn links_and_other_entries_are_refused() {
    let name = "memories/000009.ndjson";
    let error = with_entry(name, tar::EntryType::Symlink);
    assert!(matches!(error, ReadError::Symlink { .. }), "{error}");
    let error = with_entry(name, tar::EntryType::Link);
    assert!(matches!(error, ReadError::HardLink { .. }), "{error}");
    for kind in [
        tar::EntryType::Directory,
        tar::EntryType::Fifo,
        tar::EntryType::Char,
        tar::EntryType::Continuous,
        tar::EntryType::GNUSparse,
        tar::EntryType::GNULongName,
        tar::EntryType::XHeader,
        tar::EntryType::XGlobalHeader,
    ] {
        let error = with_entry(name, kind);
        assert!(
            matches!(error, ReadError::NotAFile { .. }),
            "{kind:?}: {error}"
        );
    }
}

#[test]
fn a_duplicate_path_is_refused() {
    let mut files = two_files();
    files.push(files[0].clone());
    let error = refusal(&good(&files));
    assert!(matches!(error, ReadError::Duplicate { .. }), "{error}");
}

#[test]
fn a_path_the_format_does_not_define_is_refused_and_shown_safely() {
    for name in [
        "notes.txt",
        "./memories/000001.ndjson",
        "memories/1.ndjson",
        "memories/0000001.ndjson",
        "memories/000000.ndjson",
        "a/b/000001.ndjson",
        "Memories/000001.ndjson",
        "memories\\000001.ndjson",
        "bad\u{1b}[31m\nname",
    ] {
        let error = with_entry(name, tar::EntryType::Regular);
        assert!(
            matches!(error, ReadError::UndefinedPath { .. }),
            "{name}: {error}"
        );
    }
}

#[test]
fn entries_lines_and_their_number_are_bounded() {
    for (name, size) in [
        ("memories/000001.ndjson", MAX_ENTRY_BYTES + 1),
        ("manifest.json", MAX_MANIFEST_BYTES + 1),
    ] {
        let mut bytes = Vec::new();
        entry(&mut bytes, name, tar::EntryType::Regular, size, b"");
        let error = refusal(&bytes);
        assert!(matches!(error, ReadError::EntryTooLarge { .. }), "{error}");
    }
    let long = vec![b'S'; MAX_LINE_BYTES + 1];
    let error = refusal(&good(&vec![file("memories/000001.ndjson", long)]));
    assert!(
        matches!(error, ReadError::LineTooLong { line: 1, .. }),
        "{error}"
    );
    let mut bytes = Vec::new();
    for number in 1..=MAX_ENTRIES + 1 {
        plain(&mut bytes, &format!("later/{number:06}.bin"), b"");
    }
    assert_eq!(refusal(&bytes), ReadError::TooManyEntries {});
}

#[test]
fn a_stream_without_a_whole_manifest_is_incomplete() {
    let bytes = good(&two_files());
    let manifest = bytes
        .windows(13)
        .position(|w| w == b"manifest.json")
        .unwrap();
    let cuts = [0, 100, 512, 600, manifest, manifest + 100, manifest + 600];
    for cut in cuts {
        assert_eq!(
            refusal(&bytes[..cut]),
            ReadError::Incomplete {},
            "cut at {cut}"
        );
    }
    let mut ended = bytes[..manifest].to_vec();
    ended.resize(ended.len() + 1024, 0);
    assert_eq!(refusal(&ended), ReadError::Incomplete {});
}

#[test]
fn anything_after_the_manifest_is_refused() {
    let bytes = good(&two_files());
    let mut entry_after = bytes[..bytes.len() - 1024].to_vec();
    plain(&mut entry_after, "memories/000003.ndjson", b"");
    assert_eq!(refusal(&entry_after), ReadError::AfterManifest {});
    let mut twice = bytes.clone();
    twice.extend_from_slice(&bytes);
    assert_eq!(refusal(&twice), ReadError::AfterManifest {});
    let mut padded = bytes;
    padded.resize(padded.len() + MAX_TRAILER_BYTES as usize, 0);
    assert_eq!(refusal(&padded), ReadError::AfterManifest {});
}

#[test]
fn bytes_that_are_not_tar_and_a_source_that_fails_say_so() {
    assert_eq!(refusal(&[b'x'; 1024]), ReadError::Malformed {});
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
    }
    let kind = std::io::ErrorKind::PermissionDenied;
    assert_eq!(verify(Broken).unwrap_err(), ReadError::Io { kind });
}

#[test]
fn a_file_listed_and_absent_or_present_and_unlisted_is_refused() {
    let files = two_files();
    let error = refusal(&archive_of(&files[..1].to_vec(), &manifest(&files)));
    assert!(matches!(error, ReadError::Missing { .. }), "{error}");
    let error = refusal(&archive_of(&files, &manifest(&files[..1].to_vec())));
    assert!(matches!(error, ReadError::Unlisted { .. }), "{error}");
}

#[test]
fn a_count_or_digest_that_does_not_match_is_refused() {
    for change in [
        (|m| m["files"][0]["records"] = 3.into()) as fn(&mut Json),
        |m| m["files"][0]["bytes"] = 3.into(),
        |m| m["counts"]["memories"] = 4.into(),
        |m| m["counts"]["edges"] = 1.into(),
    ] {
        let error = altered(change);
        assert!(matches!(error, ReadError::CountMismatch { .. }), "{error}");
    }
    for change in [
        (|m| m["files"][0]["sha256"] = "0".into()) as fn(&mut Json),
        |m| m["content_digest"] = "0".into(),
    ] {
        let error = altered(change);
        assert!(matches!(error, ReadError::DigestMismatch { .. }), "{error}");
    }
}

#[test]
fn a_manifest_that_is_not_one_is_refused_without_quoting_it() {
    for change in [
        (|m| m["format"] = "SECRET".into()) as fn(&mut Json),
        |m| m["format_version"] = "SECRET".into(),
        |m| m["exported_at"] = "SECRET".into(),
        |m| m["files"][0]["kind"] = "edges".into(),
        |m| m["files"].as_array_mut().unwrap().reverse(),
        |m| {
            let first = m["files"][0].clone();
            m["files"].as_array_mut().unwrap().push(first);
        },
    ] {
        let error = altered(change);
        assert!(matches!(error, ReadError::BadManifest { .. }), "{error}");
    }
}

#[test]
fn a_line_that_is_not_a_record_is_refused_by_its_place() {
    let mut wrong = memory("a");
    wrong["created"] = "SECRET".into();
    let mut unversioned = memory("a");
    unversioned["schema_version"] = 0.into();
    let mut unended = ndjson(&[memory("a"), memory("b")]);
    unended.pop();
    let lines = [
        ndjson(&[memory("a"), wrong]),
        ndjson(&[memory("a"), unversioned]),
        unended,
        [ndjson(&[memory("a")]), b"\n".to_vec()].concat(),
    ];
    for content in lines {
        let error = refusal(&good(&vec![file("memories/000001.ndjson", content)]));
        assert!(
            matches!(error, ReadError::BadRecord { line: 2, .. }),
            "{error}"
        );
    }
}

#[test]
fn vector_files_pair_with_their_lines_and_name_the_manifests_model() {
    let line = json!({"schema_version": 1, "memory_id": "a", "chunk": 0, "start": 0, "end": 1,
        "model_id": "m", "revision": 1, "dims": 2, "normalized": true});
    let lines = file(
        "embeddings/000001.ndjson",
        ndjson(std::slice::from_ref(&line)),
    );
    let vectors = file("embeddings/000001.f32", vec![0; 8]);
    let model = json!({"model_id": "m", "revision": 1, "dims": 2, "normalized": true,
        "encoding": "f32-le"});
    let with = |files: Files, model: &Json| {
        let mut manifest = manifest(&files);
        manifest["embeddings"] = model.clone();
        archive_of(&files, &manifest)
    };
    let both = vec![lines.clone(), vectors.clone()];
    verify(&with(both.clone(), &model)[..]).unwrap();
    for alone in [lines.clone(), vectors] {
        let error = refusal(&with(vec![alone], &model));
        assert!(matches!(error, ReadError::Missing { .. }), "{error}");
    }
    let short = vec![lines.clone(), file("embeddings/000001.f32", vec![0; 4])];
    let error = refusal(&with(short, &model));
    assert!(matches!(error, ReadError::CountMismatch { .. }), "{error}");
    let mut other = model.clone();
    other["model_id"] = "another".into();
    for bytes in [with(both.clone(), &other), good(&both)] {
        let error = refusal(&bytes);
        assert!(matches!(error, ReadError::BadManifest { .. }), "{error}");
    }
}

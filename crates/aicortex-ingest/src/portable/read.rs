//! Reading and verifying an archive (spec 042 B-1, B-2, FR-003, D-14 to D-16).
//!
//! An archive is input anyone can write, and its manifest comes last, so
//! nothing before the end can be believed. Reading is therefore two passes:
//!
//! 1. [`verify`] reads the whole stream once, holding one line and the
//!    manifest at most, and yields no record. It returns a [`Verified`] only
//!    when everything `format.md` says about the archive holds.
//! 2. [`Verified::records`] reads one kind of record from a seekable copy of
//!    the same archive, in file number order and then line order. Each file is
//!    checked against its verified digest before a record of it is yielded, so
//!    a copy that changed after the first pass is refused. A [`Position`] says
//!    where to resume; it holds for every archive with the same
//!    `content_digest`.
//!
//! Only [`verify`] makes a [`Verified`], so a record cannot be had from an
//! archive that was not verified to its end. Verified means whole and
//! well-formed, never true: what a record says stays a claim (`format.md`).
//!
//! Nothing is written to any path, and no error repeats what a record says.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::marker::PhantomData;

use ring::digest::{Context, SHA256, digest};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::coordination::KINDS as SECTION;
use super::export::hex;
use super::{
    ClaimRecord, ClaimRelationRecord, ClaimRetractionRecord, ContradictionRecord,
    CoordinationEventRecord, CoordinationFindingRecord, CoordinationRequestRecord,
    CoordinationSettlementRecord, EdgeRecord, EmbeddingRecord, EntityMergeRecord, EntityRecord,
    FORMAT_NAME, FORMAT_VERSION, Kind, LifecycleRecord, MANIFEST_PATH, Manifest, MemoryRecord,
    MentionRecord, ProvenanceRecord,
};

/// The longest line of an `.ndjson` file that is read.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// The largest file of an archive: what the second pass holds at once.
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// The largest `manifest.json`.
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
/// The most files an archive may have, its manifest aside.
pub const MAX_ENTRIES: usize = 65_536;
/// The most zero bytes that may follow the manifest: the end of a tar stream
/// and the padding to its record size.
pub const MAX_TRAILER_BYTES: u64 = 1024 * 1024;

/// A path out of an archive, made safe to show: at most 100 characters, each
/// printable ASCII.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownPath(String);

impl ShownPath {
    fn new(path: &[u8]) -> Self {
        let shown = path.iter().take(100).map(|byte| match byte {
            b' '..=b'~' => char::from(*byte),
            _ => '?',
        });
        Self(shown.collect())
    }
}

impl fmt::Display for ShownPath {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

/// Declare the refusals, each with its message.
macro_rules! refusals {
    ($($(#[$meta:meta])* $name:ident { $($field:ident: $ty:ty),* } => $message:literal,)*) => {
        /// Why an archive was not read.
        #[derive(Clone, Debug, PartialEq, Eq)]
        #[allow(missing_docs, reason = "each variant is documented; its fields are its message's")]
        pub enum ReadError { $($(#[$meta])* $name { $($field: $ty),* },)* }

        impl fmt::Display for ReadError {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self { $(Self::$name { $($field),* } => write!(out, $message),)* }
            }
        }
    };
}

refusals! {
    /// The source could not be read.
    Io { kind: io::ErrorKind } => "the archive could not be read: {kind}",
    /// Not a tar header where one belongs.
    Malformed {} => "the archive is not a readable tar stream",
    /// The stream ended without a manifest.
    Incomplete {} => "the archive is incomplete: it ends before its manifest",
    /// An entry at an absolute path.
    AbsolutePath { path: ShownPath } => "{path}: an absolute path",
    /// An entry that climbs out of the archive.
    ParentComponent { path: ShownPath } => "{path}: a path with a `..` component",
    /// A symbolic link.
    Symlink { path: ShownPath } => "{path}: a symbolic link",
    /// A hard link.
    HardLink { path: ShownPath } => "{path}: a hard link",
    /// A directory, device, pipe, extension header, or other entry.
    NotAFile { path: ShownPath } => "{path}: not a plain file",
    /// The same path twice.
    Duplicate { path: ShownPath } => "{path}: in the archive twice",
    /// A path that is neither the manifest nor `<directory>/<number>.<extension>`.
    UndefinedPath { path: ShownPath } => "{path}: not a path of the format",
    /// A file over [`MAX_ENTRY_BYTES`], or a manifest over [`MAX_MANIFEST_BYTES`].
    EntryTooLarge { path: ShownPath } => "{path}: larger than a reader accepts",
    /// More than [`MAX_ENTRIES`] files.
    TooManyEntries {} => "the archive has more files than a reader accepts",
    /// A line over [`MAX_LINE_BYTES`].
    LineTooLong { path: ShownPath, line: u64 } => "{path} line {line}: longer than a reader accepts",
    /// Something other than the end of the stream follows the manifest.
    AfterManifest {} => "the archive goes on after its manifest",
    /// A manifest that is not one, or that contradicts itself.
    BadManifest { reason: &'static str } => "manifest.json: {reason}",
    /// A format this build does not know (B-2).
    UnknownMajor { major: u64 } =>
        "the archive is of format major version {major}, and this build reads only {FORMAT_VERSION}",
    /// Listed by the manifest and not in the archive.
    Missing { path: ShownPath } => "{path}: listed in the manifest and not in the archive",
    /// In the archive and not listed by the manifest.
    Unlisted { path: ShownPath } => "{path}: in the archive and not listed in the manifest",
    /// A number of records, vectors, or bytes that is not what is there.
    CountMismatch { what: ShownPath } => "{what}: the count does not match the manifest",
    /// A file or the content digest that is not what is there.
    DigestMismatch { what: ShownPath } => "{what}: the digest does not match the manifest",
    /// A line that is not a record of its file's kind.
    BadRecord { path: ShownPath, line: u64, reason: &'static str } => "{path} line {line}: {reason}",
}

impl std::error::Error for ReadError {}

mod sealed {
    pub trait Sealed {
        fn schema_version(&self) -> u16;
    }
}

/// A record type of the archive, and the kind it is read from.
pub trait Record: DeserializeOwned + sealed::Sealed {
    /// The kind.
    const KIND: Kind;
}

macro_rules! record_kinds {
    ($($name:ty => $kind:ident,)*) => {$(
        impl sealed::Sealed for $name {
            fn schema_version(&self) -> u16 {
                self.schema_version
            }
        }
        impl Record for $name {
            const KIND: Kind = Kind::$kind;
        }
    )*};
}

record_kinds! {
    MentionRecord => Mentions,
    EdgeRecord => Edges,
    ContradictionRecord => Contradictions,
    EntityMergeRecord => EntityMerges,
    EntityRecord => Entities,
    ClaimRelationRecord => ClaimRelations,
    ClaimRetractionRecord => ClaimRetractions,
    ClaimRecord => Claims,
    EmbeddingRecord => Embeddings,
    ProvenanceRecord => Provenance,
    LifecycleRecord => Lifecycle,
    MemoryRecord => Memories,
    CoordinationSettlementRecord => CoordinationSettlements,
    CoordinationFindingRecord => CoordinationFindings,
    CoordinationEventRecord => CoordinationEvents,
    CoordinationRequestRecord => CoordinationRequests,
}

/// Where one file's content is, and what was verified of it.
#[derive(Clone, Debug)]
struct Stored {
    path: String,
    offset: u64,
    bytes: u64,
    sha256: String,
}

/// What a path of the format names.
#[derive(Clone, Copy)]
enum Named {
    Records(Kind, u32),
    Vectors(u32),
    /// A file kind of a later minor version: verified, and never yielded.
    Unknown,
}

/// The model the lines of the vector files name.
type Model = (String, u32, u32, bool);

/// What the first pass found in one file.
struct Seen {
    named: Named,
    stored: Stored,
    lines: u64,
}

#[derive(Default)]
struct Pass {
    seen: Vec<Seen>,
    paths: BTreeSet<String>,
    model: Option<Model>,
    mixed_models: bool,
    /// The first record that did not read. It waits for the manifest, so that
    /// an archive of another major version is refused as that.
    bad_record: Option<ReadError>,
}

/// An archive that was read to its end and held: see the module's words on
/// what that does and does not say.
#[derive(Debug)]
pub struct Verified {
    manifest: Manifest,
    records: BTreeMap<(Kind, u32), Stored>,
    vectors: BTreeMap<u32, Stored>,
}

/// The source, remembering how it failed, which the tar reader does not say.
struct Source<R> {
    inner: R,
    failed: Option<io::ErrorKind>,
    ended: bool,
}

impl<R: Read> Read for Source<R> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        match self.inner.read(into) {
            Ok(read) => {
                self.ended |= read == 0 && !into.is_empty();
                Ok(read)
            }
            Err(error) => {
                if error.kind() != io::ErrorKind::Interrupted {
                    self.failed = Some(error.kind());
                }
                Err(error)
            }
        }
    }
}

impl<R> Source<R> {
    fn fault(&self) -> ReadError {
        match self.failed {
            Some(kind) => ReadError::Io { kind },
            None if self.ended => ReadError::Incomplete {},
            None => ReadError::Malformed {},
        }
    }
}

/// Read a whole archive and say whether it holds (the first pass).
///
/// # Errors
///
/// The first [`ReadError`] found. The archive is then of no use as a whole:
/// there is no partial result.
pub fn verify(reader: impl Read) -> Result<Verified, ReadError> {
    let mut source = Source {
        inner: reader,
        failed: None,
        ended: false,
    };
    let mut pass = Pass::default();
    let (manifest, padding) = read_entries(&mut source, &mut pass)?;
    end_of_stream(&mut source, padding)?;
    pass.check(&manifest)
}

/// Why the entries stopped before the manifest was read.
enum Stop {
    /// Something the archive holds is refused.
    Refused(ReadError),
    /// The entries ended.
    Ended,
    /// The stream broke; the source knows how.
    Broken,
}

impl From<ReadError> for Stop {
    fn from(error: ReadError) -> Self {
        Self::Refused(error)
    }
}

/// Every entry up to and with the manifest: its bytes, and the length of the
/// padding that follows them.
fn read_entries(
    source: &mut Source<impl Read>,
    pass: &mut Pass,
) -> Result<(Vec<u8>, u64), ReadError> {
    let stopped = next_entries(&mut tar::Archive::new(&mut *source), pass);
    stopped.map_err(|stop| match stop {
        Stop::Refused(error) => error,
        Stop::Ended if source.failed.is_none() => ReadError::Incomplete {},
        Stop::Ended | Stop::Broken => source.fault(),
    })
}

fn next_entries(
    tar: &mut tar::Archive<impl Read>,
    pass: &mut Pass,
) -> Result<(Vec<u8>, u64), Stop> {
    // Raw, so that the reader never acts on a long name or a PAX header, which
    // would let an archive rename or resize an entry and hold memory for it.
    let mut entries = tar.entries().map_err(|_| Stop::Broken)?.raw(true);
    loop {
        let mut entry = entries
            .next()
            .ok_or(Stop::Ended)?
            .map_err(|_| Stop::Broken)?;
        let raw = entry.path_bytes().into_owned();
        let shown = ShownPath::new(&raw);
        if raw.first() == Some(&b'/') {
            return Err(ReadError::AbsolutePath { path: shown }.into());
        }
        if raw.split(|byte| *byte == b'/').any(|part| part == b"..") {
            return Err(ReadError::ParentComponent { path: shown }.into());
        }
        match entry.header().entry_type() {
            tar::EntryType::Regular => {}
            tar::EntryType::Symlink => return Err(ReadError::Symlink { path: shown }.into()),
            tar::EntryType::Link => return Err(ReadError::HardLink { path: shown }.into()),
            _ => return Err(ReadError::NotAFile { path: shown }.into()),
        }
        let size = entry.size();
        let path = String::from_utf8(raw).ok();
        if path.as_deref() == Some(MANIFEST_PATH) {
            if size > MAX_MANIFEST_BYTES {
                return Err(ReadError::EntryTooLarge { path: shown }.into());
            }
            let mut bytes = Vec::new();
            let read = entry.read_to_end(&mut bytes);
            if read.is_err() || bytes.len() as u64 != size {
                return Err(Stop::Broken);
            }
            return Ok((bytes, size.next_multiple_of(512) - size));
        }
        let Some((path, named)) = path.and_then(|path| named(&path).map(|named| (path, named)))
        else {
            return Err(ReadError::UndefinedPath { path: shown }.into());
        };
        if !pass.paths.insert(path.clone()) {
            return Err(ReadError::Duplicate { path: shown }.into());
        }
        if pass.seen.len() >= MAX_ENTRIES {
            return Err(ReadError::TooManyEntries {}.into());
        }
        if size > MAX_ENTRY_BYTES {
            return Err(ReadError::EntryTooLarge { path: shown }.into());
        }
        let offset = entry.raw_file_position();
        let file = pass.file(&mut entry, named, &shown);
        match file {
            Ok((bytes, sha256, lines)) if bytes == size => pass.seen.push(Seen {
                named,
                stored: Stored {
                    path,
                    offset,
                    bytes,
                    sha256,
                },
                lines,
            }),
            Err(error @ ReadError::LineTooLong { .. }) => return Err(error.into()),
            _ => return Err(Stop::Broken),
        }
    }
}

/// What follows the manifest is the end of a tar stream: zeros, and few.
fn end_of_stream(source: &mut Source<impl Read>, padding: u64) -> Result<(), ReadError> {
    let limit = padding + MAX_TRAILER_BYTES;
    let mut left = 0_u64;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match source.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ReadError::Io { kind: error.kind() }),
        };
        left += read as u64;
        if left > limit || buffer.iter().take(read).any(|byte| *byte != 0) {
            return Err(ReadError::AfterManifest {});
        }
    }
}

/// Take a path apart: `<directory>/<number>.<extension>` (D-15).
fn named(path: &str) -> Option<Named> {
    let word = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    let (directory, file) = path.split_once('/')?;
    let (number, extension) = file.split_once('.')?;
    // Six digits, more only when the number needs them: one spelling each.
    let canonical = (6..=9).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit())
        && (number.len() == 6 || !number.starts_with('0'));
    if !(word(directory) && word(extension) && canonical) {
        return None;
    }
    let number: u32 = number.parse().ok().filter(|number| *number > 0)?;
    let kind = Kind::ALL.iter().find(|kind| kind.label() == directory);
    Some(match (kind, extension) {
        (Some(kind), "ndjson") => Named::Records(*kind, number),
        (Some(Kind::Embeddings), "f32") => Named::Vectors(number),
        _ => Named::Unknown,
    })
}

fn parse<T: Record>(line: &[u8]) -> Result<T, &'static str> {
    // The parser's own message can quote the line, so it is dropped.
    let record: T = serde_json::from_slice(line).map_err(|_| "not a record of its kind")?;
    if sealed::Sealed::schema_version(&record) == 0 {
        return Err("a record without a schema version from 1 on");
    }
    Ok(record)
}

impl Pass {
    /// Read one file: its length, digest, and lines.
    fn file(
        &mut self,
        entry: &mut impl Read,
        named: Named,
        path: &ShownPath,
    ) -> Result<(u64, String, u64), ReadError> {
        let mut context = Context::new(&SHA256);
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut line = Vec::new();
        let (mut bytes, mut lines) = (0_u64, 0_u64);
        loop {
            let read = match entry.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(ReadError::Io { kind: error.kind() }),
            };
            let chunk = buffer.get(..read).unwrap_or_default();
            context.update(chunk);
            bytes += read as u64;
            let Named::Records(kind, _) = named else {
                continue;
            };
            for piece in chunk.split_inclusive(|byte| *byte == b'\n') {
                if line.len() + piece.len() > MAX_LINE_BYTES {
                    return Err(ReadError::LineTooLong {
                        path: path.clone(),
                        line: lines + 1,
                    });
                }
                line.extend_from_slice(piece);
                if line.last() == Some(&b'\n') {
                    lines += 1;
                    self.line(kind, &line, path, lines);
                    line.clear();
                }
            }
        }
        if !line.is_empty() {
            self.refuse(path, lines + 1, "a line with no line feed");
        }
        Ok((bytes, hex(context.finish().as_ref()), lines))
    }

    fn refuse(&mut self, path: &ShownPath, line: u64, reason: &'static str) {
        self.bad_record.get_or_insert_with(|| ReadError::BadRecord {
            path: path.clone(),
            line,
            reason,
        });
    }

    fn line(&mut self, kind: Kind, line: &[u8], path: &ShownPath, number: u64) {
        let checked = match kind {
            Kind::Mentions => parse::<MentionRecord>(line).map(drop),
            Kind::Edges => parse::<EdgeRecord>(line).map(drop),
            Kind::Contradictions => parse::<ContradictionRecord>(line).map(drop),
            Kind::EntityMerges => parse::<EntityMergeRecord>(line).map(drop),
            Kind::Entities => parse::<EntityRecord>(line).map(drop),
            Kind::ClaimRelations => parse::<ClaimRelationRecord>(line).map(drop),
            Kind::ClaimRetractions => parse::<ClaimRetractionRecord>(line).map(drop),
            Kind::Claims => parse::<ClaimRecord>(line).map(drop),
            Kind::Provenance => parse::<ProvenanceRecord>(line).map(drop),
            Kind::Lifecycle => parse::<LifecycleRecord>(line).map(drop),
            Kind::Memories => parse::<MemoryRecord>(line).map(drop),
            Kind::CoordinationSettlements => parse::<CoordinationSettlementRecord>(line).map(drop),
            Kind::CoordinationFindings => parse::<CoordinationFindingRecord>(line).map(drop),
            Kind::CoordinationEvents => parse::<CoordinationEventRecord>(line).map(drop),
            Kind::CoordinationRequests => parse::<CoordinationRequestRecord>(line).map(drop),
            Kind::Embeddings => parse::<EmbeddingRecord>(line).map(|record| {
                let model = (
                    record.model_id,
                    record.revision,
                    record.dims,
                    record.normalized,
                );
                self.mixed_models |= *self.model.get_or_insert_with(|| model.clone()) != model;
            }),
        };
        if let Err(reason) = checked {
            self.refuse(path, number, reason);
        }
    }

    /// Hold what was read against the manifest.
    fn check(self, bytes: &[u8]) -> Result<Verified, ReadError> {
        let manifest = manifest(bytes)?;
        if let Some(error) = self.bad_record {
            return Err(error);
        }
        let listed: BTreeSet<&str> = manifest.files.iter().map(|file| &*file.path).collect();
        if listed.len() != manifest.files.len() {
            return Err(ReadError::BadManifest {
                reason: "a file is listed twice",
            });
        }
        let shown = |path: &str| ShownPath::new(path.as_bytes());
        if let Some(path) = listed.iter().find(|path| !self.paths.contains(**path)) {
            return Err(ReadError::Missing { path: shown(path) });
        }
        if let Some(path) = self.paths.iter().find(|path| !listed.contains(&***path)) {
            return Err(ReadError::Unlisted { path: shown(path) });
        }
        let mut content = Context::new(&SHA256);
        let mut counts: BTreeMap<&str, u64> =
            Kind::ALL.iter().map(|kind| (kind.label(), 0)).collect();
        let mut records = BTreeMap::new();
        let mut vectors = BTreeMap::new();
        let mut lines = BTreeMap::new();
        let mut held = BTreeMap::new();
        // Both lists hold the same paths, so they differ only in order.
        for (file, seen) in manifest.files.iter().zip(&self.seen) {
            let stored = &seen.stored;
            let path = shown(&stored.path);
            if file.path != stored.path {
                return Err(ReadError::BadManifest {
                    reason: "files are not listed in archive order",
                });
            }
            if file.bytes != stored.bytes {
                return Err(ReadError::CountMismatch { what: path });
            }
            if file.sha256 != stored.sha256 {
                return Err(ReadError::DigestMismatch { what: path });
            }
            content.update(format!("{}  {}\n", file.sha256, file.path).as_bytes());
            let kind = match seen.named {
                Named::Records(kind, number) => {
                    if file.records != seen.lines {
                        return Err(ReadError::CountMismatch { what: path });
                    }
                    *counts.entry(kind.label()).or_default() += seen.lines;
                    if kind == Kind::Embeddings {
                        lines.insert(number, seen.lines);
                    }
                    records.insert((kind, number), stored.clone());
                    kind.label()
                }
                Named::Vectors(number) => {
                    held.insert(number, (file.records, stored.bytes, path.clone()));
                    vectors.insert(number, stored.clone());
                    "embedding_vectors"
                }
                Named::Unknown => continue,
            };
            if file.kind != kind {
                return Err(ReadError::BadManifest {
                    reason: "a file is listed as a kind its path is not",
                });
            }
        }
        if manifest.content_digest != hex(content.finish().as_ref()) {
            return Err(ReadError::DigestMismatch {
                what: shown("content_digest"),
            });
        }
        for (kind, count) in counts {
            // An archive without the section does not count its kinds, and one that was
            // written before there was a section cannot.
            let optional = SECTION.iter().any(|one| one.label() == kind);
            let told = manifest.counts.get(kind);
            if told != Some(&count) && !(optional && told.is_none() && count == 0) {
                return Err(ReadError::CountMismatch { what: shown(kind) });
            }
        }
        check_vectors(&manifest, &lines, &held)?;
        let model = manifest.embeddings.as_ref().map(|model| {
            (
                model.model_id.clone(),
                model.revision,
                model.dims,
                model.normalized,
            )
        });
        if self.mixed_models || (self.model.is_some() && self.model != model) {
            return Err(ReadError::BadManifest {
                reason: "a vector names another model than the manifest",
            });
        }
        Ok(Verified {
            manifest,
            records,
            vectors,
        })
    }
}

/// The version first: a later major may shape everything else differently.
fn manifest(bytes: &[u8]) -> Result<Manifest, ReadError> {
    #[derive(Deserialize)]
    struct Version {
        format: String,
        format_version: String,
    }
    let bad = |reason| ReadError::BadManifest { reason };
    let version: Version =
        serde_json::from_slice(bytes).map_err(|_| bad("not a manifest of this format"))?;
    if version.format != FORMAT_NAME {
        return Err(bad("not a manifest of this format"));
    }
    let number = |text: &str| {
        let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        text.parse::<u64>().ok().filter(|_| digits)
    };
    let (major, _) = version
        .format_version
        .split_once('.')
        .and_then(|(major, minor)| number(major).zip(number(minor)))
        .ok_or_else(|| bad("format_version is not major.minor"))?;
    let known = FORMAT_VERSION.split_once('.').and_then(|(m, _)| number(m));
    if Some(major) != known {
        return Err(ReadError::UnknownMajor { major });
    }
    serde_json::from_slice(bytes).map_err(|_| bad("a field is missing or of the wrong type"))
}

/// Vector files come in pairs with their lines, and are as long as they say.
fn check_vectors(
    manifest: &Manifest,
    lines: &BTreeMap<u32, u64>,
    held: &BTreeMap<u32, (u64, u64, ShownPath)>,
) -> Result<(), ReadError> {
    let dims = match &manifest.embeddings {
        Some(model) if model.encoding == "f32-le" && model.dims > 0 => u64::from(model.dims),
        None if lines.is_empty() && held.is_empty() => return Ok(()),
        _ => {
            return Err(ReadError::BadManifest {
                reason: "vector files without a model of f32-le vectors",
            });
        }
    };
    let path = |number: &u32, extension: &str| {
        ShownPath::new(format!("embeddings/{number:06}.{extension}").as_bytes())
    };
    if let Some(number) = lines.keys().find(|number| !held.contains_key(number)) {
        return Err(ReadError::Missing {
            path: path(number, "f32"),
        });
    }
    for (number, (vectors, bytes, shown)) in held {
        let Some(described) = lines.get(number) else {
            return Err(ReadError::Missing {
                path: path(number, "ndjson"),
            });
        };
        let length = vectors.checked_mul(dims).and_then(|n| n.checked_mul(4));
        if vectors != described || length != Some(*bytes) {
            return Err(ReadError::CountMismatch {
                what: shown.clone(),
            });
        }
    }
    Ok(())
}

/// Where in a kind's records to resume: after `lines` lines of file `part`.
/// The default is the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Position {
    /// The file's number.
    pub part: u32,
    /// The lines of it already read.
    pub lines: u32,
}

impl Verified {
    /// The manifest, which the archive was held against.
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The records of one kind after `from`, read from `source`: the archive
    /// that was verified, its first byte at offset 0. Each comes with the
    /// position to resume after it.
    pub fn records<T: Record, S: Read + Seek>(
        &self,
        source: S,
        from: Position,
    ) -> Records<'_, T, S> {
        Records {
            archive: self,
            source,
            at: from,
            part: Vec::new(),
            next: 0,
            loaded: false,
            done: false,
            record: PhantomData,
        }
    }

    /// The vectors of one numbered pair, end to end, as the archive holds
    /// them; line n of the same number's records describes vector n. `None`
    /// when there is no such pair.
    ///
    /// # Errors
    ///
    /// The source's errors, and [`ReadError::DigestMismatch`] when it no longer
    /// holds what was verified.
    pub fn vectors(
        &self,
        source: impl Read + Seek,
        part: u32,
    ) -> Result<Option<Vec<u8>>, ReadError> {
        self.vectors
            .get(&part)
            .map(|stored| load(source, stored))
            .transpose()
    }
}

/// One file's content, if it is still what was verified.
fn load(mut source: impl Read + Seek, stored: &Stored) -> Result<Vec<u8>, ReadError> {
    let io = |error: io::Error| ReadError::Io { kind: error.kind() };
    source.seek(SeekFrom::Start(stored.offset)).map_err(io)?;
    let mut bytes = Vec::new();
    source
        .take(stored.bytes)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if hex(digest(&SHA256, &bytes).as_ref()) != stored.sha256 {
        return Err(ReadError::DigestMismatch {
            what: ShownPath::new(stored.path.as_bytes()),
        });
    }
    Ok(bytes)
}

/// The second pass over one kind. It ends after its first error.
pub struct Records<'a, T, S> {
    archive: &'a Verified,
    source: S,
    at: Position,
    part: Vec<u8>,
    /// Where the next line of `part` begins.
    next: usize,
    loaded: bool,
    done: bool,
    record: PhantomData<T>,
}

impl<T: Record, S: Read + Seek> Records<'_, T, S> {
    fn step(&mut self) -> Result<Option<(Position, T)>, ReadError> {
        loop {
            if self.loaded {
                let rest = self.part.get(self.next..).unwrap_or_default();
                if let Some(line) = rest.split_inclusive(|byte| *byte == b'\n').next() {
                    self.next += line.len();
                    self.at.lines += 1;
                    let record = parse(line).map_err(|reason| ReadError::BadRecord {
                        path: ShownPath::new(T::KIND.label().as_bytes()),
                        line: self.at.lines.into(),
                        reason,
                    })?;
                    return Ok(Some((self.at, record)));
                }
            }
            // The file `from` is in, or else the next one.
            let first = if self.loaded {
                self.at.part.saturating_add(1)
            } else {
                self.at.part
            };
            let mut ahead = self
                .archive
                .records
                .range((T::KIND, first)..=(T::KIND, u32::MAX));
            let Some(((_, number), stored)) = ahead.next() else {
                return Ok(None);
            };
            let skip = if !self.loaded && *number == self.at.part {
                self.at.lines
            } else {
                0
            };
            self.part = load(&mut self.source, stored)?;
            self.next = self
                .part
                .split_inclusive(|byte| *byte == b'\n')
                .take(skip as usize)
                .map(<[u8]>::len)
                .sum();
            self.at = Position {
                part: *number,
                lines: skip,
            };
            self.loaded = true;
        }
    }
}

impl<T: Record, S: Read + Seek> Iterator for Records<'_, T, S> {
    type Item = Result<(Position, T), ReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let item = self.step().transpose();
        self.done = !matches!(item, Some(Ok(_)));
        item
    }
}

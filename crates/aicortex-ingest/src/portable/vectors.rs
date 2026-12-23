//! Vectors in an archive, when they are asked for (spec 042 B-1, B-3, D-1).
//!
//! Only the active model's: a vector of another model is comparable with
//! nothing a reader would compute. Every line names the model of its vector.

use aicortex_store::ReadStore;
use rahi_store::{Blob, Value};
use rahi_types::Error;
use serde::Deserialize;

use super::export::{ArchiveSink, PAGE, Run, int, text};
use super::{EmbeddingRecord, Kind, ModelDescriptor, RECORD_VERSION};

#[derive(Deserialize)]
struct ModelRow {
    model_id: String,
    revision: u32,
    dims: u32,
    normalized: i64,
}

#[derive(Deserialize)]
struct VectorRow {
    memory_id: String,
    chunk: u32,
    start: u64,
    end: u64,
    vector: Blob,
}

const VECTORS_SQL: &str = "SELECT v.memory_id AS memory_id, v.chunk_ordinal AS chunk,
        c.byte_start AS start, c.byte_end AS \"end\", v.vector AS vector
    FROM embedding v
    JOIN chunk c ON c.scope_id = v.scope_id AND c.memory_id = v.memory_id
        AND c.model_revision = v.model_revision AND c.ordinal = v.chunk_ordinal
    JOIN memory m ON m.scope_id = v.scope_id AND m.id = v.memory_id AND m.status <> 'erased'
    WHERE v.scope_id = ?1 AND v.model_revision = ?5 AND (v.memory_id, v.chunk_ordinal) > (?3, ?4)
    ORDER BY v.memory_id, v.chunk_ordinal LIMIT ?2";

impl<S: ReadStore, K: ArchiveSink> Run<'_, S, K> {
    pub(super) async fn embeddings(&mut self) -> Result<Option<ModelDescriptor>, Error> {
        let rows: Vec<ModelRow> = self
            .store
            .query_consistent(
                "SELECT model_id, revision, dims, normalized FROM embedding_model WHERE active = 1",
                Vec::new(),
            )
            .await?;
        let Some(model) = rows.into_iter().next() else {
            return Ok(None);
        };
        let model = ModelDescriptor {
            model_id: model.model_id,
            revision: model.revision,
            dims: model.dims,
            normalized: model.normalized != 0,
            encoding: "f32-le".to_owned(),
        };
        let mut after = vec![text(""), Value::Integer(-1), int(model.revision.into())];
        let mut vectors = Vec::new();
        let mut held = 0_u64;
        loop {
            let rows: Vec<VectorRow> = self.rows(VECTORS_SQL, &after).await?;
            let more = rows.len() == PAGE;
            for row in rows {
                after = vec![
                    text(&row.memory_id),
                    int(row.chunk.into()),
                    int(model.revision.into()),
                ];
                vectors.extend_from_slice(row.vector.as_slice());
                held += 1;
                // A short vector fills its lines first.
                let full = self.out.append(
                    Kind::Embeddings,
                    &EmbeddingRecord {
                        schema_version: RECORD_VERSION,
                        memory_id: row.memory_id,
                        chunk: row.chunk,
                        start: row.start,
                        end: row.end,
                        model_id: model.model_id.clone(),
                        revision: model.revision,
                        dims: model.dims,
                        normalized: model.normalized,
                    },
                )?;
                if full || vectors.len() >= self.out.part_bytes {
                    self.end_vectors(&mut vectors, &mut held).await?;
                }
            }
            if !more {
                self.end_vectors(&mut vectors, &mut held).await?;
                return Ok(Some(model));
            }
        }
    }

    /// End the pair: the lines, then the vectors they describe.
    async fn end_vectors(&mut self, vectors: &mut Vec<u8>, held: &mut u64) -> Result<(), Error> {
        let Some(number) = self.out.end_part(Kind::Embeddings).await? else {
            return Ok(());
        };
        let path = format!("{}/{number:06}.f32", Kind::Embeddings.label());
        self.out
            .file(
                path,
                "embedding_vectors",
                std::mem::take(held),
                std::mem::take(vectors),
            )
            .await
    }
}

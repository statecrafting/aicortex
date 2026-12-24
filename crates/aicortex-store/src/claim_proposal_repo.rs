//! Claim proposals (spec 051 B-2).
//!
//! A proposal is a claim some actor suggests, with its evidence. It is
//! appended here whatever the gate later answers, so a held proposal can be
//! re-judged after review and an admission can be reproduced (FR-007). No
//! projection reads this table. Erasing a memory it cites, or the claim it
//! became, removes its document and keeps the row (B-2, D-10).

use std::collections::BTreeSet;

use aicortex_types::{ClaimProposal, Evidence, ProposalId, Scope};
use rahi_store::{Statement, StoreHandle, TxnBuilder, Value};
use rahi_types::Error;
use serde::Deserialize;

use crate::scope_repo::{ScopeId, ScopeRepo, seconds_to_sql};

const INSERT_SQL: &str = "INSERT INTO claim_proposal
    (proposal_id, scope_id, claim_id, predicate, proposer, proposed_at, document)
    SELECT ?1, ?2, ?3, ?4, ?5, ?6, CASE WHEN NOT EXISTS (
        SELECT 1 FROM memory WHERE scope_id = ?2 AND status = 'erased'
            AND id IN (SELECT value FROM json_each(?8))) THEN ?7 END";

const GET_SQL: &str = "SELECT document FROM claim_proposal
    WHERE scope_id = $1 AND proposal_id = $2 AND document <> 'null'";

/// The proposals of the scope that cite a memory in `?2`, a JSON list of ids.
/// Every citation is an id written out in the document, so finding the id
/// finds them all, in a damaged document too.
macro_rules! citing {
    () => {
        "scope_id = ?1 AND EXISTS (
            SELECT 1 FROM json_each(?2) WHERE instr(document, value) > 0)"
    };
}

const FORGET_ADMISSIONS_SQL: &str = concat!(
    "UPDATE claim_admission SET evidence = '[]', relations = '[]'
     WHERE scope_id = ?1 AND (proposal_id IN (SELECT proposal_id FROM claim_proposal WHERE ",
    citing!(),
    ") OR EXISTS (SELECT 1 FROM json_each(?2) WHERE instr(evidence, value) > 0))"
);

const FORGET_SQL: &str = concat!(
    "UPDATE claim_proposal SET document = 'null' WHERE ",
    citing!()
);

#[derive(Debug, Deserialize)]
struct Row {
    document: String,
}

/// The proposal table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClaimProposalRepo;

impl ClaimProposalRepo {
    /// Stage the append of `proposal` into the caller's transaction.
    ///
    /// The insert is a plain `INSERT` on the proposal id: a proposal is
    /// appended once and never edited. The committing transaction fails when a
    /// memory the claim cites, in `derived_from` or by a span, is erased: the
    /// document column is NOT NULL.
    ///
    /// Nothing in the product calls this yet. The table of citations must land
    /// before the first caller does: until then every erasure reads all
    /// proposals of its scope (spec 051 D-11, R-3).
    ///
    /// # Errors
    ///
    /// [`Error::Validation`] when the proposal does not serialize.
    pub fn stage_append(txn: &mut TxnBuilder, proposal: &ClaimProposal) -> Result<(), Error> {
        let claim = &proposal.claim;
        let scope_id = ScopeId::of(&claim.scope);
        let document = serde_json::to_string(proposal).map_err(|error| {
            Error::Validation(format!(
                "proposal {} does not serialize: {error}",
                proposal.id
            ))
        })?;
        let evidence = proposal.evidence.iter().filter_map(Evidence::span);
        let spans = claim.provenance.spans.iter().chain(evidence);
        let cited: BTreeSet<String> = (claim.provenance.derived_from.iter())
            .chain(spans.map(|span| &span.source))
            .map(ToString::to_string)
            .collect();
        ScopeRepo::ensure(txn, &claim.scope, proposal.proposed_at);
        txn.push(Statement::with_params(
            INSERT_SQL,
            vec![
                Value::from(proposal.id.to_string()),
                Value::from(&scope_id),
                Value::from(claim.id.to_string()),
                Value::from(claim.predicate.to_string()),
                Value::from(proposal.proposer.to_string()),
                Value::Integer(seconds_to_sql(proposal.proposed_at)),
                Value::from(document),
                Value::from(serde_json::json!(cited).to_string()),
            ],
        ));
        Ok(())
    }

    /// Stage the removal of what the proposals citing `memories`, a JSON list
    /// of ids, hold, and of the evidence their admissions keep (B-2).
    pub(crate) fn stage_forget(txn: &mut TxnBuilder, scope: &ScopeId, memories: &str) {
        for sql in [FORGET_ADMISSIONS_SQL, FORGET_SQL] {
            txn.push(Statement::with_params(
                sql,
                vec![Value::from(scope), Value::from(memories)],
            ));
        }
    }

    /// One proposal of one scope, read through the leader: a re-judgement
    /// decides on it. `None` also when an erasure removed its content.
    ///
    /// # Errors
    ///
    /// The store's error, or [`Error::Integrity`] when the stored document
    /// does not parse.
    pub async fn get(
        store: &StoreHandle,
        scope: &Scope,
        id: ProposalId,
    ) -> Result<Option<ClaimProposal>, Error> {
        let scope_id = ScopeId::of(scope);
        let rows: Vec<Row> = store
            .query_consistent(
                GET_SQL,
                vec![Value::from(&scope_id), Value::from(id.to_string())],
            )
            .await?;
        rows.into_iter()
            .next()
            .map(|row| {
                serde_json::from_str(&row.document).map_err(|error| {
                    Error::Integrity(format!("stored proposal {id} does not parse: {error}"))
                })
            })
            .transpose()
    }
}

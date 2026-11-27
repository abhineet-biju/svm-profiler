//! Observable results supplied by the Node LiteSVM adapter.

use crate::runner::{AccountDigest, Run};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeCapture {
    pub sdk: String,
    pub limitations: Vec<String>,
    compute_units: u64,
    logs: Vec<String>,
    return_program: String,
    return_data_base64: String,
    accounts: Vec<NodeChange>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeChange {
    address: String,
    before: Option<VisibleAccount>,
    after: Option<VisibleAccount>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VisibleAccount {
    owner: String,
    lamports: u64,
    executable: bool,
    data_sha256: String,
}

impl From<&AccountDigest> for VisibleAccount {
    fn from(account: &AccountDigest) -> Self {
        Self {
            owner: account.owner.clone(),
            lamports: account.lamports,
            executable: account.executable,
            data_sha256: account.data_sha256.clone(),
        }
    }
}

impl NodeCapture {
    /// Compares all observable outputs recorded by the adapter, including closures and creations.
    pub fn differences(&self, run: &Run) -> Vec<&'static str> {
        let mut differences = Vec::new();
        if run.transaction_error.is_some() {
            differences.push("status");
        }
        if run.metadata.compute_units_consumed != self.compute_units {
            differences.push("compute units");
        }
        if run.metadata.logs != self.logs {
            differences.push("logs");
        }
        let ret = &run.metadata.return_data;
        if ret.program_id.to_string() != self.return_program
            || STANDARD.encode(&ret.data) != self.return_data_base64
        {
            differences.push("return data");
        }
        let actual: BTreeMap<_, _> = run
            .account_changes
            .iter()
            .filter_map(|change| {
                let before = change.before.as_ref().map(VisibleAccount::from);
                let after = change.after.as_ref().map(VisibleAccount::from);
                (before != after).then_some((change.address.as_str(), (before, after)))
            })
            .collect();
        let consistent = self.accounts.len() == actual.len()
            && self.accounts.iter().all(|expected| {
                actual
                    .get(expected.address.as_str())
                    .is_some_and(|(before, after)| {
                        before == &expected.before && after == &expected.after
                    })
            });
        let unique = self
            .accounts
            .iter()
            .map(|change| &change.address)
            .collect::<std::collections::BTreeSet<_>>();
        if !consistent || unique.len() != self.accounts.len() {
            differences.push("visible account changes");
        }
        differences
    }
}

//! Observable results supplied by the Node `LiteSVM` adapter.

use crate::runner::{AccountDigest, Run};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use solana_transaction_error::TransactionError;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeCapture {
    pub sdk: String,
    pub limitations: Vec<String>,
    error: Option<TransactionError>,
    compute_units: u64,
    logs: Vec<String>,
    return_program: String,
    return_data_base64: String,
    accounts: Option<Vec<NodeChange>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeChange {
    address: String,
    before: Option<VisibleAccount>,
    after: Option<VisibleAccount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.error.is_none() == self.accounts.is_some(),
            "Node captures require account observations on success and no post-accounts on failure"
        );
        Ok(())
    }

    #[must_use]
    pub fn post_accounts_recorded(&self) -> bool {
        self.accounts.is_some()
    }

    /// Compares all observable outputs recorded by the adapter, including closures and creations.
    #[must_use]
    pub fn differences(&self, run: &Run) -> Vec<&'static str> {
        let mut differences = Vec::new();
        if run.transaction_error != self.error {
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
        let Some(accounts) = self.accounts.as_ref() else {
            return differences;
        };
        let actual: BTreeMap<_, _> = run
            .account_changes
            .iter()
            .filter_map(|change| {
                let before = change.before.as_ref().map(VisibleAccount::from);
                let after = change.after.as_ref().map(VisibleAccount::from);
                (before != after).then_some((change.address.as_str(), (before, after)))
            })
            .collect();
        let consistent = accounts.len() == actual.len()
            && accounts.iter().all(|expected| {
                actual
                    .get(expected.address.as_str())
                    .is_some_and(|(before, after)| {
                        before == &expected.before && after == &expected.after
                    })
            });
        let unique = accounts
            .iter()
            .map(|change| &change.address)
            .collect::<std::collections::BTreeSet<_>>();
        if !consistent || unique.len() != accounts.len() {
            differences.push("visible account changes");
        }
        differences
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixture::Fixture, runner};
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn failed_capture_checks_the_exact_error_without_claiming_post_accounts() -> Result<()> {
        let payer = "AKnL4NNf3DGWZJS6cPknBuEGnVsV4A4m5tgebLHaRSZ9";
        let system = "11111111111111111111111111111111";
        let fixture: Fixture = serde_json::from_value(json!({
            "version": 1, "name": "system transfer exceeds balance", "payer": payer,
            "accounts": [{"address": payer, "owner": system, "lamports": 10_000_000}],
            "instructions": [{"program_id": system, "data": "AgAAAADh9QUAAAAA", "accounts": [
                {"address": payer, "writable": true, "signer": true},
                {"address": "9hSR6S7WPtxmTojgo6GG3k4yDPecgJY292j7xrsUGWBu", "writable": true}
            ]}]
        }))?;
        let run = runner::run(&fixture, Path::new("."))?;
        let mut capture: NodeCapture = serde_json::from_value(json!({
            "sdk": "litesvm@1.4.1", "limitations": [], "accounts": null,
            "error": {"InstructionError": [0, {"Custom": 1}]}, "compute_units": 150,
            "logs": [
                format!("Program {system} invoke [1]"),
                "Transfer: insufficient lamports 9995000, need 100000000",
                format!("Program {system} failed: custom program error: 0x1")
            ],
            "return_program": system, "return_data_base64": ""
        }))?;
        capture.validate()?;
        assert!(!capture.post_accounts_recorded());
        assert!(capture.differences(&run).is_empty());
        capture.error = Some(serde_json::from_value(
            json!({"InstructionError":[0, {"Custom":2}]}),
        )?);
        assert_eq!(capture.differences(&run), ["status"]);
        capture.accounts = Some(Vec::new());
        assert!(capture.validate().is_err());
        Ok(())
    }
}

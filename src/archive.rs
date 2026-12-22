//! Import saved Helius account history and compare a replay with a landed RPC receipt.
//!
//! A capture records both sides of each RPC call. Helius reports its indexer's latest
//! slot in the response context; the historical position lives in the request.
//! See <https://www.helius.dev/docs/rpc/historical-accounts>.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use solana_address::Address;
use solana_clock::Clock;
use solana_sdk_ids::{
    bpf_loader, bpf_loader_deprecated, bpf_loader_upgradeable, native_loader, system_program,
    sysvar,
};
use solana_transaction::versioned::VersionedTransaction;

use crate::{
    fixture::{Fixture, FixtureAccount},
    runner::Run,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Capture {
    slot: u64,
    transaction_index: usize,
    signature: String,
    block: RpcPair,
    accounts: Vec<RpcPair>,
    /// Optional bank clock from an independent snapshot of the target slot.
    clock: Option<Clock>,
}

#[derive(Deserialize)]
struct RpcPair {
    request: Value,
    response: Value,
}

impl RpcPair {
    fn read(&self, method: &str) -> Result<(&[Value], &Value)> {
        ensure!(
            self.request["method"] == method,
            "expected a {method} request"
        );
        ensure!(
            self.request["jsonrpc"] == "2.0" && self.response["jsonrpc"] == "2.0",
            "expected JSON-RPC 2.0 envelopes for {method}"
        );
        let id = self
            .request
            .get("id")
            .filter(|id| id.is_string() || id.is_number())
            .context("missing RPC request id")?;
        ensure!(
            self.response.get("id") == Some(id),
            "RPC id mismatch for {method}"
        );
        let params = self.request["params"]
            .as_array()
            .context("RPC params must be an array")?;
        Ok((params, rpc_result(&self.response)?))
    }
}

fn rpc_result(response: &Value) -> Result<&Value> {
    ensure!(
        response.get("error").is_none(),
        "RPC capture contains error {}",
        response["error"]
    );
    response
        .get("result")
        .filter(|v| !v.is_null())
        .context("missing RPC result")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportProvenance {
    pub slot: u64,
    pub transaction_index: usize,
    pub blockhash: String,
    pub signature: String,
    pub boundary_slot: u64,
    pub after_transaction_index: Option<usize>,
    pub captured_accounts: usize,
    pub absent_accounts: Vec<String>,
    pub clock_source: String,
    pub missing_sysvars: Vec<String>,
    pub runtime_limitations: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    slot: u64,
    transaction: (String, String),
    meta: Metadata,
    block_time: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    err: Value,
    fee: u64,
    compute_units_consumed: Option<u64>,
    pre_balances: Vec<u64>,
    post_balances: Vec<u64>,
    pre_token_balances: Option<Vec<ReceiptToken>>,
    post_token_balances: Option<Vec<ReceiptToken>>,
    log_messages: Option<Vec<String>>,
    loaded_addresses: Option<LoadedAddresses>,
    inner_instructions: Option<Vec<InnerGroup>>,
    // RPC may omit this field. Explicit null and omission are treated as unrecorded.
    return_data: Option<ReturnData>,
}

#[derive(Deserialize)]
struct InnerGroup {
    index: usize,
    instructions: Vec<InnerCall>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerCall {
    program_id_index: u8,
    accounts: Vec<u8>,
    data: String,
    stack_height: Option<u8>,
}

fn inner_matches(
    groups: &[InnerGroup],
    observed: &solana_message::inner_instruction::InnerInstructionsList,
) -> bool {
    let mut groups = groups.iter();
    for (index, calls) in observed
        .iter()
        .enumerate()
        .filter(|(_, calls)| !calls.is_empty())
    {
        let Some(group) = groups.next() else {
            return false;
        };
        if group.index != index || group.instructions.len() != calls.len() {
            return false;
        }
        if !group.instructions.iter().zip(calls).all(|(saved, actual)| {
            let ix = &actual.instruction;
            saved.program_id_index == ix.program_id_index
                && saved.accounts == ix.accounts
                && saved.data == bs58::encode(&ix.data).into_string()
                && saved
                    .stack_height
                    .is_none_or(|height| height == actual.stack_height)
        }) {
            return false;
        }
    }
    groups.next().is_none()
}

#[derive(Deserialize)]
struct LoadedAddresses {
    writable: Vec<String>,
    readonly: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReturnData {
    program_id: String,
    data: (String, String),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReceiptToken {
    account_index: usize,
    mint: String,
    owner: Option<String>,
    program_id: Option<String>,
    ui_token_amount: TokenAmount,
}

#[derive(Deserialize)]
struct TokenAmount {
    amount: String,
}

fn check_token_entries<'a>(
    entries: Option<&[ReceiptToken]>,
    holding: impl Fn(usize) -> Option<&'a crate::runner::TokenBalance>,
) -> &'static str {
    let Some(entries) = entries else {
        return "unrecorded";
    };
    if entries.is_empty() {
        return "no entries";
    }
    let mut indices = BTreeSet::new();
    for row in entries {
        let matches = holding(row.account_index).is_some_and(|token| {
            token.mint == row.mint
                && token.amount.to_string() == row.ui_token_amount.amount
                && row.owner.as_ref().is_none_or(|owner| *owner == token.owner)
                && row
                    .program_id
                    .as_ref()
                    .is_none_or(|program| *program == token.program)
        });
        if !indices.insert(row.account_index) || !matches {
            return "different";
        }
    }
    "match"
}

impl Receipt {
    fn parse(bytes: &[u8]) -> Result<(Self, VersionedTransaction)> {
        let envelope: Value = serde_json::from_slice(bytes).context("parse getTransaction JSON")?;
        let receipt: Self = serde_json::from_value(rpc_result(&envelope)?.clone())
            .context("expected getTransaction with base64 wire encoding and recorded metadata")?;
        ensure!(
            receipt.transaction.1 == "base64",
            "getTransaction requires base64 encoding"
        );
        let wire = STANDARD
            .decode(&receipt.transaction.0)
            .context("invalid base64 wire transaction")?;
        let tx: VersionedTransaction =
            wincode::deserialize_exact(&wire).context("invalid Solana wire transaction")?;
        tx.sanitize()
            .context("invalid transaction header or instructions")?;
        ensure!(!tx.signatures.is_empty(), "transaction has no signature");
        Ok((receipt, tx))
    }

    fn account_keys(&self, tx: &VersionedTransaction) -> Result<Vec<Address>> {
        let lookups = tx.message.address_table_lookups().unwrap_or_default();
        let mut keys = tx.message.static_account_keys().to_vec();
        let (writable_count, readonly_count) = lookups.iter().fold((0, 0), |(w, r), table| {
            (
                w + table.writable_indexes.len(),
                r + table.readonly_indexes.len(),
            )
        });
        if let Some(loaded) = &self.meta.loaded_addresses {
            ensure!(
                loaded.writable.len() == writable_count && loaded.readonly.len() == readonly_count,
                "loaded address counts differ from the wire transaction"
            );
            for key in loaded.writable.iter().chain(&loaded.readonly) {
                keys.push(key.parse().context("invalid loaded address in receipt")?);
            }
        } else {
            ensure!(
                writable_count + readonly_count == 0,
                "receipt lacks loadedAddresses for a transaction using address tables"
            );
        }
        ensure!(
            self.meta.pre_balances.len() == keys.len()
                && self.meta.post_balances.len() == keys.len(),
            "receipt balance counts differ from its resolved keys"
        );
        Ok(keys)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoricalAccount {
    lamports: u64,
    owner: String,
    data: (String, String),
    executable: bool,
    rent_epoch: u64,
    space: usize,
    last_updated_at: Value,
}

#[derive(Clone, Copy)]
struct Boundary {
    slot: u64,
    index: Option<usize>,
}

fn capture_boundary(capture: &Capture) -> Result<(Boundary, String)> {
    let (params, block) = capture.block.read("getBlock")?;
    ensure!(
        params.first().and_then(Value::as_u64) == Some(capture.slot),
        "getBlock request slot differs"
    );
    ensure!(
        params
            .get(1)
            .and_then(|v| v.get("transactionDetails"))
            .and_then(Value::as_str)
            == Some("signatures"),
        "getBlock request must use transactionDetails=signatures"
    );
    ensure!(
        block["signatures"]
            .get(capture.transaction_index)
            .and_then(Value::as_str)
            == Some(capture.signature.as_str()),
        "block has a different signature at target transaction index"
    );
    let blockhash = block["blockhash"]
        .as_str()
        .context("getBlock result lacks blockhash")?
        .to_owned();
    let index = capture.transaction_index.checked_sub(1);
    let slot = if index.is_some() {
        capture.slot
    } else {
        let parent = block["parentSlot"]
            .as_u64()
            .context("getBlock result lacks parentSlot")?;
        ensure!(parent < capture.slot, "invalid parent slot");
        parent
    };
    Ok((Boundary { slot, index }, blockhash))
}

fn historical_account(
    pair: &RpcPair,
    boundary: Boundary,
) -> Result<(FixtureAccount, bool, Vec<u8>)> {
    let (params, result) = pair.read("getHistoricalAccountInfo")?;
    ensure!(
        params.len() == 3,
        "getHistoricalAccountInfo needs address, position, and encoding"
    );
    let address: Address = params[0]
        .as_str()
        .context("missing requested address")?
        .parse()?;
    let pos = &params[1];
    ensure!(
        pos.get("slot").and_then(Value::as_u64) == Some(boundary.slot),
        "wrong query slot for {address}"
    );
    let expected_index = boundary.index.map(|i| json!(i));
    ensure!(
        pos.get("transactionIndex") == expected_index.as_ref(),
        "wrong transaction boundary for {address}"
    );
    ensure!(
        params[2]["encoding"] == "base64" && params[2].get("dataSlice").is_none(),
        "request full base64 data for {address}"
    );
    ensure!(
        result["context"]["slot"]
            .as_u64()
            .is_some_and(|s| s >= boundary.slot),
        "indexer is behind the query slot for {address}"
    );
    let value = result
        .get("value")
        .context("missing value in account response")?;
    if value.is_null() {
        return Ok((
            FixtureAccount {
                address,
                owner: system_program::ID,
                lamports: 0,
                executable: false,
                rent_epoch: 0,
                data: String::new(),
            },
            true,
            Vec::new(),
        ));
    }
    let account: HistoricalAccount = serde_json::from_value(value.clone())
        .with_context(|| format!("invalid historical account {address}"))?;
    let last_slot = account.last_updated_at["slot"]
        .as_u64()
        .context("missing lastUpdatedAt.slot")?;
    let last_index = account
        .last_updated_at
        .get("transactionIndex")
        .context("missing lastUpdatedAt.transactionIndex")?;
    ensure!(
        last_index.is_null() || last_index.as_u64().is_some(),
        "invalid lastUpdatedAt.transactionIndex"
    );
    ensure!(last_slot <= boundary.slot, "future write for {address}");
    if last_slot == boundary.slot
        && let Some(index) = boundary.index
    {
        // The provider applies non-transaction writes at slot close.
        ensure!(
            last_index.as_u64().is_some_and(|last| last <= index as u64),
            "write for {address} occurs after requested transaction"
        );
    }
    ensure!(
        account.data.1 == "base64",
        "unsupported account encoding for {address}"
    );
    let bytes = STANDARD
        .decode(&account.data.0)
        .with_context(|| format!("bad account base64 for {address}"))?;
    ensure!(bytes.len() == account.space, "truncated account {address}");
    let record = FixtureAccount {
        address,
        owner: account.owner.parse()?,
        lamports: account.lamports,
        data: account.data.0,
        executable: account.executable,
        rent_epoch: account.rent_epoch,
    };
    Ok((record, false, bytes))
}

struct CollectedAccounts {
    records: BTreeMap<Address, FixtureAccount>,
    absent: Vec<String>,
    required: BTreeSet<Address>,
    programdata: BTreeSet<Address>,
    clock_from_account: bool,
}

fn collect_historical_accounts(
    capture: &Capture,
    boundary: Boundary,
    slot: u64,
    mut required: BTreeSet<Address>,
    simulator: &litesvm::LiteSVM,
) -> Result<CollectedAccounts> {
    let mut records = BTreeMap::new();
    let mut absent = Vec::new();
    let mut programdata = BTreeSet::new();
    let mut clock_from_account = false;

    for pair in &capture.accounts {
        let (account, missing, bytes) = historical_account(pair, boundary)?;
        let address = account.address;
        let preset = simulator.get_account(&address);
        if let Some(existing) = &preset {
            // set_account drops zero-lamport storage, but an independently
            // maintained builtin/program or sysvar cache can still see the old entry.
            ensure!(
                !existing.executable || account.executable,
                "capture would shadow a cached executable at {address}"
            );
            ensure!(
                !missing || existing.owner != sysvar::ID,
                "capture would shadow a cached sysvar at {address}"
            );
        }
        if account.executable {
            if account.owner == native_loader::ID {
                ensure!(
                    preset.is_some_and(
                        |existing| existing.executable && existing.owner == native_loader::ID
                    ),
                    "historical native builtin {address} is absent from the local runtime"
                );
            } else {
                ensure!(
                    [
                        bpf_loader::ID,
                        bpf_loader_deprecated::ID,
                        bpf_loader_upgradeable::ID
                    ]
                    .contains(&account.owner),
                    "historical executable {address} uses an unsupported loader {}",
                    account.owner
                );
            }
        }
        if missing {
            absent.push(address.to_string());
        }
        if account.executable && account.owner == bpf_loader_upgradeable::ID {
            ensure!(
                bytes.len() == 36 && bytes[..4] == [2, 0, 0, 0],
                "invalid upgradeable program account {address}"
            );
            let pointer = Address::new_from_array(bytes[4..36].try_into()?);
            programdata.insert(pointer);
            required.insert(pointer);
        }
        if address == sysvar::clock::ID {
            ensure!(
                account.owner == sysvar::ID
                    && bytes.len() == 40
                    && u64::from_le_bytes(bytes[..8].try_into()?) == slot,
                "archived Clock differs from execution slot; supply a bank clock for the target slot"
            );
            clock_from_account = true;
        }
        ensure!(
            records.insert(address, account).is_none(),
            "duplicate historical account {address}"
        );
    }

    Ok(CollectedAccounts {
        records,
        absent,
        required,
        programdata,
        clock_from_account,
    })
}

fn verify_programdata_accounts(
    programdata: &BTreeSet<Address>,
    records: &BTreeMap<Address, FixtureAccount>,
    target_slot: u64,
) -> Result<()> {
    for address in programdata {
        let data = &records[address];
        ensure!(
            data.owner == bpf_loader_upgradeable::ID && !data.executable && data.lamports > 0,
            "missing upgradeable programdata at {address}"
        );
        let bytes = STANDARD.decode(&data.data)?;
        ensure!(
            bytes.len() >= 49 && bytes[..4] == [3, 0, 0, 0] && bytes[45..].starts_with(b"\x7fELF"),
            "invalid programdata ELF at {address}"
        );
        ensure!(
            u64::from_le_bytes(bytes[4..12].try_into()?) < target_slot,
            "programdata {address} changed in or after the target slot; program cache visibility cannot be reconstructed"
        );
    }
    Ok(())
}

fn resolve_import_clock(
    clock_from_account: bool,
    supplied_clock: Option<Clock>,
    receipt: &Receipt,
) -> Result<(Option<Clock>, &'static str)> {
    if clock_from_account {
        ensure!(supplied_clock.is_none(), "clock supplied twice");
        Ok((None, "historical Clock account"))
    } else if let Some(clock) = supplied_clock {
        ensure!(
            clock.slot == receipt.slot,
            "supplied bank clock has a different slot"
        );
        Ok((Some(clock), "user-supplied bank Clock"))
    } else {
        Ok((
            Some(Clock {
                slot: receipt.slot,
                unix_timestamp: receipt.block_time.unwrap_or_default(),
                ..Clock::default()
            }),
            "slot from receipt; time from blockTime when present; remaining Clock fields use defaults",
        ))
    }
}

fn verify_restored_accounts(fixture: &Fixture, simulator: &litesvm::LiteSVM) -> Result<()> {
    for account in &fixture.accounts {
        let installed = simulator.get_account(&account.address);
        if account.lamports == 0 {
            ensure!(
                installed.is_none(),
                "absent account {} is present after restore",
                account.address
            );
        } else {
            let actual = installed.context("restored account missing")?;
            ensure!(
                actual.lamports == account.lamports
                    && actual.owner == account.owner
                    && actual.executable == account.executable
                    && actual.rent_epoch == account.rent_epoch
                    && actual.data == STANDARD.decode(&account.data)?,
                "account {} differs after restore",
                account.address
            );
        }
    }
    Ok(())
}

/// Convert saved transaction-boundary account reads into a local replay candidate.
///
/// # Errors
///
/// Returns an error if the RPC envelopes, historical boundaries, pre-balances,
/// upgradeable programdata, or restored account state fail validation.
pub fn import_helius(capture_bytes: &[u8], receipt_bytes: &[u8]) -> Result<Fixture> {
    let capture: Capture =
        serde_json::from_slice(capture_bytes).context("invalid Helius capture")?;
    let (receipt, tx) = Receipt::parse(receipt_bytes)?;
    ensure!(
        receipt.slot == capture.slot && tx.signatures[0].to_string() == capture.signature,
        "receipt slot or signature differs from capture"
    );
    let (boundary, blockhash) = capture_boundary(&capture)?;
    let keys = receipt.account_keys(&tx)?;
    let mut required: BTreeSet<Address> = keys.iter().copied().collect();
    for table in tx.message.address_table_lookups().unwrap_or_default() {
        required.insert(table.account_key);
    }

    let mut simulator = litesvm::LiteSVM::new_debuggable(false);
    let collected =
        collect_historical_accounts(&capture, boundary, receipt.slot, required, &simulator)?;
    for address in collected.required {
        ensure!(
            collected.records.contains_key(&address),
            "missing historical account {address}"
        );
    }
    verify_programdata_accounts(&collected.programdata, &collected.records, capture.slot)?;
    for (address, pre) in keys.iter().zip(&receipt.meta.pre_balances) {
        ensure!(
            collected.records[address].lamports == *pre,
            "archived pre-balance differs from receipt for {address}"
        );
    }

    let (clock, clock_source) =
        resolve_import_clock(collected.clock_from_account, capture.clock, &receipt)?;
    let sysvars = [
        sysvar::rent::ID,
        sysvar::epoch_schedule::ID,
        sysvar::stake_history::ID,
        sysvar::slot_hashes::ID,
        sysvar::epoch_rewards::ID,
        sysvar::last_restart_slot::ID,
        sysvar::recent_blockhashes::ID,
    ];
    let missing_sysvars = sysvars
        .into_iter()
        .filter(|id| {
            collected
                .records
                .get(id)
                .is_none_or(|account| account.lamports == 0)
        })
        .map(|id| id.to_string())
        .collect();
    let provenance = ImportProvenance {
        slot: capture.slot,
        transaction_index: capture.transaction_index,
        blockhash,
        signature: capture.signature.clone(),
        boundary_slot: boundary.slot,
        after_transaction_index: boundary.index,
        captured_accounts: collected.records.len(),
        absent_accounts: collected.absent,
        clock_source: clock_source.to_owned(),
        missing_sysvars,
        runtime_limitations: vec![
            "Historical active features, runtime revision, bank fee schedule, and builtin versions are unverified; the runner uses its pinned runtime.".into(),
            "The local replay skips recent blockhash age checks. The original queue, program cache, and slot-opening bank state are unavailable.".into(),
        ],
    };
    let fixture = Fixture {
        feature_activations: BTreeMap::new(),
        checks: None,
        node_capture: None,
        symbol_files: BTreeMap::new(),
        version: 1,
        archive: Some(provenance),
        name: format!("Historical candidate {}", capture.signature),
        clock,
        programs: vec![],
        accounts: collected.records.into_values().collect(),
        payer: None,
        instructions: vec![],
        transaction: Some(receipt.transaction.0),
    };
    fixture
        .inputs(Path::new("."))?
        .apply(&mut simulator)
        .context("restore historical accounts in the pinned runtime")?;
    verify_restored_accounts(&fixture, &simulator)?;
    Ok(fixture)
}

#[derive(Debug, Serialize)]
pub struct ReceiptComparison {
    pub slot: u64,
    pub signature: String,
    /// All compared fields match; a missing CU total makes this false.
    pub matches: bool,
    pub fields: BTreeMap<&'static str, &'static str>,
}

fn status_label(matches: Option<bool>) -> &'static str {
    match matches {
        Some(true) => "match",
        Some(false) => "different",
        None => "unrecorded",
    }
}

fn check_return_data(data: Option<ReturnData>, run: &Run) -> Result<Option<bool>> {
    data.map(|data| {
        ensure!(
            data.data.1 == "base64",
            "unsupported receipt return data encoding"
        );
        Ok(
            data.program_id == run.metadata.return_data.program_id.to_string()
                && STANDARD.decode(data.data.0)? == run.metadata.return_data.data,
        )
    })
    .transpose()
}

/// Compare a replay against the recorded fields of a base64 `getTransaction` response.
/// Matching fields attest only to these observations on the supplied transaction.
///
/// # Errors
///
/// Returns an error if the receipt is invalid, differs from the fixture's signed wire
/// transaction, or contains unsupported return-data encoding.
pub fn compare_receipt(
    receipt_bytes: &[u8],
    fixture: &Fixture,
    run: &Run,
) -> Result<ReceiptComparison> {
    let (receipt, tx) = Receipt::parse(receipt_bytes)?;
    let fixture_wire = fixture.transaction.as_ref().context(
        "receipt comparison requires a fixture containing the original signed wire transaction",
    )?;
    ensure!(
        STANDARD.decode(fixture_wire)? == STANDARD.decode(&receipt.transaction.0)?,
        "receipt and fixture contain different wire transactions"
    );
    let keys = receipt.account_keys(&tx)?;
    let meta = receipt.meta;
    let mut fields = BTreeMap::new();
    let mut record = |name, matches| {
        fields.insert(name, status_label(matches));
    };
    record(
        "signature",
        Some(tx.signatures[0] == run.metadata.signature),
    );
    record("slot", Some(receipt.slot == run.clock.slot));
    record(
        "err",
        Some(meta.err == serde_json::to_value(&run.transaction_error)?),
    );
    record("fee", Some(meta.fee == run.metadata.fee));
    record(
        "computeUnitsConsumed",
        meta.compute_units_consumed
            .map(|cu| cu == run.metadata.compute_units_consumed),
    );
    record(
        "logMessages",
        meta.log_messages.map(|logs| logs == run.metadata.logs),
    );
    record(
        "innerInstructions",
        meta.inner_instructions
            .as_ref()
            .map(|groups| inner_matches(groups, &run.metadata.inner_instructions)),
    );
    record(
        "accountKeys",
        Some(
            keys.iter()
                .map(ToString::to_string)
                .eq(run.balances.iter().map(|balance| balance.address.clone())),
        ),
    );
    record(
        "preBalances",
        Some(
            meta.pre_balances
                .iter()
                .copied()
                .eq(run.balances.iter().map(|entry| entry.pre)),
        ),
    );
    record(
        "postBalances",
        Some(
            meta.post_balances
                .iter()
                .copied()
                .eq(run.balances.iter().map(|entry| entry.post)),
        ),
    );
    record("returnData", check_return_data(meta.return_data, run)?);
    fields.insert(
        "preTokenBalanceEntries",
        check_token_entries(meta.pre_token_balances.as_deref(), |i| {
            run.balances.get(i)?.pre_token.as_ref()
        }),
    );
    fields.insert(
        "postTokenBalanceEntries",
        check_token_entries(meta.post_token_balances.as_deref(), |i| {
            run.balances.get(i)?.post_token.as_ref()
        }),
    );
    let matches = fields.values().all(|status| *status != "different")
        && meta.compute_units_consumed.is_some();
    Ok(ReceiptComparison {
        slot: receipt.slot,
        signature: tx.signatures[0].to_string(),
        matches,
        fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Signed local test transaction: transfer 1,234 lamports between two system accounts.
    const TRANSFER: &str = "AY8T5hEPGbStKwqCCmskHVLYhj7qZ3Z8/kl6y4Oceqen4ratPXXuJ9qIAOXqfG7XnfEzyMmuVQooU8ln44otCQkBAAEDA6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbgHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgIBAgIAAQwCAAAA0gQAAAAAAAA=";

    fn rpc_pair(method: &str, params: Value, result: Value) -> Value {
        json!({"request":{"id":1,"jsonrpc":"2.0","method":method,"params":params},
               "response":{"id":1,"jsonrpc":"2.0","result":result}})
    }

    fn captures() -> Result<(Value, Value)> {
        let wire = STANDARD.decode(TRANSFER)?;
        let tx: VersionedTransaction = wincode::deserialize_exact(&wire)?;
        let signature = tx.signatures[0].to_string();
        let program = litesvm::LiteSVM::new()
            .get_account(&system_program::ID)
            .context("missing System program")?;
        let balances = vec![10_000_000, 2_000_000, program.lamports];
        let receipt = json!({
            "id":1,"jsonrpc":"2.0","result":{
                "slot":100,"transaction":[TRANSFER,"base64"],
                "meta":{"fee":5000,"err":null,"computeUnitsConsumed":150,
                "preBalances":balances,"postBalances":[9_993_766,2_001_234,program.lamports]}}
        });
        let mut accounts = Vec::new();
        for (index, key) in tx.message.static_account_keys().iter().enumerate() {
            let (owner, data, executable, rent) = if *key == system_program::ID {
                (
                    program.owner,
                    program.data.as_slice(),
                    program.executable,
                    program.rent_epoch,
                )
            } else {
                (system_program::ID, &[][..], false, 0)
            };
            accounts.push(rpc_pair("getHistoricalAccountInfo",json!([key.to_string(),{"slot":100,"transactionIndex":0},{"encoding":"base64"}]),json!({
                "context":{"slot":101},"value":{"owner":owner.to_string(),"lamports":balances[index],"space":data.len(),
                "data":[STANDARD.encode(data),"base64"],"executable":executable,"rentEpoch":rent,"lastUpdatedAt":{"slot":90,"transactionIndex":null}}
            })));
        }
        let block = rpc_pair(
            "getBlock",
            json!([100,{"transactionDetails":"signatures"}]),
            json!({"blockhash":tx.message.recent_blockhash().to_string(),"parentSlot":97,"signatures":["previous",signature]}),
        );
        Ok((
            json!({"slot":100,"transactionIndex":1,"signature":signature,"accounts":accounts,"block":block}),
            receipt,
        ))
    }

    #[test]
    fn captured_wire_executes_and_receipt_comparison_finds_the_changed_field() -> Result<()> {
        let (capture, mut receipt) = captures()?;
        let imported = import_helius(
            &serde_json::to_vec(&capture)?,
            &serde_json::to_vec(&receipt)?,
        )?;
        assert!(
            !imported
                .archive
                .as_ref()
                .unwrap()
                .runtime_limitations
                .is_empty()
        );
        let run = crate::runner::run(&imported, Path::new("."))?;
        let check = compare_receipt(&serde_json::to_vec(&receipt)?, &imported, &run)?;
        assert!(check.matches, "receipt mismatch: {:?}", check.fields);
        assert_eq!(check.fields["logMessages"], "unrecorded");
        receipt["result"]["meta"]["innerInstructions"] = json!([{
            "index": 0, "instructions": [{"programIdIndex": 0, "accounts": [], "data": "", "stackHeight": 2}]
        }]);
        let changed = compare_receipt(&serde_json::to_vec(&receipt)?, &imported, &run)?;
        assert_eq!(changed.fields["innerInstructions"], "different");
        receipt["result"]["meta"]["innerInstructions"] = json!([]);
        receipt["result"]["meta"]["computeUnitsConsumed"] = json!(151);
        let check = compare_receipt(&serde_json::to_vec(&receipt)?, &imported, &run)?;
        assert!(!check.matches);
        assert_eq!(check.fields["computeUnitsConsumed"], "different");
        Ok(())
    }

    #[test]
    fn rejects_post_transaction_reads_even_when_response_context_looks_current() -> Result<()> {
        let (mut capture, receipt) = captures()?;
        capture["accounts"][0]["request"]["params"][1]["transactionIndex"] = json!(1);
        let err = import_helius(
            &serde_json::to_vec(&capture)?,
            &serde_json::to_vec(&receipt)?,
        )
        .unwrap_err();
        assert!(err.to_string().contains("wrong transaction boundary"));
        Ok(())
    }

    #[test]
    fn rejects_absence_that_would_leave_a_cached_builtin() -> Result<()> {
        let (mut capture, receipt) = captures()?;
        capture["accounts"][2]["response"]["result"]["value"] = Value::Null;
        let err = import_helius(
            &serde_json::to_vec(&capture)?,
            &serde_json::to_vec(&receipt)?,
        )
        .unwrap_err();
        assert!(err.to_string().contains("shadow a cached executable"));
        Ok(())
    }

    #[test]
    fn imports_upgradeable_elf_with_its_programdata() -> Result<()> {
        let (mut capture, receipt) = captures()?;
        let simulator = litesvm::LiteSVM::new();
        let token_program: Address = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA".parse()?;
        let elf = simulator
            .accounts_db()
            .try_program_elf_bytes(&token_program)
            .expect("preset token ELF");
        let id = Address::new_from_array([11; 32]);
        let programdata_id = Address::new_from_array([12; 32]);
        let mut program_bytes = 2u32.to_le_bytes().to_vec();
        program_bytes.extend_from_slice(programdata_id.as_ref());
        let mut programdata = vec![0; 45];
        programdata[0] = 3;
        programdata.extend_from_slice(elf);
        let captures = capture["accounts"].as_array_mut().unwrap();
        for (address, executable, data) in [
            (id, true, program_bytes),
            (programdata_id, false, programdata),
        ] {
            captures.push(rpc_pair("getHistoricalAccountInfo",json!([address.to_string(),{"slot":100,"transactionIndex":0},{"encoding":"base64"}]),json!({
                "context":{"slot":101},"value":{"owner":bpf_loader_upgradeable::ID.to_string(),"lamports":1_000_000,"space":data.len(),
                "data":[STANDARD.encode(&data),"base64"],"executable":executable,"rentEpoch":0,"lastUpdatedAt":{"slot":90,"transactionIndex":null}}
            })));
        }
        let imported = import_helius(
            &serde_json::to_vec(&capture)?,
            &serde_json::to_vec(&receipt)?,
        )?;
        let mut restored = litesvm::LiteSVM::new();
        imported.inputs(Path::new("."))?.apply(&mut restored)?;
        assert_eq!(restored.accounts_db().try_program_elf_bytes(&id)?, elf);
        capture["accounts"].as_array_mut().unwrap().pop();
        let err = import_helius(
            &serde_json::to_vec(&capture)?,
            &serde_json::to_vec(&receipt)?,
        )
        .unwrap_err();
        assert!(err.to_string().contains(&programdata_id.to_string()));
        Ok(())
    }

    #[test]
    fn first_transaction_uses_parent_close_across_skipped_slots() -> Result<()> {
        let (mut capture, receipt) = captures()?;
        capture["block"]["response"]["result"]["signatures"] = json!([capture["signature"]]);
        capture["transactionIndex"] = json!(0);
        for pair in capture["accounts"].as_array_mut().unwrap() {
            pair["request"]["params"][1] = json!({"slot":97});
        }
        let archive = import_helius(
            &serde_json::to_vec(&capture)?,
            &serde_json::to_vec(&receipt)?,
        )?;
        assert_eq!(archive.archive.as_ref().unwrap().boundary_slot, 97);
        assert_eq!(
            archive.archive.as_ref().unwrap().after_transaction_index,
            None
        );
        Ok(())
    }
}

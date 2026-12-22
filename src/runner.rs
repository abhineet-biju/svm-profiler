//! Execute a transaction with and without instrumentation and compare both outcomes.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use litesvm::{
    InvocationInspectCallback, LiteSVM,
    types::{TransactionMetadata, TransactionResult},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solana_account::ReadableAccount;
use solana_address::Address;
use solana_clock::Clock;
use solana_loader_v3_interface::state::UpgradeableLoaderState;
use solana_loader_v4_interface::state::LoaderV4State;
use solana_message::AddressLoader;
use solana_program_runtime::invoke_context::InvokeContext;
use solana_sdk_ids::{bpf_loader, bpf_loader_deprecated, bpf_loader_upgradeable, loader_v4};
use solana_transaction::{sanitized::SanitizedTransaction, versioned::VersionedTransaction};
use solana_transaction_error::TransactionError;

use crate::{
    fixture::Fixture,
    meter::{self, MeterTrace},
    stack::{self, StackEntry},
};

#[derive(Debug)]
pub struct Run {
    pub metadata: TransactionMetadata,
    pub error: Option<String>,
    pub transaction_error: Option<TransactionError>,
    pub frames: Vec<Frame>,
    pub meter: MeterTrace,
    pub elfs: BTreeMap<String, Vec<u8>>,
    pub account_changes: Vec<AccountChange>,
    /// Account balances in the runtime's resolved message order.
    pub balances: Vec<Balance>,
    /// Digest of the message, initial accounts and environment, excluding executable bytes.
    pub input_sha256: String,
    pub clock: Clock,
    pub feature_set_sha256: String,
    /// Rent initialized by `LiteSVM` for file-based program storage read by this message.
    pub synthetic_program_rent: BTreeMap<String, u64>,
}

#[derive(Debug)]
pub struct Frame {
    pub index: usize,
    pub parent: Option<usize>,
    pub depth: usize,
    pub program_id: String,
    pub instruction_data: Vec<u8>,
    /// Each entry is the VM's instruction index, in execution order.
    pub pcs: Vec<u64>,
    /// One physical guest call-chain ID per PC. Zero is the invocation entry.
    pub stack_ids: Vec<u32>,
    pub stacks: Vec<StackEntry>,
    /// Register zero at the final root EXIT. A trap before that instruction has no status.
    pub returned_status: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDigest {
    pub owner: String,
    pub lamports: u64,
    pub executable: bool,
    pub rent_epoch: u64,
    pub data_len: usize,
    pub data_sha256: String,
}

impl AccountDigest {
    fn read(account: &impl ReadableAccount) -> Self {
        Self::with_data(account, account.data())
    }

    fn with_data(account: &impl ReadableAccount, data: &[u8]) -> Self {
        Self {
            owner: account.owner().to_string(),
            lamports: account.lamports(),
            executable: account.executable(),
            rent_epoch: account.rent_epoch(),
            data_len: data.len(),
            data_sha256: hex::encode(Sha256::digest(data)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountChange {
    pub address: String,
    pub before: Option<AccountDigest>,
    pub after: Option<AccountDigest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Balance {
    pub address: String,
    pub pre: u64,
    pub post: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_token: Option<TokenBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_token: Option<TokenBalance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenBalance {
    pub program: String,
    pub mint: String,
    pub owner: String,
    pub amount: u64,
}

impl TokenBalance {
    fn read(svm: &LiteSVM, address: &Address) -> Option<Self> {
        let account = svm.accounts_db().get_account_ref(address)?;
        let program = account.owner();
        let holding = spl_generic_token::generic_token::Account::unpack(account.data(), program)?;
        Some(Self {
            program: program.to_string(),
            mint: holding.mint.to_string(),
            owner: holding.owner.to_string(),
            amount: holding.amount,
        })
    }
}

/// Runs an offline fixture. Both executions load the same program and account bytes.
///
/// # Errors
///
/// Returns an error if the fixture is invalid, the uninstrumented and traced VMs diverge,
/// or guest call stack reconstruction fails.
pub fn run(fixture: &Fixture, base_dir: &Path) -> Result<Run> {
    run_with_poststate(fixture, base_dir).map(|(run, _)| run)
}

/// Retain the uninstrumented VM's committed account state after comparing both executions.
///
/// # Errors
///
/// Returns an error if the fixture is invalid, the uninstrumented and traced VMs diverge,
/// or guest call stack reconstruction fails.
pub fn run_with_poststate(fixture: &Fixture, base_dir: &Path) -> Result<(Run, LiteSVM)> {
    let inputs = fixture.inputs(base_dir)?;
    let generated = inputs.generated_storage();
    let (stock, traced) = std::thread::scope(|scope| {
        let traced_handle = scope.spawn(|| fixture.prepare_vm(tracing_vm(), &inputs));
        let stock = fixture.prepare_vm(LiteSVM::new_debuggable(false), &inputs);
        let traced = traced_handle
            .join()
            .expect("traced VM preparation thread panicked");
        Ok::<_, anyhow::Error>((stock?, traced?))
    })?;
    let tx = fixture.message(&stock)?;
    compare(stock, traced, &tx, &generated)
}

fn tracing_vm() -> LiteSVM {
    meter::instrument(LiteSVM::new_debuggable(true)).with_default_programs()
}

fn accounts_equal(
    left: Option<&impl ReadableAccount>,
    right: Option<&impl ReadableAccount>,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.lamports() == b.lamports()
                && a.executable() == b.executable()
                && a.rent_epoch() == b.rent_epoch()
                && a.owner() == b.owner()
                && a.data() == b.data()
        }
        (Some(_), None) | (None, Some(_)) => false,
    }
}

/// Lightweight fingerprint used only to skip redundant SHA-256 on readonly accounts.
#[derive(Clone, Copy, PartialEq, Eq)]
struct QuickFingerprint {
    owner: Address,
    lamports: u64,
    executable: bool,
    rent_epoch: u64,
    data_len: usize,
    data_crc32: u32,
}

impl QuickFingerprint {
    fn read(account: &impl ReadableAccount) -> Self {
        Self {
            owner: *account.owner(),
            lamports: account.lamports(),
            executable: account.executable(),
            rent_epoch: account.rent_epoch(),
            data_len: account.data().len(),
            data_crc32: crc32fast::hash(account.data()),
        }
    }
}

struct InitialAccount {
    lamports: u64,
    writable: bool,
    /// Full digest when needed by `input_digest` or change tracking; deferred for readonly ELFs.
    digest: Option<AccountDigest>,
    /// Fast fingerprint for readonly accounts so unchanged multi-MB buffers avoid re-hashing.
    readonly_fingerprint: Option<QuickFingerprint>,
}

type InitialMap = BTreeMap<Address, InitialAccount>;

#[derive(Default)]
struct Observation {
    stack_error: Option<anyhow::Error>,
    frames: Vec<Frame>,
    elfs: BTreeMap<String, Vec<u8>>,
}

#[derive(Clone, Default)]
struct Observer(Arc<Mutex<Observation>>);

impl Observer {
    fn finish(self) -> Observation {
        std::mem::take(&mut *self.0.lock().expect("execution observer lock poisoned"))
    }
}

impl InvocationInspectCallback for Observer {
    fn before_invocation(
        &self,
        _: &LiteSVM,
        _: &SanitizedTransaction,
        _: &[u16],
        context: &mut InvokeContext,
        _: bool,
    ) {
        meter::instrument_invocations(context);
    }

    fn after_invocation(
        &self,
        svm: &LiteSVM,
        _: &SanitizedTransaction,
        _: &[u16],
        ctx: &InvokeContext,
        tracing: bool,
    ) {
        if !tracing {
            return;
        }
        let mut observed = self.0.lock().expect("execution observer lock poisoned");
        let tx = &ctx.transaction_context;
        let count = tx.get_instruction_trace_length();
        observed.frames.reserve(count);
        for index in 0..count {
            let Ok(ix) = tx.get_instruction_context_at_index_in_trace(index) else {
                continue;
            };
            let Ok(id) = ix.get_program_key() else {
                continue;
            };
            let key = id.to_string();
            if !observed.elfs.contains_key(&key)
                && let Ok(elf) = svm.accounts_db().try_program_elf_bytes(id)
            {
                observed.elfs.insert(key.clone(), elf.to_vec());
            }
            let depth = ix.get_stack_height();
            observed.frames.push(Frame {
                index,
                parent: (depth > 1).then(|| ix.get_index_of_caller()),
                depth,
                program_id: key,
                instruction_data: ix.get_instruction_data().to_vec(),
                pcs: Vec::new(),
                stack_ids: Vec::new(),
                stacks: Vec::new(),
                returned_status: None,
            });
        }
        // Agave presents completed register traces in return order, including CPIs.
        let observation = std::cell::RefCell::new(&mut *observed);
        ctx.iterate_vm_traces(&|ix, executable, regs| {
            let mut state = observation.borrow_mut();
            let trace_index = ix.get_index_in_trace();
            let frame = if state
                .frames
                .get(trace_index)
                .is_some_and(|f| f.index == trace_index)
            {
                state.frames.get_mut(trace_index)
            } else {
                state.frames.iter_mut().find(|f| f.index == trace_index)
            };
            if let Some(frame) = frame {
                match stack::trace(executable, regs) {
                    Ok(trace) => {
                        frame.pcs = trace.pcs;
                        frame.stack_ids = trace.ids;
                        frame.stacks = trace.stacks;
                        frame.returned_status = trace.returned_status;
                    }
                    Err(error) => {
                        state.stack_error = Some(
                            error.context(format!("guest call stack for frame {trace_index}")),
                        );
                    }
                }
            }
        });
    }
}

struct ResolvedAccounts {
    ordered: Vec<Address>,
    watched: BTreeSet<Address>,
    writable: BTreeSet<Address>,
}

fn resolve_accounts(tx: &VersionedTransaction, svm: &LiteSVM) -> ResolvedAccounts {
    let static_keys = tx.message.static_account_keys();
    let mut ordered = static_keys.to_vec();
    let mut writable: BTreeSet<Address> = static_keys
        .iter()
        .enumerate()
        .filter_map(|(i, &key)| {
            tx.message
                .is_maybe_writable_with_reserved_addresses(i, None::<&BTreeSet<Address>>)
                .then_some(key)
        })
        .collect();
    let mut lookup_tables = Vec::new();
    if let Some(lookups) = tx.message.address_table_lookups() {
        lookup_tables.extend(lookups.iter().map(|lookup| lookup.account_key));
        if let Ok(loaded) = svm.accounts_db().load_addresses(lookups) {
            writable.extend(loaded.writable.iter().copied());
            ordered.extend(loaded.writable);
            ordered.extend(loaded.readonly);
        }
    }
    let watched = ordered.iter().copied().chain(lookup_tables).collect();
    ResolvedAccounts {
        ordered,
        watched,
        writable,
    }
}

fn find_elf_offsets(watched: &BTreeSet<Address>, svm: &LiteSVM) -> BTreeMap<Address, usize> {
    // A versioned program can also pass its own ProgramData to an instruction.
    // Keep the deployment header when excluding that program's code from the workload.
    let mut elf_offsets = BTreeMap::new();
    for address in watched {
        let Some(account) = svm.accounts_db().get_account_ref(address) else {
            continue;
        };
        if !account.executable() {
            continue;
        }
        let owner = account.owner();
        if owner == &bpf_loader_upgradeable::ID {
            if let Ok(UpgradeableLoaderState::Program {
                programdata_address,
            }) = wincode::deserialize(account.data())
            {
                elf_offsets.insert(
                    programdata_address,
                    UpgradeableLoaderState::size_of_programdata_metadata(),
                );
            }
        } else if owner == &loader_v4::ID {
            elf_offsets.insert(*address, LoaderV4State::program_data_offset());
        } else if owner == &bpf_loader::ID || owner == &bpf_loader_deprecated::ID {
            elf_offsets.insert(*address, 0);
        }
    }
    elf_offsets
}

fn snapshot_initial_accounts(
    resolved: &ResolvedAccounts,
    elf_offsets: &BTreeMap<Address, usize>,
    stock: &LiteSVM,
    traced: &LiteSVM,
) -> Result<InitialMap> {
    let mut initial = InitialMap::new();
    for &address in &resolved.watched {
        let stock_acc = stock.accounts_db().get_account_ref(&address);
        let traced_acc = traced.accounts_db().get_account_ref(&address);
        ensure!(
            accounts_equal(stock_acc, traced_acc),
            "setup produced different state for {address}"
        );
        if stock_acc.is_some_and(ReadableAccount::executable) {
            ensure!(
                stock.accounts_db().try_program_elf_bytes(&address).ok()
                    == traced.accounts_db().try_program_elf_bytes(&address).ok(),
                "setup produced different program bytes for {address}"
            );
        }
        let writable = resolved.writable.contains(&address);
        let skip_full_hash = !writable && elf_offsets.contains_key(&address);
        let (lamports, digest, readonly_fingerprint) = match stock_acc {
            None => (0, None, None),
            Some(acc) => {
                let digest = (!skip_full_hash).then(|| AccountDigest::read(acc));
                let fp = (!writable).then(|| QuickFingerprint::read(acc));
                (acc.lamports(), digest, fp)
            }
        };
        initial.insert(
            address,
            InitialAccount {
                lamports,
                writable,
                digest,
                readonly_fingerprint,
            },
        );
    }
    Ok(initial)
}

fn split_result(result: TransactionResult) -> (TransactionMetadata, Option<TransactionError>) {
    match result {
        Ok(meta) => (meta, None),
        Err(failure) => (failure.meta, Some(failure.err)),
    }
}

fn collect_account_changes(
    initial: InitialMap,
    stock: &LiteSVM,
    traced: &LiteSVM,
) -> Result<Vec<AccountChange>> {
    let mut changes = Vec::new();
    for (address, before) in initial {
        let stock_after = stock.accounts_db().get_account_ref(&address);
        let traced_after = traced.accounts_db().get_account_ref(&address);
        ensure!(
            accounts_equal(stock_after, traced_after),
            "traced post-account differs from reference for {address}"
        );
        if !before.writable {
            let after_fp = stock_after.map(QuickFingerprint::read);
            if after_fp == before.readonly_fingerprint {
                continue;
            }
            // A readonly account mutated unexpectedly; materialize full digests for reporting.
            let after = stock_after.map(AccountDigest::read);
            if before.digest != after {
                changes.push(AccountChange {
                    address: address.to_string(),
                    before: before.digest,
                    after,
                });
            }
            continue;
        }
        let after = stock_after.map(AccountDigest::read);
        if before.digest != after {
            changes.push(AccountChange {
                address: address.to_string(),
                before: before.digest,
                after,
            });
        }
    }
    Ok(changes)
}

fn compare(
    mut stock: LiteSVM,
    mut traced: LiteSVM,
    tx: &VersionedTransaction,
    generated: &BTreeSet<Address>,
) -> Result<(Run, LiteSVM)> {
    tx.sanitize().context("sanitize transaction")?;
    let environment = Environment::read(&stock)?;
    ensure!(
        environment.matches(&stock, &traced),
        "setup produced different runtime environments"
    );
    let trace_observer = Observer::default();
    traced.set_invocation_inspect_callback(trace_observer.clone());

    let resolved = resolve_accounts(tx, &stock);
    ensure!(
        resolved.ordered == resolve_accounts(tx, &traced).ordered,
        "setup produced different lookup table addresses"
    );
    let elf_offsets = find_elf_offsets(&resolved.watched, &stock);
    let initial = snapshot_initial_accounts(&resolved, &elf_offsets, &stock, &traced)?;
    let synthetic_program_rent: BTreeMap<_, _> = generated
        .iter()
        .filter_map(|addr| {
            let entry = initial.get(addr)?;
            // Only present accounts carry rent.
            (entry.digest.is_some() || entry.readonly_fingerprint.is_some())
                .then(|| (addr.to_string(), entry.lamports))
        })
        .collect();
    let input_sha256 = environment.input_digest(tx, &initial, &elf_offsets, &stock, generated)?;
    let pre_tokens: Vec<_> = resolved
        .ordered
        .iter()
        .map(|key| TokenBalance::read(&stock, key))
        .collect();

    let ((reference_meta, reference_error), ((meta, error), meter)) = std::thread::scope(|scope| {
        let traced_handle =
            scope.spawn(|| meter::capture(|| split_result(traced.send_transaction(tx.clone()))));
        let reference = split_result(stock.send_transaction(tx.clone()));
        let traced_result = traced_handle
            .join()
            .expect("traced transaction execution thread panicked");
        (reference, traced_result)
    });

    ensure!(
        error == reference_error,
        "traced status differs from reference: traced {error:?}, reference {reference_error:?}"
    );
    ensure!(
        meta.compute_units_consumed == reference_meta.compute_units_consumed,
        "traced meter {} CU differs from reference {} CU",
        meta.compute_units_consumed,
        reference_meta.compute_units_consumed
    );
    ensure!(
        meta == reference_meta,
        "traced receipt differs from reference in logs, inner instructions, signature, fee or return data"
    );
    let mut observed = trace_observer.finish();
    if let Some(error) = observed.stack_error {
        return Err(error);
    }
    let balances = resolved
        .ordered
        .iter()
        .zip(pre_tokens)
        .map(|(address, pre_token)| Balance {
            address: address.to_string(),
            pre: initial.get(address).map_or(0, |account| account.lamports),
            post: stock.get_balance(address).unwrap_or(0),
            pre_token,
            post_token: TokenBalance::read(&stock, address),
        })
        .collect();
    let changes = collect_account_changes(initial, &stock, &traced)?;

    if let Some(TransactionError::InstructionError(last, _)) = error.as_ref() {
        observed
            .frames
            .retain(|frame| frame.parent.is_some() || frame.index <= usize::from(*last));
    }
    let executed: BTreeSet<_> = observed
        .frames
        .iter()
        .map(|frame| &frame.program_id)
        .collect();
    observed.elfs.retain(|key, _| executed.contains(key));
    let run = Run {
        metadata: meta,
        error: error.as_ref().map(ToString::to_string),
        transaction_error: error,
        frames: observed.frames,
        meter,
        elfs: observed.elfs,
        account_changes: changes,
        balances,
        input_sha256,
        clock: environment.clock,
        feature_set_sha256: environment.features,
        synthetic_program_rent,
    };
    Ok((run, stock))
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Environment {
    features: String,
    clock: Clock,
    sysvars: BTreeMap<String, AccountDigest>,
    fee_structure: String,
    compute_budget: String,
    epoch_total_stake: u64,
    epoch_vote_stakes: BTreeMap<String, u64>,
    check_signatures: bool,
    check_blockhash: bool,
    blockhash: String,
    log_bytes_limit: Option<usize>,
}

impl Environment {
    fn read(svm: &LiteSVM) -> Result<Self> {
        let features: BTreeMap<_, _> = svm
            .get_feature_set_ref()
            .active()
            .iter()
            .map(|(id, slot)| (id.to_string(), *slot))
            .collect();
        let sysvars = svm
            .get_program_accounts(&solana_sdk_ids::sysvar::ID)
            .into_iter()
            .map(|(address, account)| (address.to_string(), AccountDigest::read(&account)))
            .collect();
        Ok(Self {
            features: hex::encode(Sha256::digest(serde_json::to_vec(&features)?)),
            clock: svm.get_sysvar(),
            sysvars,
            fee_structure: format!("{:?}", svm.get_fee_structure()),
            compute_budget: format!("{:?}", svm.get_compute_budget()),
            epoch_total_stake: svm.epoch_total_stake(),
            epoch_vote_stakes: svm
                .epoch_vote_stakes()
                .map(|(id, amount)| (id.to_string(), *amount))
                .collect(),
            check_signatures: svm.get_sigverify(),
            check_blockhash: svm.get_blockhash_check(),
            blockhash: svm.latest_blockhash().to_string(),
            log_bytes_limit: svm.get_log_bytes_limit(),
        })
    }

    /// Compare two VMs directly without re-serializing or re-hashing `other`.
    fn matches(&self, stock: &LiteSVM, other: &LiteSVM) -> bool {
        if stock.get_feature_set_ref().active() != other.get_feature_set_ref().active()
            || self.clock != other.get_sysvar::<Clock>()
            || stock.get_fee_structure() != other.get_fee_structure()
            || stock.get_compute_budget() != other.get_compute_budget()
            || self.epoch_total_stake != other.epoch_total_stake()
            || self.check_signatures != other.get_sigverify()
            || self.check_blockhash != other.get_blockhash_check()
            || stock.latest_blockhash() != other.latest_blockhash()
            || self.log_bytes_limit != other.get_log_bytes_limit()
        {
            return false;
        }
        let other_stakes: BTreeMap<_, _> = other
            .epoch_vote_stakes()
            .map(|(id, amount)| (id.to_string(), *amount))
            .collect();
        if self.epoch_vote_stakes != other_stakes {
            return false;
        }
        let stock_sysvars = stock
            .accounts_db()
            .inner
            .iter()
            .filter(|(_, acc)| acc.owner() == &solana_sdk_ids::sysvar::ID);
        let mut count = 0usize;
        for (id, acc) in stock_sysvars {
            count += 1;
            if !accounts_equal(Some(acc), other.accounts_db().get_account_ref(id)) {
                return false;
            }
        }
        let other_count = other
            .accounts_db()
            .inner
            .values()
            .filter(|acc| acc.owner() == &solana_sdk_ids::sysvar::ID)
            .count();
        count == other_count
    }

    fn input_digest(
        &self,
        tx: &VersionedTransaction,
        accounts: &InitialMap,
        elf_offsets: &BTreeMap<Address, usize>,
        svm: &LiteSVM,
        generated: &BTreeSet<Address>,
    ) -> Result<String> {
        let mut hash = Sha256::new();
        hash.update(b"svm-profiler/input/v1");
        hash.update(Sha256::digest(wincode::serialize(tx)?));
        hash.update(Sha256::digest(serde_json::to_vec(self)?));
        for (address, entry) in accounts {
            hash.update(address.as_ref());
            if let Some(&offset) = elf_offsets.get(address)
                && (entry.digest.is_some() || entry.readonly_fingerprint.is_some())
            {
                let raw = svm
                    .accounts_db()
                    .get_account_ref(address)
                    .context("missing executable storage")?;
                let header = raw
                    .data()
                    .get(..offset)
                    .context("truncated loader metadata")?;
                let mut metadata = AccountDigest::with_data(raw, header);
                if generated.contains(address) {
                    metadata.lamports = 0;
                }
                hash.update(Sha256::digest(serde_json::to_vec(&metadata)?));
            } else {
                hash.update(Sha256::digest(serde_json::to_vec(&entry.digest)?));
            }
        }
        Ok(hex::encode(hash.finalize()))
    }
}

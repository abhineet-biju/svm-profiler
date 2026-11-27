//! Execute a transaction with and without instrumentation and compare both outcomes.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use litesvm::{InvocationInspectCallback, LiteSVM, types::TransactionMetadata};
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
    /// Rent initialized by LiteSVM for file-based program storage read by this message.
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
        Self {
            owner: account.owner().to_string(),
            lamports: account.lamports(),
            executable: account.executable(),
            rent_epoch: account.rent_epoch(),
            data_len: account.data().len(),
            data_sha256: hex::encode(Sha256::digest(account.data())),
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
pub fn run(fixture: &Fixture, base_dir: &Path) -> Result<Run> {
    run_with_poststate(fixture, base_dir).map(|(run, _)| run)
}

/// Retain the uninstrumented VM's committed account state after comparing both executions.
pub fn run_with_poststate(fixture: &Fixture, base_dir: &Path) -> Result<(Run, LiteSVM)> {
    let inputs = fixture.inputs(base_dir)?;
    let stock = fixture.prepare_vm(LiteSVM::new_debuggable(false), &inputs)?;
    let tx = fixture.message(&stock)?;
    let traced = fixture.prepare_vm(tracing_vm(), &inputs)?;
    compare(stock, traced, &tx, &inputs.generated_storage())
}

fn tracing_vm() -> LiteSVM {
    meter::instrument(LiteSVM::new_debuggable(true)).with_default_programs()
}

type AccountMap = BTreeMap<Address, Option<AccountDigest>>;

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

fn snapshot(svm: &LiteSVM, address: &Address) -> Option<AccountDigest> {
    svm.accounts_db()
        .get_account_ref(address)
        .map(AccountDigest::read)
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
        for index in 0..tx.get_instruction_trace_length() {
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
            if let Some(frame) = state
                .frames
                .iter_mut()
                .find(|f| f.index == ix.get_index_in_trace())
            {
                match stack::trace(executable, regs) {
                    Ok(trace) => {
                        frame.pcs = trace.pcs;
                        frame.stack_ids = trace.ids;
                        frame.stacks = trace.stacks;
                        frame.returned_status = trace.returned_status;
                    }
                    Err(error) => {
                        state.stack_error = Some(error.context(format!(
                            "guest call stack for frame {}",
                            ix.get_index_in_trace()
                        )));
                    }
                }
            }
        });
    }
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
        environment == Environment::read(&traced)?,
        "setup produced different runtime environments"
    );
    let trace_observer = Observer::default();
    traced.set_invocation_inspect_callback(trace_observer.clone());

    let resolve_keys = |svm: &LiteSVM| {
        let mut keys = tx.message.static_account_keys().to_vec();
        if let Some(lookups) = tx.message.address_table_lookups()
            && let Ok(loaded) = svm.accounts_db().load_addresses(lookups)
        {
            keys.extend(loaded.writable);
            keys.extend(loaded.readonly);
        }
        keys
    };
    let resolved = resolve_keys(&stock);
    ensure!(
        resolved == resolve_keys(&traced),
        "setup produced different lookup table addresses"
    );
    let lookup_tables = tx
        .message
        .address_table_lookups()
        .unwrap_or_default()
        .iter()
        .map(|lookup| lookup.account_key);
    let watched: BTreeSet<_> = resolved.iter().copied().chain(lookup_tables).collect();
    let mut initial = AccountMap::new();
    for address in watched {
        let before = snapshot(&stock, &address);
        ensure!(
            before == snapshot(&traced, &address),
            "setup produced different state for {address}"
        );
        if before.as_ref().is_some_and(|a| a.executable) {
            ensure!(
                stock.accounts_db().try_program_elf_bytes(&address).ok()
                    == traced.accounts_db().try_program_elf_bytes(&address).ok(),
                "setup produced different program bytes for {address}"
            );
        }
        initial.insert(address, before);
    }
    let synthetic_program_rent: BTreeMap<_, _> = generated
        .iter()
        .filter_map(|addr| {
            initial
                .get(addr)?
                .as_ref()
                .map(|a| (addr.to_string(), a.lamports))
        })
        .collect();
    let input_sha256 = environment.input_digest(tx, &initial, &stock, generated)?;
    let pre_tokens: Vec<_> = resolved
        .iter()
        .map(|key| TokenBalance::read(&stock, key))
        .collect();
    let reference = stock.send_transaction(tx.clone());
    let split = |result: litesvm::types::TransactionResult| match result {
        Ok(meta) => (meta, None),
        Err(failure) => (failure.meta, Some(failure.err)),
    };
    let ((meta, error), meter) = meter::capture(|| split(traced.send_transaction(tx.clone())));
    let (reference_meta, reference_error) = split(reference);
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
        .iter()
        .zip(pre_tokens)
        .map(|(address, pre_token)| Balance {
            address: address.to_string(),
            pre: initial
                .get(address)
                .and_then(Option::as_ref)
                .map_or(0, |account| account.lamports),
            post: stock.get_balance(address).unwrap_or(0),
            pre_token,
            post_token: TokenBalance::read(&stock, address),
        })
        .collect();
    let mut changes = Vec::new();
    for (address, before) in initial {
        let after = snapshot(&stock, &address);
        ensure!(
            after == snapshot(&traced, &address),
            "traced post-account differs from reference for {address}"
        );
        if before != after {
            changes.push(AccountChange {
                address: address.to_string(),
                before,
                after,
            });
        }
    }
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

    fn input_digest(
        &self,
        tx: &VersionedTransaction,
        accounts: &AccountMap,
        svm: &LiteSVM,
        generated: &BTreeSet<Address>,
    ) -> Result<String> {
        // A versioned program can also pass its own ProgramData to an instruction.
        // Keep the deployment header when excluding that program's code from the workload.
        let mut elf_offsets = BTreeMap::new();
        for address in accounts.keys() {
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
        let mut hash = Sha256::new();
        hash.update(b"svm-profiler/input/v1");
        hash.update(Sha256::digest(wincode::serialize(tx)?));
        hash.update(Sha256::digest(serde_json::to_vec(self)?));
        for (address, account) in accounts {
            hash.update(address.as_ref());
            if let Some(&offset) = elf_offsets.get(address)
                && let Some(digest) = account
            {
                let raw = svm
                    .accounts_db()
                    .get_account_ref(address)
                    .context("missing executable storage")?;
                let header = raw
                    .data()
                    .get(..offset)
                    .context("truncated loader metadata")?;
                let mut metadata = digest.clone();
                metadata.data_sha256 = hex::encode(Sha256::digest(header));
                metadata.data_len = header.len();
                if generated.contains(address) {
                    metadata.lamports = 0;
                }
                hash.update(Sha256::digest(serde_json::to_vec(&metadata)?));
            } else {
                hash.update(Sha256::digest(serde_json::to_vec(account)?));
            }
        }
        Ok(hex::encode(hash.finalize()))
    }
}

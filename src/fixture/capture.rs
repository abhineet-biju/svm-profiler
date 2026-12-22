use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use litesvm::LiteSVM;
use solana_account::{Account, ReadableAccount};
use solana_address::Address;
use solana_loader_v3_interface::state::UpgradeableLoaderState;
use solana_loader_v4_interface::state::LoaderV4State;
use solana_message::AddressLoader;
use solana_program_runtime::program_cache_entry::ProgramCacheEntryType;
use solana_sdk_ids::{
    bpf_loader, bpf_loader_deprecated, bpf_loader_upgradeable, loader_v4, native_loader, sysvar,
};
use solana_transaction::versioned::VersionedTransaction;

use super::{Fixture, FixtureAccount, ReplayChecks};

fn programdata_address(bytes: &[u8]) -> Result<Address> {
    let state = wincode::deserialize(bytes).context("decode upgradeable program account")?;
    let UpgradeableLoaderState::Program {
        programdata_address,
    } = state
    else {
        bail!("upgradeable executable account has no ProgramData reference")
    };
    Ok(programdata_address)
}

fn elf_loader(id: &Address) -> bool {
    [
        bpf_loader::ID,
        bpf_loader_deprecated::ID,
        bpf_loader_upgradeable::ID,
        loader_v4::ID,
    ]
    .contains(id)
}

fn verify_capture_runtime(
    svm: &LiteSVM,
    preset: &LiteSVM,
    tx: &VersionedTransaction,
) -> Result<()> {
    ensure!(
        svm.get_feature_set_ref().active() == preset.get_feature_set_ref().active(),
        "capture requires the pinned LiteSVM mainnet feature set"
    );
    ensure!(
        svm.get_compute_budget().is_none(),
        "capture requires a transaction compute budget; a global compute budget override is active"
    );
    ensure!(
        svm.get_fee_structure() == preset.get_fee_structure(),
        "capture cannot restore a custom fee schedule"
    );
    ensure!(
        svm.epoch_total_stake() == 0 && svm.epoch_vote_stakes().next().is_none(),
        "capture cannot restore custom epoch stake weights"
    );
    ensure!(
        svm.get_transaction(
            tx.signatures
                .first()
                .context("transaction has no signature slots")?
        )
        .is_none(),
        "capture the transaction before submission"
    );
    let registry = |vm: &LiteSVM| {
        vm.accounts_db()
            .environments
            .get_env_for_execution()
            .get_function_registry()
            .iter()
            .map(|(key, (_, (function, jit)))| (key, function as usize, jit as usize))
            .collect::<Vec<_>>()
    };
    ensure!(
        registry(svm) == registry(preset),
        "capture cannot restore custom host syscalls"
    );
    for (id, account) in &svm.accounts_db().inner {
        if account.owner() == &native_loader::ID && account.executable() {
            let entrypoint = |vm: &LiteSVM| {
                let entry = vm.accounts_db().programs_cache.find(id)?;
                let ProgramCacheEntryType::Builtin(program) = &entry.program else {
                    return None;
                };
                let (_, (function, _)) = program
                    .get_function_registry()
                    .lookup_by_name(b"entrypoint")?;
                Some(function as usize)
            };
            ensure!(
                entrypoint(svm) == entrypoint(preset),
                "capture cannot restore custom native builtin {id}"
            );
        }
    }
    Ok(())
}

fn collect_captured_keys(
    svm: &LiteSVM,
    preset: &LiteSVM,
    tx: &VersionedTransaction,
) -> Result<(BTreeSet<Address>, BTreeSet<Address>)> {
    let mut keys: BTreeSet<_> = tx.message.static_account_keys().iter().copied().collect();
    if let Some(tables) = tx.message.address_table_lookups() {
        let loaded = svm
            .accounts_db()
            .load_addresses(tables)
            .context("resolve captured address lookup tables")?;
        keys.extend(tables.iter().map(|table| table.account_key));
        keys.extend(loaded.writable);
        keys.extend(loaded.readonly);
    }
    // Sysvars can be read through a syscall without appearing in the message.
    for vm in [svm, preset] {
        keys.extend(
            vm.accounts_db()
                .inner
                .iter()
                .filter_map(|(id, a)| (a.owner() == &sysvar::ID).then_some(*id)),
        );
    }
    let mut binaries = BTreeSet::new();
    for id in &keys {
        let Some(account) = svm.accounts_db().get_account_ref(id) else {
            continue;
        };
        if !account.executable() || account.owner() == &native_loader::ID {
            continue;
        }
        ensure!(
            elf_loader(account.owner()),
            "unknown loader {} for {}",
            account.owner(),
            id
        );
        binaries.insert(*id);
        if account.owner() == &bpf_loader_upgradeable::ID {
            binaries.insert(programdata_address(account.data())?);
        }
    }
    keys.extend(&binaries);
    Ok((keys, binaries))
}

impl Fixture {
    /// Freeze a prepared `LiteSVM` transaction for offline profiling and binary comparison.
    ///
    /// Call before submitting the transaction. The returned JSON-serializable fixture contains
    /// the signed wire message, the referenced guest binaries and the accounts used by the
    /// message or syscalls. Capturing simulates on both the original and reconstructed VM
    /// and leaves the caller's bank unchanged.
    ///
    /// # Errors
    ///
    /// Returns an error for history-dependent transactions, custom host builtins/syscalls,
    /// or configurations outside the pinned fee, stake, feature and transaction-budget model.
    pub fn capture(
        svm: &LiteSVM,
        tx: &VersionedTransaction,
        name: impl Into<String>,
    ) -> Result<Self> {
        tx.sanitize().context("sanitize captured transaction")?;
        let preset = LiteSVM::new_debuggable(false);
        verify_capture_runtime(svm, &preset, tx)?;
        let (keys, binaries) = collect_captured_keys(svm, &preset, tx)?;
        let mut accounts = Vec::new();
        for address in keys {
            let actual = svm.get_account(&address);
            if !binaries.contains(&address) && actual == preset.get_account(&address) {
                continue;
            }
            // A zero-lamport override removes an account present in the pristine preset.
            let account = actual.unwrap_or_default();
            accounts.push(FixtureAccount::from_account(address, account));
        }
        let fixture = Self {
            version: 1,
            feature_activations: BTreeMap::new(),
            name: name.into(),
            clock: None,
            checks: Some(ReplayChecks {
                verify_signatures: svm.get_sigverify(),
                check_blockhash: svm.get_blockhash_check(),
                latest_blockhash: svm.latest_blockhash().to_string(),
                log_bytes_limit: svm.get_log_bytes_limit(),
            }),
            archive: None,
            node_capture: None,
            programs: Vec::new(),
            symbol_files: BTreeMap::new(),
            accounts,
            payer: None,
            instructions: Vec::new(),
            transaction: Some(STANDARD.encode(wincode::serialize(tx)?)),
        };
        let restored = fixture.load_vm(Path::new("."), preset)?;
        let actual = svm.simulate_transaction(tx.clone());
        let replay = restored.simulate_transaction(tx.clone());
        ensure!(
            actual == replay,
            "captured inputs do not reproduce the original LiteSVM simulation"
        );
        Ok(fixture)
    }

    /// Whether this fixture carries executable account bytes for the program.
    #[must_use]
    pub fn has_embedded_program(&self, id: &Address) -> bool {
        self.accounts.iter().any(|account| {
            account.address == *id && account.executable && elf_loader(&account.owner)
        })
    }

    /// Replace only the ELF bytes in a captured loader account. The loader header, upgrade
    /// authority and account attributes are preserved. Shorter ELFs leave zero-filled space.
    ///
    /// # Errors
    ///
    /// Returns an error if `elf` is not a valid ELF or the captured loader account is malformed.
    pub fn replace_embedded_program(&mut self, id: &Address, elf: &[u8]) -> Result<bool> {
        let Some(program) = self
            .accounts
            .iter()
            .find(|a| &a.address == id && a.executable && elf_loader(&a.owner))
        else {
            return Ok(false);
        };
        let object = object::File::parse(elf).context("read candidate ELF")?;
        ensure!(
            object.format() == object::BinaryFormat::Elf,
            "candidate is not an ELF"
        );
        let (address, offset) = if program.owner == bpf_loader_upgradeable::ID {
            let address = programdata_address(&STANDARD.decode(&program.data)?)?;
            let data = self
                .accounts
                .iter()
                .find(|a| a.address == address)
                .with_context(|| {
                    format!("missing captured ProgramData account {address} for {id}")
                })?;
            ensure!(
                data.owner == bpf_loader_upgradeable::ID && !data.executable,
                "invalid ProgramData account {address}"
            );
            (
                address,
                UpgradeableLoaderState::size_of_programdata_metadata(),
            )
        } else if program.owner == loader_v4::ID {
            (*id, LoaderV4State::program_data_offset())
        } else {
            (*id, 0)
        };
        let data = self
            .accounts
            .iter_mut()
            .find(|a| a.address == address)
            .context("missing executable storage account")?;
        let mut bytes = STANDARD
            .decode(&data.data)
            .context("decode captured program bytes")?;
        if data.owner == bpf_loader_upgradeable::ID {
            ensure!(
                matches!(
                    wincode::deserialize(&bytes),
                    Ok(UpgradeableLoaderState::ProgramData { .. })
                ),
                "invalid ProgramData header"
            );
        }
        ensure!(
            bytes
                .get(offset..)
                .is_some_and(|tail| tail.starts_with(b"\x7fELF")),
            "captured executable has no ELF at loader offset {offset}"
        );
        let capacity = bytes.len().saturating_sub(offset);
        bytes.truncate(offset);
        bytes.extend_from_slice(elf);
        bytes.resize(offset + capacity.max(elf.len()), 0);
        data.data = STANDARD.encode(bytes);
        Ok(true)
    }
}

impl FixtureAccount {
    /// Preserve the complete account value as a portable fixture input.
    #[must_use]
    pub fn from_account(address: Address, account: Account) -> Self {
        Self {
            address,
            owner: account.owner,
            lamports: account.lamports,
            executable: account.executable,
            rent_epoch: account.rent_epoch,
            data: STANDARD.encode(account.data),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_address_lookup_table_interface::state::{AddressLookupTable, LookupTableMeta};
    use solana_clock::Clock;
    use solana_instruction::{AccountMeta, Instruction};
    use solana_message::{AddressLookupTableAccount, VersionedMessage, v0};
    use solana_sdk_ids::{address_lookup_table, system_program};
    use solana_signature::Signature;
    use std::borrow::Cow;

    #[test]
    fn funded_versioned_transaction_survives_capture_and_embedded_program_replacement() -> Result<()>
    {
        let mut svm = LiteSVM::new_debuggable(false).with_sigverify(false);
        let payer = Address::new_from_array([41; 32]);
        let recipient = Address::new_from_array([42; 32]);
        let custom = Address::new_from_array([43; 32]);
        let table = Address::new_from_array([44; 32]);
        let memo = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr".parse()?;
        let old_memo = "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo".parse()?;
        let bytes = svm.accounts_db().try_program_elf_bytes(&memo)?.to_vec();
        let candidate = svm.accounts_db().try_program_elf_bytes(&old_memo)?.to_vec();
        svm.add_program(custom, &bytes)?;
        let data_key =
            programdata_address(&svm.get_account(&custom).expect("installed program").data)?;
        let clock = Clock {
            unix_timestamp: 462,
            ..svm.get_sysvar()
        };
        svm.set_sysvar(&clock);
        svm.set_account(
            payer,
            Account {
                lamports: 100_000_000,
                ..Account::default()
            },
        )?;
        svm.set_account(old_memo, Account::default())?;
        let addresses = vec![recipient, data_key, old_memo];
        let table_bytes = AddressLookupTable {
            meta: LookupTableMeta::default(),
            addresses: Cow::Borrowed(&addresses),
        }
        .serialize_for_tests()?;
        svm.set_account(
            table,
            Account {
                lamports: 5_000_000,
                data: table_bytes,
                owner: address_lookup_table::ID,
                ..Account::default()
            },
        )?;
        let transfer = Instruction {
            program_id: system_program::ID,
            accounts: vec![
                AccountMeta::new(payer, true),
                AccountMeta::new(recipient, false),
                AccountMeta::new_readonly(data_key, false),
                AccountMeta::new_readonly(old_memo, false),
            ],
            data: [2u32.to_le_bytes().as_slice(), &2_000_000u64.to_le_bytes()].concat(),
        };
        let log = Instruction {
            program_id: custom,
            accounts: vec![],
            data: b"captured".to_vec(),
        };
        let tx = VersionedTransaction {
            signatures: vec![Signature::default()],
            message: VersionedMessage::V0(v0::Message::try_compile(
                &payer,
                &[transfer, log],
                &[AddressLookupTableAccount {
                    key: table,
                    addresses,
                }],
                svm.latest_blockhash(),
            )?),
        };
        let fixture = Fixture::capture(&svm, &tx, "capture-v0")?;
        let mut frozen: Fixture = serde_json::from_slice(&serde_json::to_vec(&fixture)?)?;
        assert!(frozen.has_embedded_program(&custom));
        assert!(
            frozen
                .accounts
                .iter()
                .any(|a| a.address == old_memo && a.lamports == 0)
        );
        let reference = crate::runner::run(&frozen, Path::new("."))?;
        assert_eq!(reference.error, None, "{:?}", reference.metadata.logs);
        assert_eq!(reference.clock, clock);
        assert!(
            reference
                .balances
                .iter()
                .any(|b| b.address == recipient.to_string() && b.pre == 0 && b.post == 2_000_000)
        );
        let header = |f: &Fixture| -> Result<_> {
            let data = f
                .accounts
                .iter()
                .find(|a| a.address == data_key)
                .context("missing ProgramData")?;
            Ok((
                data.owner,
                data.lamports,
                data.rent_epoch,
                STANDARD.decode(&data.data)?
                    [..UpgradeableLoaderState::size_of_programdata_metadata()]
                    .to_vec(),
            ))
        };
        let original_header = header(&frozen)?;
        assert!(
            frozen
                .replace_embedded_program(&custom, b"invalid")
                .is_err()
        );
        assert!(frozen.replace_embedded_program(&custom, &candidate)?);
        assert_eq!(header(&frozen)?, original_header);
        let changed = crate::runner::run(&frozen, Path::new("."))?;
        assert_eq!(reference.input_sha256, changed.input_sha256);
        assert_ne!(
            reference.metadata.compute_units_consumed,
            changed.metadata.compute_units_consumed
        );
        assert_eq!(changed.error, None);
        assert!(
            Fixture::capture(
                &svm.with_feature_set(Default::default()),
                &tx,
                "different runtime"
            )
            .is_err()
        );
        Ok(())
    }
}

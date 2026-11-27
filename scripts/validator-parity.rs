//! Prepare genesis accounts and an independent validation target for validator-parity.py.
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use litesvm::LiteSVM;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use solana_account::Account;
use solana_address::Address;
use solana_keypair::Keypair;
use solana_message::VersionedMessage;
use solana_sdk_ids::{bpf_loader_upgradeable, native_loader, sysvar};
use solana_signer::Signer;
use solana_transaction::versioned::VersionedTransaction;
use svm_profiler::{fixture::Fixture, profile, runner};

fn sign_test_message(wire: &str, blockhash: &str) -> Result<()> {
    let mut tx: VersionedTransaction = wincode::deserialize_exact(&STANDARD.decode(wire)?)?;
    tx.sanitize().context("invalid fixture transaction")?;
    tx.message.set_recent_blockhash(blockhash.parse()?);
    let keys = (0..16)
        .map(|i| Keypair::new_from_array([i; 32]))
        .collect::<Vec<_>>();
    let count = usize::from(tx.message.header().num_required_signatures);
    let mut signers = Vec::with_capacity(count);
    for address in &tx.message.static_account_keys()[..count] {
        let key = keys
            .iter()
            .find(|key| key.pubkey() == *address)
            .with_context(|| {
                format!("no public fixture seed in the supported range for {address}")
            })?;
        signers.push(key);
    }
    let signed = VersionedTransaction::try_new(tx.message, &signers)?;
    println!("{}", STANDARD.encode(wincode::serialize(&signed)?));
    Ok(())
}

fn heap_bytes(message: &VersionedMessage, addresses: &[String]) -> Option<u32> {
    const DEFAULT: u32 = 32 * 1024;
    let requested = if let VersionedMessage::V1(message) = message {
        message.config.heap_size.unwrap_or(DEFAULT)
    } else {
        let budget_id = solana_sdk_ids::compute_budget::ID.to_string();
        let mut requested = None;
        for ix in message.instructions() {
            if addresses.get(usize::from(ix.program_id_index))? == &budget_id
                && ix.data.first() == Some(&1)
            {
                if requested.is_some() {
                    return None;
                }
                requested = Some(u32::from_le_bytes(ix.data.get(1..5)?.try_into().ok()?));
            }
        }
        requested.unwrap_or(DEFAULT)
    };
    ((DEFAULT..=256 * 1024).contains(&requested) && requested.is_multiple_of(1024))
        .then_some(requested)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [action, wire, blockhash] = args.as_slice()
        && action == "sign"
    {
        return sign_test_message(
            wire.to_str().context("invalid base64 wire")?,
            blockhash.to_str().context("invalid blockhash")?,
        );
    }
    ensure!(args.len() == 2, "expected FIXTURE GENESIS_DIRECTORY");
    let fixture_path = Path::new(&args[0]);
    let dir = Path::new(&args[1]);
    let base = fixture_path.parent().unwrap_or(Path::new("."));
    let fixture = Fixture::load(fixture_path)?;
    ensure!(
        fixture.clock.is_none() && fixture.checks.is_none(),
        "validator provides its own clock and blockhash policy; supply a genesis fixture using the defaults"
    );
    let reference = runner::run(&fixture, base)?;
    let mut svm = LiteSVM::new();
    let mut keys = BTreeSet::new();
    for balance in &reference.balances {
        keys.insert(balance.address.parse::<Address>()?);
    }
    for program in &fixture.programs {
        let loader = program
            .loader
            .as_deref()
            .map(str::parse)
            .transpose()?
            .unwrap_or(bpf_loader_upgradeable::ID);
        let bytes = fs::read(base.join(&program.elf))
            .with_context(|| format!("read ELF for {}", program.id))?;
        svm.add_program_with_loader(program.id, &bytes, loader)?;
        keys.insert(program.id);
    }
    // Upgradeable executables load their ELF from a separate ProgramData account.
    let mut accounts: Vec<_> = fixture.accounts.iter().collect();
    accounts.sort_by_key(|account| account.executable);
    for record in accounts {
        ensure!(
            record.lamports > 0 && record.owner != sysvar::ID,
            "use positive, non-sysvar genesis accounts"
        );
        svm.set_account(
            record.address,
            Account {
                lamports: record.lamports,
                data: STANDARD.decode(&record.data)?,
                owner: record.owner,
                executable: record.executable,
                rent_epoch: record.rent_epoch,
            },
        )?;
        keys.insert(record.address);
    }
    let tx = fixture.message(&svm)?;
    if let Some(tables) = tx.message.address_table_lookups() {
        keys.extend(tables.iter().map(|table| table.account_key));
    }
    let message_keys = keys.clone();
    let mut program_data = Vec::new();
    for address in &keys {
        if let Some(account) = svm.get_account(address)
            && account.owner == bpf_loader_upgradeable::ID
            && account.executable
        {
            ensure!(
                account.data.len() == 36 && account.data[..4] == [2, 0, 0, 0],
                "unexpected program layout"
            );
            program_data.push(Address::new_from_array(account.data[4..].try_into()?));
        }
    }
    keys.extend(program_data);
    let mut fingerprints = serde_json::Map::new();
    let mut observed_addresses = Vec::new();
    for address in keys {
        let key = address.to_string();
        let Some(account) = svm.get_account(&address) else {
            fingerprints.insert(key.clone(), Value::Null);
            if message_keys.contains(&address) {
                observed_addresses.push(key);
            }
            continue;
        };
        if account.owner == native_loader::ID || account.owner == sysvar::ID {
            continue;
        }
        let encoded = json!({
            "lamports": account.lamports,
            "data": [STANDARD.encode(&account.data), "base64"],
            "owner": account.owner.to_string(),
            "executable": account.executable,
            "rentEpoch": account.rent_epoch,
            "space": account.data.len(),
        });
        fs::write(
            dir.join(format!("{key}.json")),
            serde_json::to_vec(&json!({"pubkey":key,"account":encoded}))?,
        )?;
        // Check account metadata and bytes before and after the independent run.
        fingerprints.insert(
            key.clone(),
            json!({
                "sha256": hex::encode(Sha256::digest(&account.data)),
                "owner": account.owner.to_string(),
                "executable": account.executable,
                "lamports": account.lamports,
                "rentEpoch": account.rent_epoch,
            }),
        );
        if !account.executable && message_keys.contains(&address) {
            observed_addresses.push(key);
        }
    }
    let inner = reference
        .metadata
        .inner_instructions
        .iter()
        .enumerate()
        .filter(|(_, calls)| !calls.is_empty())
        .map(|(i, calls)| {
            let instructions: Vec<_> = calls
                .iter()
                .map(|call| {
                    json!({
                        "programIdIndex": call.instruction.program_id_index,
                        "accounts": call.instruction.accounts,
                        "data": bs58::encode(&call.instruction.data).into_string(),
                        "stackHeight": call.stack_height,
                    })
                })
                .collect();
            json!({"index":i, "instructions":instructions})
        })
        .collect::<Vec<_>>();
    let addresses: Vec<_> = reference
        .balances
        .iter()
        .map(|b| b.address.clone())
        .collect();
    let pre_balances: Vec<_> = reference.balances.iter().map(|b| b.pre).collect();
    let post_balances: Vec<_> = reference.balances.iter().map(|b| b.post).collect();
    let requested_heap = heap_bytes(&tx.message, &addresses);
    let status = serde_json::to_value(&reference.transaction_error)?;
    let signature = reference.metadata.signature.to_string();
    let report = profile::from_run(&fixture.name, reference, &BTreeMap::new())?;
    let updates: BTreeMap<_, _> = report
        .outcome
        .accounts
        .iter()
        .map(|change| (&change.address, &change.after))
        .collect();
    let frames: Vec<_> = report
        .frames
        .iter()
        .map(|frame| {
            json!({
                "index": frame.index,
                "parent": frame.parent,
                "depth": frame.depth,
                "program": frame.program,
                "succeeded": frame.succeeded,
                "entry_remaining_cu": frame.entry_remaining_cu,
                "inclusive_cu": frame.inclusive_cu,
                "exclusive_cu": frame.exclusive_cu,
            })
        })
        .collect();
    let inactive: BTreeSet<_> = svm
        .get_feature_set_ref()
        .inactive()
        .iter()
        .map(ToString::to_string)
        .collect();
    let active: BTreeSet<_> = svm
        .get_feature_set_ref()
        .active()
        .keys()
        .map(ToString::to_string)
        .collect();
    let sysvars: serde_json::Map<_, _> = svm
        .get_program_accounts(&sysvar::ID)
        .into_iter()
        .map(|(id, account)| {
            (
                id.to_string(),
                json!(hex::encode(Sha256::digest(account.data))),
            )
        })
        .collect();
    let mint =
        Address::new_from_array(Sha256::digest(b"svm-profiler isolated genesis mint").into());
    let return_data = (!report.outcome.return_data_base64.is_empty()).then(|| {
        json!({
            "programId": report.outcome.return_program,
            "data": [report.outcome.return_data_base64, "base64"],
        })
    });
    let output = json!({
        "slot": report.slot,
        "clock": svm.get_sysvar::<solana_clock::Clock>(),
        "input_sha256": report.input_sha256,
        "program_sha256": report.program_sha256,
        "frames": frames,
        "heap_bytes": requested_heap,
        "sysvars": sysvars,
        "mint": mint.to_string(),
        "name": fixture.name,
        "signature": signature,
        "wire": STANDARD.encode(wincode::serialize(&tx)?),
        "addresses": addresses,
        "inactive": inactive,
        "active": active,
        "inputs": fingerprints,
        "observed": observed_addresses,
        "outcome": {
            "error": status,
            "cu": report.transaction_cu,
            "unattributed_cu": report.unattributed_cu,
            "fee": report.outcome.fee,
            "pre_balances": pre_balances,
            "post_balances": post_balances,
            "logs": report.logs,
            "inner": inner,
            "return_data": return_data,
            "changes": updates,
        }
    });
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

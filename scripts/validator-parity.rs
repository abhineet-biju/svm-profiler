//! Prepare genesis accounts and an independent validation target for validator-parity.py.
use std::{collections::BTreeSet, env, fs, path::Path};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use litesvm::LiteSVM;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use solana_account::Account;
use solana_address::Address;
use solana_sdk_ids::{bpf_loader_upgradeable, native_loader, sysvar};
use svm_profiler::{fixture::Fixture, runner};

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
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
    let updates: serde_json::Map<String, Value> = reference
        .account_changes
        .into_iter()
        .map(|change| Ok((change.address, serde_json::to_value(change.after)?)))
        .collect::<Result<_>>()?;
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
    let output = json!({
        "slot": reference.clock.slot,
        "clock": reference.clock,
        "sysvars": sysvars,
        "mint": mint.to_string(),
        "name": fixture.name,
        "wire": STANDARD.encode(wincode::serialize(&tx)?),
        "inactive": inactive,
        "active": active,
        "inputs": fingerprints,
        "observed": observed_addresses,
        "outcome": {
            "error": reference.transaction_error,
            "cu": reference.metadata.compute_units_consumed,
            "logs": reference.metadata.logs,
            "changes": updates,
        }
    });
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

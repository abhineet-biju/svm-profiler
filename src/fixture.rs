//! Portable inputs for a single transaction in the pinned `LiteSVM` runtime.

mod capture;
mod node;
pub use node::NodeCapture;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use litesvm::LiteSVM;
use serde::{Deserialize, Serialize};
use solana_account::Account;
use solana_address::Address;
use solana_clock::Clock;
use solana_instruction::{AccountMeta, Instruction};
use solana_message::{Message, VersionedMessage, v0};
use solana_sdk_ids::bpf_loader_upgradeable;
use solana_signature::Signature;
use solana_transaction::versioned::VersionedTransaction;

/// A version 1 JSON fixture. Paths are resolved relative to the fixture file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    pub version: u32,
    /// Activation slots for additional feature gates supported by the pinned runtime.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub feature_activations: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_capture: Option<NodeCapture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<ReplayChecks>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub symbol_files: BTreeMap<String, PathBuf>,
    pub name: String,
    /// Evidence and runtime limitations from an offline historical account import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<crate::archive::ImportProvenance>,
    #[serde(default)]
    pub clock: Option<Clock>,
    #[serde(default)]
    pub programs: Vec<Program>,
    #[serde(default)]
    pub accounts: Vec<FixtureAccount>,
    pub payer: Option<String>,
    #[serde(default)]
    pub instructions: Vec<FixtureInstruction>,
    /// Base64-encoded Solana wire transaction, an alternative to payer and instructions.
    pub transaction: Option<String>,
}

/// Transaction verification and the recent blockhash of a captured test VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayChecks {
    pub verify_signatures: bool,
    pub check_blockhash: bool,
    pub latest_blockhash: String,
    pub log_bytes_limit: Option<usize>,
}

/// A release ELF and its optional companion with debug information.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    #[serde(with = "address")]
    pub id: Address,
    pub elf: PathBuf,
    pub symbols: Option<PathBuf>,
    /// Base58 loader ID. The default is the upgradeable loader.
    pub loader: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureAccount {
    #[serde(with = "address")]
    pub address: Address,
    #[serde(with = "address")]
    pub owner: Address,
    pub lamports: u64,
    #[serde(default)]
    pub data: String,
    #[serde(default)]
    pub executable: bool,
    #[serde(default)]
    pub rent_epoch: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureInstruction {
    #[serde(with = "address")]
    pub program_id: Address,
    #[serde(default)]
    pub accounts: Vec<FixtureMeta>,
    #[serde(default)]
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureMeta {
    #[serde(with = "address")]
    pub address: Address,
    #[serde(default)]
    pub signer: bool,
    #[serde(default)]
    pub writable: bool,
}

pub(crate) struct Inputs {
    programs: Vec<(Address, Address, Vec<u8>)>,
    accounts: Vec<(Address, Account)>,
    generated_storage: BTreeSet<Address>,
    clock: Option<Clock>,
}

impl Fixture {
    /// Reads and validates a fixture's schema.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, parsed as JSON, or fails validation.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read fixture {}", path.display()))?;
        let fixture: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse fixture {}", path.display()))?;
        fixture.validate()?;
        Ok(fixture)
    }

    /// Restores the fixture's programs, accounts, sysvars and transaction checks into a VM.
    ///
    /// # Errors
    ///
    /// Returns an error if fixture inputs cannot be loaded or applied to the VM.
    pub fn load_vm(&self, directory: &Path, svm: LiteSVM) -> Result<LiteSVM> {
        self.prepare_vm(svm, &self.inputs(directory)?)
    }

    pub(crate) fn prepare_vm(&self, svm: LiteSVM, inputs: &Inputs) -> Result<LiteSVM> {
        let mut svm = self.configure(svm)?;
        if !self.feature_activations.is_empty() {
            let mut features = svm.get_feature_set_ref().clone();
            for (address, &slot) in &self.feature_activations {
                let id = address
                    .parse()
                    .with_context(|| format!("invalid feature ID {address}"))?;
                if let Some(active) = features.activated_slot(&id) {
                    ensure!(
                        active == slot,
                        "activation slot differs for active feature {id}"
                    );
                } else {
                    ensure!(
                        features.inactive().contains(&id),
                        "unknown feature gate {id}"
                    );
                    features.activate(&id, slot);
                }
            }
            svm = svm
                .with_feature_set(features)
                .with_feature_accounts()
                .with_precompiles();
            svm.rebuild_caches()
                .context("rebuild programs for the captured feature activations")?;
        }
        inputs.apply(&mut svm)?;
        if let Some(latest) = self.feature_activations.values().max() {
            ensure!(
                *latest <= svm.get_sysvar::<Clock>().slot,
                "feature activated after the replay slot"
            );
        }
        Ok(svm)
    }

    fn configure(&self, mut svm: LiteSVM) -> Result<LiteSVM> {
        if let Some(checks) = &self.checks {
            svm.set_latest_blockhash(
                checks
                    .latest_blockhash
                    .parse()
                    .context("invalid fixture blockhash")?,
            );
            Ok(svm
                .with_sigverify(checks.verify_signatures)
                .with_blockhash_check(checks.check_blockhash)
                .with_log_bytes_limit(checks.log_bytes_limit))
        } else {
            let wire = self.transaction.is_some();
            Ok(svm.with_sigverify(wire).with_blockhash_check(!wire))
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "unsupported fixture version {}",
            self.version
        );
        ensure!(!self.name.trim().is_empty(), "fixture name is empty");
        if let Some(capture) = &self.node_capture {
            capture.validate()?;
            ensure!(
                self.archive.is_none()
                    && self.transaction.is_some()
                    && self.checks.is_none()
                    && self.feature_activations.is_empty(),
                "Node candidates require a signed wire transaction in the default replay configuration"
            );
        }
        if self.transaction.is_some() {
            ensure!(
                self.payer.is_none() && self.instructions.is_empty(),
                "wire transaction cannot be combined with payer or instructions"
            );
        } else {
            ensure!(
                self.payer.is_some() && !self.instructions.is_empty(),
                "provide a wire transaction or a payer and at least one instruction"
            );
        }
        let mut seen = BTreeSet::new();
        for address in self
            .accounts
            .iter()
            .map(|a| a.address)
            .chain(self.programs.iter().map(|p| p.id))
        {
            ensure!(
                seen.insert(address),
                "duplicate account or program {address}"
            );
        }
        ensure!(
            self.clock.is_none() || !seen.contains(&solana_sdk_ids::sysvar::clock::ID),
            "set clock once, either as clock or as a raw sysvar account"
        );
        Ok(())
    }

    pub(crate) fn inputs(&self, base: &Path) -> Result<Inputs> {
        self.validate()?;
        let mut accounts = Vec::with_capacity(self.accounts.len());
        for spec in &self.accounts {
            let data = STANDARD
                .decode(&spec.data)
                .with_context(|| format!("decode base64 account data for {}", spec.address))?;
            accounts.push((
                spec.address,
                Account {
                    lamports: spec.lamports,
                    owner: spec.owner,
                    executable: spec.executable,
                    rent_epoch: spec.rent_epoch,
                    data,
                },
            ));
        }
        // Upgradeable program accounts refer to their programdata accounts at load time.
        accounts.sort_by_key(|(_, account)| account.executable);
        let mut programs = Vec::with_capacity(self.programs.len());
        for spec in &self.programs {
            let path = base.join(&spec.elf);
            let elf = fs::read(&path)
                .with_context(|| format!("read program {} from {}", spec.id, path.display()))?;
            let loader = spec
                .loader
                .as_deref()
                .map(str::parse::<Address>)
                .transpose()
                .with_context(|| format!("parse loader for {}", spec.id))?
                .unwrap_or(bpf_loader_upgradeable::ID);
            programs.push((spec.id, loader, elf));
        }
        let generated_storage = programs
            .iter()
            .map(|(id, loader, _)| {
                if loader == &bpf_loader_upgradeable::ID {
                    Address::find_program_address(&[id.as_ref()], loader).0
                } else {
                    *id
                }
            })
            .collect();
        Ok(Inputs {
            accounts,
            programs,
            generated_storage,
            clock: self.clock.clone(),
        })
    }

    /// Build or decode the fixture's [`VersionedTransaction`].
    ///
    /// # Errors
    ///
    /// Returns an error if the wire transaction, payer, or instructions are invalid.
    pub fn message(&self, svm: &LiteSVM) -> Result<VersionedTransaction> {
        if let Some(encoded) = &self.transaction {
            let bytes = STANDARD
                .decode(encoded)
                .context("decode base64 transaction")?;
            return wincode::deserialize_exact(&bytes).context("decode Solana transaction");
        }
        let Some(payer) = &self.payer else {
            bail!("fixture has no payer")
        };
        let payer = payer.parse().context("parse payer address")?;
        let instructions = self
            .instructions
            .iter()
            .enumerate()
            .map(|(index, ix)| {
                let data = STANDARD
                    .decode(&ix.data)
                    .with_context(|| format!("decode instruction {index} base64 data"))?;
                let accounts = ix
                    .accounts
                    .iter()
                    .map(|meta| AccountMeta {
                        pubkey: meta.address,
                        is_signer: meta.signer,
                        is_writable: meta.writable,
                    })
                    .collect();
                Ok(Instruction {
                    program_id: ix.program_id,
                    data,
                    accounts,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        // The legacy constructor panics on key overflow. The fallible compiler
        // produces the same static keys when given no lookup tables.
        let compiled = v0::Message::try_compile(&payer, &instructions, &[], svm.latest_blockhash())
            .context("compile fixture message")?;
        let message = Message {
            header: compiled.header,
            account_keys: compiled.account_keys,
            recent_blockhash: compiled.recent_blockhash,
            instructions: compiled.instructions,
        };
        Ok(VersionedTransaction {
            signatures: vec![Signature::default(); message.header.num_required_signatures as usize],
            message: VersionedMessage::Legacy(message),
        })
    }
}

impl Inputs {
    pub(crate) fn generated_storage(&self) -> BTreeSet<Address> {
        self.generated_storage.clone()
    }

    pub(crate) fn apply(&self, svm: &mut LiteSVM) -> Result<()> {
        for (address, _) in &self.accounts {
            ensure!(
                !self.generated_storage.contains(address),
                "account {address} collides with generated program storage"
            );
        }
        if let Some(clock) = &self.clock {
            svm.set_sysvar(clock);
        }
        for (address, account) in &self.accounts {
            svm.set_account(*address, account.clone())
                .with_context(|| format!("load account {address}"))?;
        }
        for (id, loader, elf) in &self.programs {
            svm.add_program_with_loader(*id, elf, *loader)
                .with_context(|| format!("load program {id} with loader {loader}"))?;
        }
        Ok(())
    }
}

mod address {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use solana_address::Address;

    pub(super) fn serialize<S: Serializer>(
        value: &Address,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Address, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

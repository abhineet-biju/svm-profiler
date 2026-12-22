//! Assign each compute unit to a single invocation and source location.

use std::{
    collections::{BTreeMap, BTreeSet, hash_map::Entry},
    fs,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub use crate::functions::GuestFunction;

use crate::{
    fixture::Fixture,
    hash::FxHashMap,
    meter::{InvocationCharge, SyscallCharge},
    runner::{self, AccountChange, Frame, Run},
    symbols::{SourceFrame, Symbolizer},
};

pub const RUNTIME: &str = "Agave 4.2.2 / solana-sbpf 0.21.1 / LiteSVM 0.16.0";

#[derive(Debug, Serialize)]
pub struct Profile {
    pub version: u32,
    pub name: String,
    pub runtime: &'static str,
    pub slot: u64,
    pub feature_set_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive: Option<crate::archive::ImportProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_observation: Option<ObservationCheck>,
    pub input_sha256: String,
    pub program_sha256: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub synthetic_program_rent: BTreeMap<String, u64>,
    pub transaction_cu: u64,
    pub unattributed_cu: u64,
    pub source_line_cu: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<crate::source::SourceExcerpts>,
    pub outcome: Outcome,
    pub frames: Vec<Invocation>,
    pub logs: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ObservationCheck {
    pub sdk: String,
    pub limitations: Vec<String>,
    pub differences: Vec<&'static str>,
    pub post_accounts_recorded: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub error: Option<String>,
    pub transaction_error: Option<solana_transaction_error::TransactionError>,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_instruction: Option<usize>,
    /// Invocation IDs linked by terminal, failed CPI calls, starting at the top-level instruction.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failure_path: Vec<usize>,
    pub fee: u64,
    pub return_program: String,
    pub return_data_base64: String,
    pub accounts: Vec<AccountChange>,
    pub inner_instructions: serde_json::Value,
}

#[derive(Debug, Serialize)]
pub struct Invocation {
    pub index: usize,
    pub parent: Option<usize>,
    pub depth: usize,
    pub program: String,
    pub instruction_hex: String,
    pub succeeded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<InvocationFailure>,
    pub entry_pc: Option<u64>,
    pub last_pc: Option<u64>,
    pub entry_remaining_cu: Option<u64>,
    pub inclusive_cu: Option<u64>,
    pub exclusive_cu: Option<u64>,
    pub guest_cu: u64,
    pub syscall_cu: u64,
    /// Includes native execution, loader charges and budget depleted on VM faults.
    pub runtime_cu: Option<u64>,
    /// Part of `runtime_cu`, including a partial heap debit when Agave reports setup exhaustion.
    pub heap_cu: Option<u64>,
    pub phases: crate::phases::PhaseSummary,
    pub sites: Vec<Site>,
    pub syscalls: Vec<Call>,
    pub stacks: Vec<Caller>,
    pub functions: Vec<GuestFunction>,
}

#[derive(Debug, Serialize)]
pub struct InvocationFailure {
    pub error: String,
    /// Guest steps covered by the instruction budget after the last syscall checkpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exhausted_budget_steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_heap_cu: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_return_status: Option<u64>,
    /// Index in this invocation's syscalls, when the guest stopped at a failed call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_syscall: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Caller {
    pub parent: u32,
    pub call_pc: u64,
    pub target_pc: u64,
    pub source: Vec<SourceFrame>,
}

#[derive(Debug, Serialize)]
pub struct Call {
    #[serde(flatten)]
    pub charge: SyscallCharge,
    pub stack: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct Site {
    pub phase: Option<crate::phases::SitePhase>,
    pub stack: u32,
    pub source: Vec<SourceFrame>,
    /// Keys are instruction indices in the guest text section.
    pub pc_hits: BTreeMap<u64, u64>,
    /// Visits that could not be assigned one guest CU at this PC.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub pc_hits_without_guest_cu: BTreeMap<u64, u64>,
    pub guest_cu: u64,
    pub syscall_cu: u64,
}

/// Execute a fixture and build a reconciled compute-unit profile.
///
/// # Errors
///
/// Returns an error if execution fails verification, sidecar symbol files cannot be read
/// or do not match the loaded ELF, or compute attribution fails to reconcile.
pub fn profile(fixture: &Fixture, directory: &Path) -> Result<Profile> {
    let run = runner::run(fixture, directory)?;
    let symbol_files = fixture
        .programs
        .iter()
        .filter_map(|p| Some((p.id.to_string(), p.symbols.as_ref()?)))
        .chain(fixture.symbol_files.iter().map(|(k, p)| (k.clone(), p)));
    let mut symbols = BTreeMap::new();
    for (id, path) in symbol_files.filter(|(id, _)| run.elfs.contains_key(id)) {
        let path = directory.join(path);
        ensure!(!symbols.contains_key(&id), "multiple symbol files for {id}");
        symbols.insert(
            id,
            fs::read(&path).with_context(|| format!("read symbols {}", path.display()))?,
        );
    }
    let node_observation = fixture
        .node_capture
        .as_ref()
        .map(|capture| ObservationCheck {
            sdk: capture.sdk.clone(),
            limitations: capture.limitations.clone(),
            differences: capture.differences(&run),
            post_accounts_recorded: capture.post_accounts_recorded(),
        });
    let mut profile = from_run(&fixture.name, run, &symbols)?;
    profile.node_observation = node_observation;
    profile.archive.clone_from(&fixture.archive);
    Ok(profile)
}

/// Caches DWARF/ELF resolution per PC and interns identical source-frame stacks.
struct SymbolCache {
    symbolizer: Symbolizer,
    by_pc: FxHashMap<u64, usize>,
    interned: Vec<Vec<SourceFrame>>,
    intern_ids: FxHashMap<Vec<SourceFrame>, usize>,
}

impl SymbolCache {
    fn new(symbolizer: Symbolizer) -> Self {
        Self {
            symbolizer,
            by_pc: FxHashMap::default(),
            interned: Vec::new(),
            intern_ids: FxHashMap::default(),
        }
    }

    fn resolve_id(&mut self, pc: u64) -> Result<usize> {
        if let Some(&id) = self.by_pc.get(&pc) {
            return Ok(id);
        }
        let frames = self.symbolizer.resolve(pc)?;
        let id = match self.intern_ids.entry(frames) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let id = self.interned.len();
                self.interned.push(entry.key().clone());
                *entry.insert(id)
            }
        };
        self.by_pc.insert(pc, id);
        Ok(id)
    }

    fn resolve_frames(&mut self, pc: u64) -> Result<Vec<SourceFrame>> {
        let id = self.resolve_id(pc)?;
        Ok(self.interned[id].clone())
    }

    fn frames(&self, id: usize) -> &[SourceFrame] {
        &self.interned[id]
    }

    fn outer_function(&self, pc: u64) -> Option<String> {
        let &id = self.by_pc.get(&pc)?;
        self.interned[id]
            .last()
            .and_then(|frame| frame.function.clone())
    }
}

/// Build a report from an observed run. Symbol bundles are keyed by program ID.
///
/// # Errors
///
/// Returns an error if symbol files do not match the executed ELFs, trace frames are
/// inconsistent with meter boundaries, or attributed costs exceed the transaction meter.
pub fn from_run(name: &str, run: Run, sidecars: &BTreeMap<String, Vec<u8>>) -> Result<Profile> {
    let mut program_sha256 = BTreeMap::new();
    let mut caches = BTreeMap::new();
    for (id, elf) in &run.elfs {
        program_sha256.insert(id.clone(), hex::encode(Sha256::digest(elf)));
        let symbolizer = Symbolizer::from_elf(elf, sidecars.get(id).map(Vec::as_slice))
            .with_context(|| format!("resolve symbols for {id}"))?;
        caches.insert(id.clone(), SymbolCache::new(symbolizer));
    }
    for id in sidecars.keys() {
        ensure!(
            run.elfs.contains_key(id),
            "no executable recorded for symbols of {id}"
        );
    }

    let mut boundaries = FxHashMap::default();
    for entry in &run.meter.invocations {
        ensure!(
            boundaries.insert(entry.frame_index, entry).is_none(),
            "duplicate invocation meter for frame {}",
            entry.frame_index
        );
    }
    let mut syscalls = FxHashMap::<usize, Vec<SyscallCharge>>::default();
    for call in run.meter.syscalls {
        syscalls.entry(call.frame_index).or_default().push(call);
    }
    let mut children = FxHashMap::<usize, Vec<usize>>::default();
    for frame in &run.frames {
        if let Some(parent) = frame.parent {
            children.entry(parent).or_default().push(frame.index);
        }
    }

    let mut accounted = 0_u64;
    let mut frames = Vec::with_capacity(run.frames.len());
    let mut visited = BTreeSet::new();
    for frame in run.frames {
        ensure!(
            visited.insert(frame.index),
            "duplicate trace frame {}",
            frame.index
        );
        let meter = boundaries.get(&frame.index).copied();
        if let Some(meter) = meter {
            ensure!(
                meter.program_id == frame.program_id && meter.parent_index == frame.parent,
                "invocation tree differs at frame {}",
                frame.index
            );
        }
        let inclusive = meter.map(|m| m.inclusive_cu);
        let child_cost: Option<u64> = children
            .get(&frame.index)
            .into_iter()
            .flatten()
            .map(|i| boundaries.get(i).map(|m| m.inclusive_cu))
            .sum();
        let own = inclusive
            .zip(child_cost)
            .map(|(total, children)| {
                total
                    .checked_sub(children)
                    .context("child invocations exceed parent's meter")
            })
            .transpose()?;

        let calls = syscalls.remove(&frame.index).unwrap_or_default();
        let cache = caches.get_mut(&frame.program_id);
        let result = attribute(frame, calls, meter, own, cache)?;
        accounted += result.guest_cu + result.syscall_cu + result.runtime_cu.unwrap_or(0);
        frames.push(result);
    }
    ensure!(
        syscalls.is_empty() && boundaries.keys().all(|key| visited.contains(key)),
        "meter contains charges for missing frames"
    );
    let meta = run.metadata;
    let total = meta.compute_units_consumed;
    let unattributed_cu = total
        .checked_sub(accounted)
        .with_context(|| format!("assigned {accounted} CU but transaction consumed {total}"))?;
    let failed_instruction = match run.transaction_error.as_ref() {
        Some(solana_transaction_error::TransactionError::InstructionError(index, _)) => {
            Some(usize::from(*index))
        }
        _ => None,
    };
    let failure_path = failure_path(&frames, failed_instruction);
    let source_line_cu = frames
        .iter()
        .flat_map(|f| &f.sites)
        .filter(|s| {
            s.source
                .iter()
                .any(|f| f.line.is_some() && f.file.is_some())
        })
        .map(|s| s.guest_cu + s.syscall_cu)
        .sum();
    Ok(Profile {
        version: 1,
        archive: None,
        node_observation: None,
        name: name.into(),
        runtime: RUNTIME,
        slot: run.clock.slot,
        feature_set_sha256: run.feature_set_sha256,
        input_sha256: run.input_sha256,
        program_sha256,
        synthetic_program_rent: run.synthetic_program_rent,
        transaction_cu: total,
        unattributed_cu,
        sources: None,
        source_line_cu,
        outcome: Outcome {
            error: run.error,
            transaction_error: run.transaction_error,
            signature: meta.signature.to_string(),
            failed_instruction,
            failure_path,
            fee: meta.fee,
            return_program: meta.return_data.program_id.to_string(),
            return_data_base64: STANDARD.encode(&meta.return_data.data),
            accounts: run.account_changes,
            inner_instructions: serde_json::to_value(&meta.inner_instructions)?,
        },
        frames,
        logs: meta.logs,
    })
}

fn failure_path(frames: &[Invocation], root: Option<usize>) -> Vec<usize> {
    let mut path = Vec::new();
    let mut next = root.and_then(|id| frames.iter().find(|f| f.index == id && f.parent.is_none()));
    while let Some(frame) = next {
        let Some(failure) = &frame.failure else { break };
        path.push(frame.index);
        next = failure
            .terminal_syscall
            .and_then(|i| frame.syscalls.get(i))
            .and_then(|call| call.charge.child_frames.last())
            .and_then(|child| {
                frames
                    .iter()
                    .find(|f| f.index == *child && f.parent == Some(frame.index))
            });
    }
    path
}

#[derive(Default)]
struct PcCost {
    visits: u64,
    guest: u64,
    syscall: u64,
}

type PcCosts = FxHashMap<(u32, u64), PcCost>;

fn record_slice(pcs: &mut PcCosts, trace_pcs: &[u64], stack_ids: &[u32], funded: bool) {
    if funded {
        for (&pc, &stack) in trace_pcs.iter().zip(stack_ids) {
            let hit = pcs.entry((stack, pc)).or_default();
            hit.visits += 1;
            hit.guest += 1;
        }
    } else {
        for (&pc, &stack) in trace_pcs.iter().zip(stack_ids) {
            pcs.entry((stack, pc)).or_default().visits += 1;
        }
    }
}

/// Accumulate per-`(stack, pc)` instruction visits and funded guest CU directly from
/// contiguous trace batches without allocating a per-instruction mask.
fn accumulate_guest_costs(
    frame: &Frame,
    calls: &[SyscallCharge],
    meter: Option<&InvocationCharge>,
) -> Result<(PcCosts, Option<u64>)> {
    ensure!(
        frame.pcs.len() == frame.stack_ids.len(),
        "guest trace and stack length differ"
    );
    let mut pcs = FxHashMap::default();
    let mut start = 0;
    let meter_exhausted = meter.is_some_and(|m| m.instruction_meter_exhausted);
    for call in calls {
        let Some(index) = call.trace_index else {
            continue;
        };
        ensure!(
            index >= start && frame.pcs.get(index).copied() == call.pc,
            "syscall trace disagrees with frame {} at index {index}",
            frame.index
        );
        let batch_len = index - start + 1;
        if batch_len as u64 == call.guest_batch_cu {
            record_slice(
                &mut pcs,
                &frame.pcs[start..=index],
                &frame.stack_ids[start..=index],
                true,
            );
        } else if meter_exhausted
            && call.guest_batch_cu > 0
            && (call.guest_batch_cu as usize) < batch_len
        {
            let funded_end = start + call.guest_batch_cu as usize;
            record_slice(
                &mut pcs,
                &frame.pcs[start..funded_end],
                &frame.stack_ids[start..funded_end],
                true,
            );
            record_slice(
                &mut pcs,
                &frame.pcs[funded_end..=index],
                &frame.stack_ids[funded_end..=index],
                false,
            );
        } else {
            record_slice(
                &mut pcs,
                &frame.pcs[start..=index],
                &frame.stack_ids[start..=index],
                false,
            );
        }
        start = index + 1;
    }

    let mut exhausted_budget_steps = None;
    if meter.is_some_and(|m| m.completed_guest(frame)) {
        record_slice(
            &mut pcs,
            &frame.pcs[start..],
            &frame.stack_ids[start..],
            true,
        );
    } else if let Some(count) = meter.and_then(|m| budget_at_final_checkpoint(m, calls))
        && count <= frame.pcs.len().saturating_sub(start)
    {
        // The JIT can record later PCs before checking the instruction budget.
        let funded_end = start + count;
        record_slice(
            &mut pcs,
            &frame.pcs[start..funded_end],
            &frame.stack_ids[start..funded_end],
            true,
        );
        record_slice(
            &mut pcs,
            &frame.pcs[funded_end..],
            &frame.stack_ids[funded_end..],
            false,
        );
        exhausted_budget_steps = Some(count as u64);
    } else {
        record_slice(
            &mut pcs,
            &frame.pcs[start..],
            &frame.stack_ids[start..],
            false,
        );
    }

    Ok((pcs, exhausted_budget_steps))
}

fn budget_at_final_checkpoint(meter: &InvocationCharge, calls: &[SyscallCharge]) -> Option<usize> {
    if !meter.instruction_meter_exhausted || meter.entry_remaining_cu != Some(meter.inclusive_cu) {
        return None;
    }
    let mut remaining = meter.inclusive_cu.checked_sub(meter.guest_heap_cost?)?;
    for call in calls {
        if call.trace_index.is_none() || call.error.is_some() {
            return None;
        }
        remaining = remaining
            .checked_sub(call.guest_batch_cu)?
            .checked_sub(call.inclusive_cu)?;
    }
    usize::try_from(remaining).ok()
}

fn build_sites(pcs: PcCosts, cache: &mut Option<&mut SymbolCache>) -> Result<Vec<Site>> {
    let mut grouped = FxHashMap::<(u32, Option<usize>), Vec<(u64, PcCost)>>::default();
    for ((stack, pc), cost) in pcs {
        let source_id = match cache {
            Some(c) => Some(c.resolve_id(pc)?),
            None => None,
        };
        grouped
            .entry((stack, source_id))
            .or_default()
            .push((pc, cost));
    }
    let mut sites: Vec<Site> = grouped
        .into_iter()
        .map(|((stack, source_id), group)| {
            let source = match (source_id, cache.as_deref()) {
                (Some(id), Some(c)) => c.frames(id).to_vec(),
                _ => Vec::new(),
            };
            let guest_cu = group.iter().map(|(_, c)| c.guest).sum();
            let syscall_cu = group.iter().map(|(_, c)| c.syscall).sum();
            let pc_hits_without_guest_cu = group
                .iter()
                .filter(|(_, c)| c.visits > c.guest)
                .map(|(pc, c)| (*pc, c.visits - c.guest))
                .collect();
            let pc_hits = group.into_iter().map(|(pc, c)| (pc, c.visits)).collect();
            Site {
                phase: None,
                stack,
                source,
                pc_hits,
                pc_hits_without_guest_cu,
                guest_cu,
                syscall_cu,
            }
        })
        .collect();
    sites.sort_by(|a, b| a.stack.cmp(&b.stack).then_with(|| a.source.cmp(&b.source)));
    Ok(sites)
}

fn build_failure(
    frame: &Frame,
    meter: Option<&InvocationCharge>,
    syscalls: &[Call],
    exhausted_budget_steps: Option<u64>,
) -> Option<InvocationFailure> {
    meter.filter(|m| !m.succeeded).map(|m| InvocationFailure {
        exhausted_budget_steps,
        required_heap_cu: m.guest_heap_cost.filter(|_| m.heap_setup_exhausted),
        error: m
            .instruction_error
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| m.vm_error.clone())
            .unwrap_or_else(|| "program execution failed".into()),
        guest_return_status: frame.returned_status.filter(|_| m.completed_guest(frame)),
        terminal_syscall: frame.pcs.len().checked_sub(1).and_then(|last| {
            syscalls.iter().rposition(|call| {
                call.charge.trace_index == Some(last) && call.charge.error.is_some()
            })
        }),
    })
}

fn attribute(
    frame: Frame,
    charges: Vec<SyscallCharge>,
    meter: Option<&InvocationCharge>,
    own: Option<u64>,
    mut cache: Option<&mut SymbolCache>,
) -> Result<Invocation> {
    let mut stacks = Vec::with_capacity(frame.stacks.len());
    for entry in &frame.stacks {
        let source = match cache.as_deref_mut() {
            Some(c) => c.resolve_frames(entry.call_pc)?,
            None => Vec::new(),
        };
        stacks.push(Caller {
            parent: entry.parent,
            call_pc: entry.call_pc,
            target_pc: entry.target_pc,
            source,
        });
    }

    let (mut pcs, exhausted_budget_steps) = accumulate_guest_costs(&frame, &charges, meter)?;
    let mut syscalls = Vec::with_capacity(charges.len());
    let mut syscall_cu = 0;
    for charge in charges {
        let stack = charge
            .trace_index
            .and_then(|i| frame.stack_ids.get(i).copied());
        if let Some(cost) = charge.exclusive_cu {
            syscall_cu += cost;
            if let Some(key) = stack.zip(charge.pc) {
                pcs.get_mut(&key)
                    .context("syscall has no matching guest call site")?
                    .syscall += cost;
            }
        }
        syscalls.push(Call { charge, stack });
    }

    let guest_cu = pcs.values().map(|p| p.guest).sum::<u64>();
    let runtime_cu = own
        .map(|cu| {
            cu.checked_sub(guest_cu + syscall_cu).with_context(|| {
                format!(
                    "guest ({guest_cu}) and syscall ({syscall_cu}) charges exceed {cu} CU in frame {}",
                    frame.index
                )
            })
        })
        .transpose()?;
    let heap_cu = meter.and_then(|m| {
        if m.heap_setup_exhausted {
            Some(m.inclusive_cu)
        } else {
            m.guest_heap_cost.filter(|_| !frame.pcs.is_empty())
        }
    });
    if let (Some(heap), Some(runtime)) = (heap_cu, runtime_cu) {
        ensure!(
            heap <= runtime,
            "heap charge {heap} exceeds the {runtime} runtime CU in frame {}",
            frame.index
        );
    }

    let mut sites = build_sites(pcs, &mut cache)?;
    let phases = crate::phases::summarize(&stacks, &mut sites, syscall_cu, runtime_cu)?;
    let functions = crate::functions::summarize(
        frame.pcs.first().copied(),
        &frame.stacks,
        &frame.stack_ids,
        &sites,
        |pc| cache.as_deref().and_then(|c| c.outer_function(pc)),
    )?;
    let failure = build_failure(&frame, meter, &syscalls, exhausted_budget_steps);

    Ok(Invocation {
        phases,
        functions,
        index: frame.index,
        parent: frame.parent,
        depth: frame.depth,
        program: frame.program_id,
        instruction_hex: hex::encode(frame.instruction_data),
        succeeded: meter.map(|m| m.succeeded),
        failure,
        entry_pc: frame.pcs.first().copied(),
        last_pc: frame.pcs.last().copied(),
        entry_remaining_cu: meter.and_then(|m| m.entry_remaining_cu),
        inclusive_cu: meter.map(|m| m.inclusive_cu),
        exclusive_cu: own,
        guest_cu,
        syscall_cu,
        runtime_cu,
        heap_cu,
        sites,
        syscalls,
        stacks,
    })
}

//! Assign each compute unit to a single invocation and source location.
use std::{
    collections::{BTreeMap, BTreeSet},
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
    /// Part of runtime_cu, including a partial heap debit when Agave reports setup exhaustion.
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

/// Build a report from an observed run. Symbol bundles are keyed by program ID.
pub fn from_run(name: &str, run: Run, sidecars: &BTreeMap<String, Vec<u8>>) -> Result<Profile> {
    let mut program_sha256 = BTreeMap::new();
    let mut symbolizers = BTreeMap::new();
    for (id, elf) in &run.elfs {
        program_sha256.insert(id.clone(), hex::encode(Sha256::digest(elf)));
        symbolizers.insert(
            id.clone(),
            Symbolizer::from_elf(elf, sidecars.get(id).map(Vec::as_slice))
                .with_context(|| format!("resolve symbols for {id}"))?,
        );
    }
    for id in sidecars.keys() {
        ensure!(
            run.elfs.contains_key(id),
            "no executable recorded for symbols of {id}"
        );
    }

    let mut boundaries = BTreeMap::new();
    for entry in &run.meter.invocations {
        ensure!(
            boundaries.insert(entry.frame_index, entry).is_none(),
            "duplicate invocation meter for frame {}",
            entry.frame_index
        );
    }
    let mut syscalls = BTreeMap::<usize, Vec<_>>::new();
    for call in run.meter.syscalls {
        syscalls.entry(call.frame_index).or_default().push(call);
    }
    let mut children = BTreeMap::<usize, Vec<usize>>::new();
    for frame in &run.frames {
        if let Some(parent) = frame.parent {
            children.entry(parent).or_default().push(frame.index);
        }
    }

    let mut accounted = 0_u64;
    let mut frames = Vec::new();
    let mut visited = BTreeSet::new();
    for frame in run.frames {
        ensure!(
            visited.insert(frame.index),
            "duplicate trace frame {}",
            frame.index
        );
        let meter = boundaries.get(&frame.index);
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
        let resolver = symbolizers.get(&frame.program_id);
        let result = attribute(frame, calls, meter.copied(), own, resolver)?;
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
        source_line_cu: frames
            .iter()
            .flat_map(|f| &f.sites)
            .filter(|s| {
                s.source
                    .iter()
                    .any(|f| f.line.is_some() && f.file.is_some())
            })
            .map(|s| s.guest_cu + s.syscall_cu)
            .sum(),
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

fn settled_steps(
    frame: &Frame,
    calls: &[SyscallCharge],
    meter: Option<&InvocationCharge>,
) -> Result<(Vec<bool>, Option<u64>)> {
    let mut settled = vec![false; frame.pcs.len()];
    let mut start = 0;
    for call in calls {
        let Some(index) = call.trace_index else {
            continue;
        };
        ensure!(
            index >= start && frame.pcs.get(index).copied() == call.pc,
            "syscall trace disagrees with frame {} at index {index}",
            frame.index
        );
        let batch = &mut settled[start..=index];
        if batch.len() as u64 == call.guest_batch_cu {
            batch.fill(true);
        }
        start = index + 1;
    }
    if meter.is_some_and(|m| m.completed_guest(frame)) {
        settled[start..].fill(true);
    } else if let Some(count) = meter.and_then(|m| budget_at_final_checkpoint(m, calls))
        && let Some(prefix) = settled[start..].get_mut(..count)
    {
        // The JIT can record later PCs before checking the instruction budget.
        prefix.fill(true);
        return Ok((settled, Some(count as u64)));
    }
    Ok((settled, None))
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

fn attribute(
    frame: Frame,
    charges: Vec<SyscallCharge>,
    meter: Option<&InvocationCharge>,
    own: Option<u64>,
    symbols: Option<&Symbolizer>,
) -> Result<Invocation> {
    let resolve = |pc| {
        symbols
            .map(|s| s.resolve(pc))
            .transpose()
            .map(Option::unwrap_or_default)
    };
    let stacks: Vec<_> = frame
        .stacks
        .iter()
        .map(|entry| {
            Ok(Caller {
                parent: entry.parent,
                call_pc: entry.call_pc,
                target_pc: entry.target_pc,
                source: resolve(entry.call_pc)?,
            })
        })
        .collect::<Result<_>>()?;
    let (settled, exhausted_budget_steps) = settled_steps(&frame, &charges, meter)?;
    let mut pcs = BTreeMap::<(u32, u64), PcCost>::new();
    ensure!(
        frame.pcs.len() == frame.stack_ids.len(),
        "guest trace and stack length differ"
    );
    for ((pc, stack), charged) in frame.pcs.iter().zip(&frame.stack_ids).zip(settled) {
        let hit = pcs.entry((*stack, *pc)).or_default();
        hit.visits += 1;
        hit.guest += u64::from(charged);
    }
    let mut syscalls = Vec::new();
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
    let runtime_cu = own.map(|cu| cu.checked_sub(guest_cu + syscall_cu)
        .with_context(|| format!("guest ({guest_cu}) and syscall ({syscall_cu}) charges exceed {cu} CU in frame {}", frame.index)))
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
    let mut sites = BTreeMap::<(u32, Vec<SourceFrame>), Vec<(u64, PcCost)>>::new();
    let mut resolved = BTreeMap::new();
    for ((stack, pc), cost) in pcs {
        if let std::collections::btree_map::Entry::Vacant(slot) = resolved.entry(pc) {
            slot.insert(resolve(pc)?);
        }
        sites
            .entry((stack, resolved[&pc].clone()))
            .or_default()
            .push((pc, cost));
    }
    let mut sites: Vec<_> = sites
        .into_iter()
        .map(|((stack, source), group)| Site {
            phase: None,
            stack,
            source,
            guest_cu: group.iter().map(|(_, c)| c.guest).sum(),
            syscall_cu: group.iter().map(|(_, c)| c.syscall).sum(),
            pc_hits_without_guest_cu: group
                .iter()
                .filter(|(_, c)| c.visits > c.guest)
                .map(|(pc, c)| (*pc, c.visits - c.guest))
                .collect(),
            pc_hits: group.into_iter().map(|(pc, c)| (pc, c.visits)).collect(),
        })
        .collect();
    let phases = crate::phases::summarize(&stacks, &mut sites, syscall_cu, runtime_cu)?;
    let functions = crate::functions::summarize(
        frame.pcs.first().copied(),
        &frame.stacks,
        &frame.stack_ids,
        &sites,
        &resolved,
    )?;
    let failure = meter.filter(|m| !m.succeeded).map(|m| InvocationFailure {
        exhausted_budget_steps,
        required_heap_cu: m.guest_heap_cost.filter(|_| m.heap_setup_exhausted),
        error: m
            .instruction_error
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| m.vm_error.clone())
            .unwrap_or_else(|| "program execution failed".into()),
        guest_return_status: frame.returned_status.filter(|_| m.completed_guest(&frame)),
        terminal_syscall: frame.pcs.len().checked_sub(1).and_then(|last| {
            syscalls.iter().rposition(|call| {
                call.charge.trace_index == Some(last) && call.charge.error.is_some()
            })
        }),
    });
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

#[derive(Default)]
struct PcCost {
    visits: u64,
    guest: u64,
    syscall: u64,
}

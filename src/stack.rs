//! Recover physical guest call stacks from relocated instructions and the VM's executed PCs.

use std::collections::hash_map::Entry;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use solana_program_runtime::invoke_context::{Executable, RegisterTrace};
use solana_sbpf::ebpf;

use crate::hash::FxHashMap;

/// A guest call edge. Stack zero denotes the invocation entry. Other IDs are one-based.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackEntry {
    pub parent: u32,
    pub call_pc: u64,
    pub target_pc: u64,
}

#[derive(Default)]
pub(crate) struct GuestTrace {
    pub returned_status: Option<u64>,
    pub pcs: Vec<u64>,
    pub ids: Vec<u32>,
    pub stacks: Vec<StackEntry>,
}

pub(crate) fn trace(executable: &Executable, registers: RegisterTrace<'_>) -> Result<GuestTrace> {
    let (_, text) = executable.get_text_bytes();
    let version = executable.get_sbpf_version();
    let static_syscalls = version.static_syscalls();
    let text_insns = (text.len() / ebpf::INSN_SIZE) as u64;
    let mut guest = GuestTrace {
        pcs: Vec::with_capacity(registers.len()),
        ids: Vec::with_capacity(registers.len()),
        stacks: Vec::new(),
        returned_status: None,
    };
    let mut edges = FxHashMap::default();
    let mut stack = 0u32;
    for (index, registers_at_pc) in registers.iter().enumerate() {
        let pc = registers_at_pc[11];
        guest.pcs.push(pc);
        guest.ids.push(stack);

        ensure!(pc < text_insns, "guest PC {pc} exceeds loaded text");
        let offset = pc as usize;
        let opcode = text[offset * ebpf::INSN_SIZE];
        let Some(next) = registers.get(index + 1) else {
            if opcode == ebpf::EXIT && stack == 0 {
                guest.returned_status = Some(registers_at_pc[0]);
            }
            break;
        };
        let next_pc = next[11];
        match opcode {
            ebpf::EXIT => {
                let parent = stack
                    .checked_sub(1)
                    .context("trace continues after root EXIT")?;
                let entry = &guest.stacks[parent as usize];
                ensure!(
                    entry.call_pc + 1 == next_pc,
                    "EXIT at PC {pc} returned to unexpected PC {next_pc}"
                );
                stack = entry.parent;
            }
            ebpf::CALL_REG | ebpf::CALL_IMM => {
                if opcode == ebpf::CALL_IMM {
                    let insn = ebpf::get_insn(text, offset);
                    // New ELFs encode relative guest calls with src=1. Older
                    // ELFs use hashes for both calls and syscalls.
                    let guest_target = if static_syscalls {
                        (insn.src == 1)
                            .then(|| version.calculate_call_imm_target_pc(offset, insn.imm) as u64)
                    } else {
                        executable
                            .get_function_registry()
                            .lookup_by_key(insn.imm as u32)
                            .map(|(_, callee)| callee as u64)
                    };
                    let Some(target) = guest_target else { continue };
                    ensure!(
                        target == next_pc,
                        "guest call at PC {pc} expected target {target}, observed {next_pc}"
                    );
                }
                // CALL_REG's next recorded PC is the target selected by the VM,
                // including targets that share a call site or are adjacent to it.
                stack = match edges.entry((stack, pc, next_pc)) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        guest.stacks.push(StackEntry {
                            parent: stack,
                            call_pc: pc,
                            target_pc: next_pc,
                        });
                        *entry.insert(
                            u32::try_from(guest.stacks.len())
                                .context("too many distinct guest call paths")?,
                        )
                    }
                };
            }
            _ => {}
        }
    }
    Ok(guest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sbpf::program::{BuiltinProgram, FunctionRegistry, SBPFVersion};
    use std::sync::Arc;

    #[test]
    fn repeated_indirect_calls_keep_the_observed_target_and_return_to_the_caller() -> Result<()> {
        // Guest PCs: 0 calls 3, 1 loops or exits, 2 exits, 3 calls via register,
        // 4 returns to 1, and leaf functions 5 and 6 both return to 4.
        for version in [SBPFVersion::V0, SBPFVersion::V2, SBPFVersion::V3] {
            let mut text = vec![0; 7 * ebpf::INSN_SIZE];
            let mut registry = FunctionRegistry::default();
            text[0] = ebpf::CALL_IMM;
            if version.static_syscalls() {
                text[1] = 0x10;
                text[4..8].copy_from_slice(&2i32.to_le_bytes());
            } else {
                registry.register_function(37, b"helper".to_vec(), 3)?;
                text[4..8].copy_from_slice(&37i32.to_le_bytes());
            }
            text[8] = ebpf::JNE64_IMM;
            text[10..12].copy_from_slice(&(-2i16).to_le_bytes());
            text[2 * ebpf::INSN_SIZE] = ebpf::EXIT;
            text[3 * ebpf::INSN_SIZE] = ebpf::CALL_REG;
            for pc in 4..7 {
                text[pc * ebpf::INSN_SIZE] = ebpf::EXIT;
            }
            let executable = Executable::from_text_bytes(
                &text,
                Arc::new(BuiltinProgram::new_mock()),
                version,
                registry,
            )
            .expect("test guest text loads");
            let registers = [0, 3, 5, 4, 1, 0, 3, 6, 4, 1, 2].map(|pc| {
                let mut row = [0; 12];
                row[11] = pc;
                row
            });
            let result = trace(&executable, &registers)?;
            assert_eq!(result.ids, [0, 1, 2, 1, 0, 0, 1, 3, 1, 0, 0]);
            assert_eq!(
                result
                    .stacks
                    .iter()
                    .map(|edge| (edge.parent, edge.call_pc, edge.target_pc))
                    .collect::<Vec<_>>(),
                [(0, 0, 3), (1, 3, 5), (1, 3, 6)]
            );
        }
        Ok(())
    }
}

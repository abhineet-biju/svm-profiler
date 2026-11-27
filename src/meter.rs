//! Observe the transaction meter at native invocation and guest syscall boundaries.

use std::{cell::RefCell, collections::BTreeMap, sync::OnceLock};

use litesvm::LiteSVM;
use serde::{Deserialize, Serialize};
use solana_program_runtime::{
    invoke_context::InvokeContext,
    program_cache_entry::{ProgramCacheEntry, ProgramCacheEntryType},
};
use solana_sbpf::{
    elf::ElfError,
    program::{BuiltinFunction, BuiltinProgram, JitCompiler},
    vm::{ContextObject, EbpfVm, EncryptedHostAddressToEbpfVm},
};

type Context = InvokeContext<'static, 'static>;
type NativeFunction = BuiltinFunction<Context>;
type VmAddress = EncryptedHostAddressToEbpfVm<Context>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeterTrace {
    pub invocations: Vec<InvocationCharge>,
    pub syscalls: Vec<SyscallCharge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvocationCharge {
    pub frame_index: usize,
    pub parent_index: Option<usize>,
    pub program_id: String,
    pub inclusive_cu: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyscallCharge {
    pub frame_index: usize,
    /// Guest instruction offset and position in this invocation's register trace.
    pub pc: Option<u64>,
    pub trace_index: Option<usize>,
    pub name: String,
    /// Meter movement after the guest instructions leading to this syscall settle.
    pub inclusive_cu: u64,
    pub child_frames: Vec<usize>,
    /// Includes only work performed on this side of the CPI boundary.
    pub exclusive_cu: Option<u64>,
}

#[derive(Default)]
struct Capture {
    trace: MeterTrace,
    original_builtins: BTreeMap<[u8; 32], NativeFunction>,
}

thread_local! {
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

struct RestoreCapture(Option<Capture>);

impl Drop for RestoreCapture {
    fn drop(&mut self) {
        CAPTURE.set(self.0.take());
    }
}

/// Capture a synchronous LiteSVM run on the calling thread.
pub fn capture<T>(run: impl FnOnce() -> T) -> (T, MeterTrace) {
    let _restore = RestoreCapture(CAPTURE.replace(Some(Capture::default())));
    let result = run();
    let mut trace = CAPTURE
        .take()
        .expect("capture is active until run returns")
        .trace;
    trace.invocations.sort_by_key(|frame| frame.frame_index);
    trace
        .syscalls
        .sort_by_key(|syscall| (syscall.frame_index, syscall.trace_index));
    (result, trace)
}

/// Install callbacks before loading the programs to be profiled. The registrar
/// changes existing entries. It never adds a syscall that a feature gate disabled.
pub fn instrument(svm: LiteSVM) -> LiteSVM {
    svm.with_custom_syscall("svm_profiler_observer", register_syscalls)
}

/// Install invocation observers in the temporary cache passed to LiteSVM's
/// `before_invocation` callback. Keep program accounts and guest ELFs untouched.
pub fn instrument_invocations(context: &mut InvokeContext<'_, '_>) {
    if !CAPTURE.with_borrow(|capture| capture.is_some()) {
        return;
    }
    let tx = &context.transaction_context;
    let accounts = (0..tx.get_number_of_accounts())
        .filter_map(|index| tx.get_key_of_account_at_index(index).ok().copied());
    let loaders = [
        solana_sdk_ids::bpf_loader::ID,
        solana_sdk_ids::bpf_loader_deprecated::ID,
        solana_sdk_ids::bpf_loader_upgradeable::ID,
        solana_sdk_ids::loader_v4::ID,
    ];
    let keys: std::collections::BTreeSet<_> = accounts.chain(loaders).collect();
    let cache = &mut context.program_cache_for_tx_batch;
    for key in keys {
        let Some(entry) = cache.find(&key) else {
            continue;
        };
        let ProgramCacheEntryType::Builtin(builtin) = &entry.program else {
            continue;
        };
        let Some((_, (original, _))) = builtin
            .get_function_registry()
            .lookup_by_name(b"entrypoint")
        else {
            continue;
        };
        CAPTURE.with_borrow_mut(|capture| {
            if let Some(capture) = capture {
                capture.original_builtins.insert(key.to_bytes(), original);
            }
        });
        let mut replacement = ProgramCacheEntry::new_builtin(
            entry.deployment_slot,
            entry.account_size,
            register_builtin,
        );
        replacement.account_owner = entry.account_owner;
        replacement.effective_slot = entry.effective_slot;
        replacement.stats = entry.stats.clone();
        replacement.latest_access_slot = entry
            .latest_access_slot
            .load(std::sync::atomic::Ordering::Relaxed)
            .into();
        cache.replenish(key, replacement.into());
    }
}

// Invoke the original VM adapter, including its normal meter flush and error handling.
// The interpreter passes the five args in the VM. Native JIT code passes them in
// host registers. invoke_function takes args from the VM, so preserve its scratch
// registers across the forwarding call.
fn forward(vm: &mut EbpfVm<'_, Context>, original: NativeFunction, args: [u64; 5]) {
    let mut saved = [0; 5];
    saved.copy_from_slice(&vm.registers[1..6]);
    vm.registers[1..6].copy_from_slice(&args);
    vm.invoke_function(original);
    vm.registers[1..6].copy_from_slice(&saved);
}

fn register_builtin(program: &mut BuiltinProgram<Context>, name: &str) -> Result<(), ElfError> {
    program.register_function(
        name,
        (observe_builtin, |jit| {
            jit.emit_external_call(observe_builtin)
        }),
    )
}

fn observe_builtin(mut address: VmAddress, a: u64, b: u64, c: u64, d: u64, e: u64) {
    // SAFETY: the dispatcher owns this VM address for the duration of the call.
    // forward reborrows the VM exactly as the upstream dispatcher does.
    unsafe {
        address.with_vm(|vm| {
            let context = vm.context();
            let ix = context
                .transaction_context
                .get_current_instruction_context()
                .expect("Agave invokes a builtin with a current instruction");
            let program = *ix
                .get_program_key()
                .expect("Agave already resolved the program");
            let owner = ix
                .get_program_owner()
                .expect("Agave already resolved the owner");
            let builtin = if owner == solana_sdk_ids::native_loader::ID {
                program
            } else {
                owner
            };
            let frame_index = ix.get_index_in_trace();
            let parent_index = (ix.get_stack_height() > 1).then(|| ix.get_index_of_caller());
            let original = CAPTURE.with_borrow(|capture| {
                capture
                    .as_ref()
                    .and_then(|c| c.original_builtins.get(&builtin.to_bytes()).copied())
                    .expect("every wrapped builtin has an original function in this capture")
            });
            let before = context.get_remaining();
            forward(vm, original, [a, b, c, d, e]);
            let inclusive_cu = before - vm.context().get_remaining();
            CAPTURE.with_borrow_mut(|capture| {
                if let Some(capture) = capture {
                    capture.trace.invocations.push(InvocationCharge {
                        frame_index,
                        parent_index,
                        program_id: program.to_string(),
                        inclusive_cu,
                    });
                }
            });
        });
    }
}

fn observe_syscall(
    mut address: VmAddress,
    original: NativeFunction,
    name: &'static str,
    args: [u64; 5],
) {
    // SAFETY: this is the unique VM address passed by the runtime. No reference
    // derived from it is held across another access to the address.
    unsafe {
        address.with_vm(|vm| {
            if !CAPTURE.with_borrow(|capture| capture.is_some()) {
                forward(vm, original, args);
                return;
            }
            let pc = vm.register_trace.last().map(|regs| regs[11]);
            let trace_index = vm.register_trace.len().checked_sub(1);
            // BuiltinFunctionDefinition::vm deducts this batch immediately before
            // entering the syscall. It belongs to the guest PCs, including the call.
            let pending_guest = vm.previous_instruction_meter - vm.due_insn_count;
            let ctx = vm.context();
            let before = ctx.get_remaining().saturating_sub(pending_guest);
            let frame_index = ctx
                .transaction_context
                .get_current_instruction_index()
                .expect("syscalls execute inside an invocation");
            let first_child = ctx.transaction_context.get_instruction_trace_length();
            forward(vm, original, args);
            let ctx = vm.context();
            let inclusive_cu = before - ctx.get_remaining();
            let child_frames: Vec<_> = (first_child
                ..ctx.transaction_context.get_instruction_trace_length())
                .filter(|&index| {
                    ctx.transaction_context
                        .get_instruction_context_at_index_in_trace(index)
                        .is_ok_and(|ix| ix.get_index_of_caller() == frame_index)
                })
                .collect();
            CAPTURE.with_borrow_mut(|capture| {
                if let Some(capture) = capture {
                    let exclusive_cu =
                        child_frames.iter().try_fold(inclusive_cu, |remaining, id| {
                            let child = capture
                                .trace
                                .invocations
                                .iter()
                                .rev()
                                .find(|c| c.frame_index == *id)?;
                            remaining.checked_sub(child.inclusive_cu)
                        });
                    capture.trace.syscalls.push(SyscallCharge {
                        frame_index,
                        pc,
                        trace_index,
                        name: name.into(),
                        inclusive_cu,
                        exclusive_cu,
                        child_frames,
                    });
                }
            });
        });
    }
}

// The VM ABI passes a function pointer without a symbol argument. A trampoline
// per name lets us observe the *actual* registered function, including on failures
// when the guest may not produce a complete instruction trace.
macro_rules! syscall_observers {
    ($($name:ident),+ $(,)?) => {
        fn register_syscalls(program: &mut BuiltinProgram<Context>, _: &str) -> Result<(), ElfError> {
            $({
                const NAME: &str = stringify!($name);
                static ORIGINAL: OnceLock<NativeFunction> = OnceLock::new();
                fn dispatch(address: VmAddress, a: u64, b: u64, c: u64, d: u64, e: u64) {
                    let original = *ORIGINAL.get().expect("registry initialized before execution");
                    observe_syscall(address, original, NAME, [a, b, c, d, e]);
                }
                fn codegen(jit: &mut JitCompiler<Context>) {
                    jit.emit_external_call(dispatch);
                }
                if let Some((_, (original, _))) = program.get_function_registry().lookup_by_name(NAME.as_bytes()) {
                    let registered = ORIGINAL.get_or_init(|| original);
                    assert!(std::ptr::fn_addr_eq(*registered, original), "different implementation registered for {NAME}");
                    program.unregister_function(NAME);
                    program.register_function(NAME, (dispatch, codegen))?;
                }
            })+
            Ok(())
        }
    };
}

syscall_observers!(
    abort,
    sol_alloc_free_,
    sol_alt_bn128_compression,
    sol_alt_bn128_group_op,
    sol_big_mod_exp,
    sol_blake3,
    sol_create_program_address,
    sol_curve_decompress,
    sol_curve_group_op,
    sol_curve_multiscalar_mul,
    sol_curve_pairing_map,
    sol_curve_validate_point,
    sol_get_clock_sysvar,
    sol_get_epoch_rewards_sysvar,
    sol_get_epoch_schedule_sysvar,
    sol_get_epoch_stake,
    sol_get_fees_sysvar,
    sol_get_last_restart_slot,
    sol_get_processed_sibling_instruction,
    sol_get_rent_sysvar,
    sol_get_return_data,
    sol_get_stack_height,
    sol_get_sysvar,
    sol_invoke_signed_c,
    sol_invoke_signed_rust,
    sol_keccak256,
    sol_log_,
    sol_log_64_,
    sol_log_compute_units_,
    sol_log_data,
    sol_log_pubkey,
    sol_memcmp_,
    sol_memcpy_,
    sol_memmove_,
    sol_memset_,
    sol_panic_,
    sol_poseidon,
    sol_remaining_compute_units,
    sol_secp256k1_recover,
    sol_set_return_data,
    sol_sha256,
    sol_sha512,
    sol_try_find_program_address,
);

//! Observe the transaction meter at native invocation and guest syscall boundaries.

use std::{cell::RefCell, collections::BTreeSet, sync::OnceLock};

use litesvm::LiteSVM;
use serde::{Deserialize, Serialize};
use solana_instruction::error::InstructionError;
use solana_program_runtime::{
    invoke_context::InvokeContext,
    program_cache_entry::{ProgramCacheEntry, ProgramCacheEntryType},
};
use solana_sbpf::{
    elf::ElfError,
    error::{EbpfError, ProgramResult},
    program::{BuiltinFunction, BuiltinProgram, JitCompiler},
    vm::{ContextObject, EbpfVm, EncryptedHostAddressToEbpfVm},
};

use crate::hash::FxHashMap;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_remaining_cu: Option<u64>,
    pub inclusive_cu: u64,
    /// Agave's heap setup charge if this dispatch enters the guest VM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_heap_cost: Option<u64>,
    #[serde(default)]
    pub heap_setup_exhausted: bool,
    /// Whether the builtin dispatcher returned success for this invocation.
    pub succeeded: bool,
    /// Typed error returned by the native loader, when present. The guest's
    /// final EXIT and r0 disambiguate an ordinary program error from a VM trap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction_error: Option<InstructionError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_error: Option<String>,
    #[serde(default)]
    pub instruction_meter_exhausted: bool,
}

impl InvocationCharge {
    /// Whether the final guest instruction batch settled normally.
    #[must_use]
    pub fn completed_guest(&self, frame: &crate::runner::Frame) -> bool {
        self.succeeded
            || frame.returned_status.is_some_and(|status| {
                status != 0 && self.instruction_error.as_ref() == Some(&status.into())
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyscallCharge {
    pub frame_index: usize,
    /// Guest instruction offset and position in this invocation's register trace.
    pub pc: Option<u64>,
    pub trace_index: Option<usize>,
    pub name: String,
    /// Metered guest instructions settled at entry, before the syscall charge.
    /// This includes the guest call instruction and excludes the host syscall.
    pub guest_batch_cu: u64,
    /// Meter movement after the guest instructions leading to this syscall settle.
    pub inclusive_cu: u64,
    pub child_frames: Vec<usize>,
    /// Includes only work performed on this side of the CPI boundary.
    pub exclusive_cu: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Bump attempts of a successful PDA search, derived from its measured debit
    /// and this runtime's per-attempt charge.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pda_attempts: Option<u64>,
}

#[derive(Default)]
struct Capture {
    trace: MeterTrace,
    original_builtins: FxHashMap<[u8; 32], NativeFunction>,
    invocation_cu: FxHashMap<usize, u64>,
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

/// Capture a synchronous `LiteSVM` run on the calling thread.
pub(crate) fn capture<T>(run: impl FnOnce() -> T) -> (T, MeterTrace) {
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
pub(crate) fn instrument(svm: LiteSVM) -> LiteSVM {
    svm.with_custom_syscall("svm_profiler_observer", register_syscalls)
}

/// Install invocation observers in the temporary cache passed to `LiteSVM`'s
/// `before_invocation` callback. Keep program accounts and guest ELFs untouched.
pub(crate) fn instrument_invocations(context: &mut InvokeContext<'_, '_>) {
    if !CAPTURE.with_borrow(Option::is_some) {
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
    let keys: BTreeSet<_> = accounts.chain(loaders).collect();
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
        if std::ptr::fn_addr_eq(original, observe_builtin as NativeFunction) {
            continue;
        }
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
            jit.emit_external_call(observe_builtin);
        }),
    )
}

fn observe_builtin(mut address: VmAddress, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64) {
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
            let is_native = owner == solana_sdk_ids::native_loader::ID;
            let builtin = if is_native { program } else { owner };
            let frame_index = ix.get_index_in_trace();
            let parent_index = (ix.get_stack_height() > 1).then(|| ix.get_index_of_caller());
            let original = CAPTURE.with_borrow(|capture| {
                capture
                    .as_ref()
                    .and_then(|c| c.original_builtins.get(&builtin.to_bytes()).copied())
                    .expect("every wrapped builtin has an original function in this capture")
            });
            let before = context.get_remaining();
            let guest_heap_cost = (!is_native).then(|| {
                solana_program_runtime::vm::calculate_heap_cost(
                    context.get_compute_budget().heap_size,
                    context.get_execution_cost().heap_cost,
                )
            });
            forward(vm, original, [arg1, arg2, arg3, arg4, arg5]);
            let succeeded = vm.program_result.is_ok();
            let instruction_error = match &vm.program_result {
                ProgramResult::Err(EbpfError::SyscallError(error)) => {
                    error.downcast_ref::<InstructionError>().cloned()
                }
                ProgramResult::Ok(_) | ProgramResult::Err(_) => None,
            };
            let vm_error = match &vm.program_result {
                ProgramResult::Err(e) if instruction_error.is_none() => Some(e.to_string()),
                ProgramResult::Ok(_) | ProgramResult::Err(_) => None,
            };
            let inclusive_cu = before.saturating_sub(vm.context().get_remaining());
            let heap_setup_exhausted = guest_heap_cost.is_some_and(|heap| before < heap)
                && inclusive_cu == before
                && instruction_error == Some(InstructionError::ProgramEnvironmentSetupFailure)
                && vm.context().get_log_collector().is_some_and(|log| {
                    log.borrow()
                        .get_recorded_content()
                        .last()
                        .is_some_and(|line| {
                            line == "Failed to create SBF VM: Computational budget exceeded"
                        })
                });
            let instruction_meter_exhausted = match &vm.program_result {
                ProgramResult::Err(EbpfError::SyscallError(error)) => matches!(
                    error.downcast_ref::<EbpfError>(),
                    Some(EbpfError::ExceededMaxInstructions)
                ),
                ProgramResult::Err(EbpfError::ExceededMaxInstructions) => true,
                ProgramResult::Ok(_) | ProgramResult::Err(_) => false,
            };
            CAPTURE.with_borrow_mut(|capture| {
                if let Some(capture) = capture {
                    capture.invocation_cu.insert(frame_index, inclusive_cu);
                    capture.trace.invocations.push(InvocationCharge {
                        frame_index,
                        parent_index,
                        program_id: program.to_string(),
                        entry_remaining_cu: Some(before),
                        inclusive_cu,
                        guest_heap_cost,
                        heap_setup_exhausted,
                        succeeded,
                        instruction_error,
                        vm_error,
                        instruction_meter_exhausted,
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
            if !CAPTURE.with_borrow(Option::is_some) {
                forward(vm, original, args);
                return;
            }
            let pc = vm.register_trace.last().map(|regs| regs[11]);
            let trace_index = vm.register_trace.len().checked_sub(1);
            // BuiltinFunctionDefinition::vm deducts this batch immediately before
            // entering the syscall. It belongs to the guest PCs, including the call.
            let pending_guest = vm
                .previous_instruction_meter
                .saturating_sub(vm.due_insn_count);
            let ctx = vm.context();
            let remaining = ctx.get_remaining();
            let guest_batch_cu = pending_guest.min(remaining);
            let before = remaining - guest_batch_cu;
            let frame_index = ctx
                .transaction_context
                .get_current_instruction_index()
                .expect("syscalls execute inside an invocation");
            let first_child = ctx.transaction_context.get_instruction_trace_length();
            forward(vm, original, args);
            let found_pda = name == "sol_try_find_program_address"
                && matches!(vm.program_result, ProgramResult::Ok(0));
            let error = match &vm.program_result {
                ProgramResult::Err(e) => Some(e.to_string()),
                ProgramResult::Ok(_) => None,
            };
            let ctx = vm.context();
            let inclusive_cu = before.saturating_sub(ctx.get_remaining());
            let attempt_cost = ctx.get_execution_cost().create_program_address_units;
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
                            let child_cu = capture.invocation_cu.get(id)?;
                            remaining.checked_sub(*child_cu)
                        });
                    let pda_attempts = exclusive_cu.and_then(|cu| {
                        (found_pda
                            && attempt_cost != 0
                            && cu > 0
                            && cu.is_multiple_of(attempt_cost))
                        .then(|| cu / attempt_cost)
                    });
                    capture.trace.syscalls.push(SyscallCharge {
                        frame_index,
                        pc,
                        trace_index,
                        name: name.into(),
                        guest_batch_cu,
                        inclusive_cu,
                        exclusive_cu,
                        error,
                        pda_attempts,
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
        #[cfg(test)]
        const OBSERVED_SYSCALLS: &[&str] = &[$(stringify!($name)),+];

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
                if let Some((_, (original, _))) = program.get_function_registry().lookup_by_name(NAME.as_bytes())
                    && !std::ptr::fn_addr_eq(original, dispatch as NativeFunction)
                {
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

#[cfg(test)]
mod tests {
    use crate::{fixture::Fixture, runner};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};
    use std::path::Path;

    const MEMO: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";

    fn fixture(instructions: Value) -> Fixture {
        let payer = "6x5SYnLroiN7WYq8NQYU9KHcH4YjpBbwpUfVu3EB7ieH";
        serde_json::from_value(json!({
            "version": 1,
            "name": "meter boundaries",
            "payer": payer,
            "accounts": [{"address": payer, "owner":"11111111111111111111111111111111", "lamports": 100000000}],
            "instructions": instructions
        })).unwrap()
    }

    #[test]
    fn syscall_costs_follow_the_bytes_logged_at_the_call_site() {
        // SPL Memo emits the input as a formatted log. Agave charges sol_log_
        // max(100, formatted byte length), regardless of the surrounding Rust work.
        let fixture = fixture(json!([
            {"program_id": MEMO, "data": STANDARD.encode("hi")},
            {"program_id": MEMO, "data": STANDARD.encode("x".repeat(160))},
        ]));
        let run = runner::run(&fixture, Path::new(".")).unwrap();
        assert_eq!(run.error, None);
        let calls: Vec<_> = run
            .meter
            .syscalls
            .iter()
            .filter(|call| call.name == "sol_log_")
            .collect();
        let messages: Vec<_> = run
            .metadata
            .logs
            .iter()
            .filter_map(|line| line.strip_prefix("Program log: "))
            .collect();
        assert_eq!(calls.len(), messages.len());
        assert!(messages.iter().any(|message| message.len() > 100));
        for (call, message) in calls.iter().zip(messages) {
            let expected = 100u64.max(message.len() as u64);
            assert_eq!(call.inclusive_cu, expected);
            assert_eq!(call.exclusive_cu, Some(expected));
            assert_eq!(
                call.pc,
                Some(run.frames[call.frame_index].pcs[call.trace_index.unwrap()])
            );
        }
        let top_level_total: u64 = run
            .meter
            .invocations
            .iter()
            .map(|frame| frame.inclusive_cu)
            .sum();
        assert_eq!(top_level_total, run.metadata.compute_units_consumed);
    }

    #[test]
    fn exhausted_frame_preserves_observed_meter_and_call_boundaries() {
        let fixture = fixture(json!([
            {"program_id": "ComputeBudget111111111111111111111111111111",
             "data": STANDARD.encode([2, 164, 0, 0, 0])},
            {"program_id": MEMO, "data": STANDARD.encode("memo")},
        ]));
        let run = runner::run(&fixture, Path::new(".")).unwrap();
        assert!(run.error.is_some());
        assert_eq!(run.metadata.compute_units_consumed, 164);
        let memo = &run.meter.invocations[1];
        assert_eq!(memo.inclusive_cu, 14);
        assert!(!memo.succeeded);
        assert!(!run.frames[1].pcs.is_empty());
        assert!(
            run.meter.syscalls.is_empty(),
            "meter expires before the first syscall"
        );
        // The JIT emits register snapshots between budget checkpoints. On this
        // path it records guest PCs past the last CU; the interpreter stops sooner.
        #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
        assert!(run.frames[1].pcs.len() as u64 > memo.inclusive_cu);
        let profile =
            crate::profile::from_run("budget boundary", run, &std::collections::BTreeMap::new())
                .expect("checkpoint overruns must still produce a profile");
        let frame = &profile.frames[1];
        assert_eq!(
            frame.failure.as_ref().unwrap().exhausted_budget_steps,
            Some(14)
        );
        assert_eq!(frame.guest_cu, 14);
        assert_eq!(frame.runtime_cu, Some(0));
        assert_eq!(profile.unattributed_cu, 0);
    }

    #[test]
    fn heap_setup_failure_records_only_the_available_budget() -> anyhow::Result<()> {
        let input = fixture(json!([
            {"program_id": "ComputeBudget111111111111111111111111111111",
             "data": STANDARD.encode([1, 0, 0, 1, 0])},
            {"program_id": "ComputeBudget111111111111111111111111111111",
             "data": STANDARD.encode([2, 51, 1, 0, 0])},
            {"program_id": MEMO, "data": STANDARD.encode("memo")}
        ]));
        let profile = crate::profile::profile(&input, Path::new("."))?;
        let frame = &profile.frames[2];
        assert_eq!(profile.transaction_cu, 307);
        assert_eq!(frame.entry_pc, None);
        assert_eq!(frame.failure.as_ref().unwrap().required_heap_cu, Some(8));
        assert_eq!((frame.runtime_cu, frame.heap_cu), (Some(7), Some(7)));
        Ok(())
    }

    #[test]
    fn normal_guest_error_settles_the_final_batch() -> anyhow::Result<()> {
        let input = fixture(json!([{
            "program_id": "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
            "data": STANDARD.encode([0xff])
        }]));
        let run = runner::run(&input, Path::new("."))?;
        assert!(run.error.is_some());
        let frame = &run.frames[0];
        let charge = &run.meter.invocations[0];
        assert!(!charge.succeeded);
        assert!(
            charge.completed_guest(frame),
            "unknown token instruction exits with a program error: final r0 {:?}, meter {charge:?}, error {:?}, logs {:?}",
            frame.returned_status,
            run.error,
            run.metadata.logs
        );
        let hits = frame.pcs.len() as u64;
        let profile = crate::profile::from_run(
            "unknown token instruction",
            run,
            &std::collections::BTreeMap::new(),
        )?;
        assert_eq!(profile.frames[0].guest_cu, hits);
        assert_eq!(profile.frames[0].runtime_cu, Some(0));
        Ok(())
    }

    #[test]
    fn pda_bump_search_charges_each_attempt_at_the_same_guest_call() -> anyhow::Result<()> {
        use solana_address::Address;

        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        let mut fixture = Fixture::load(&base.join("create-ata.json"))?;
        fixture.instructions.truncate(1);
        let mut pc = None;
        for wanted_bump in [255, 252] {
            let ix = &mut fixture.instructions[0];
            let mint = ix.accounts[3].address;
            let token = ix.accounts[5].address;
            // Change only the ATA owner's public key and its corresponding address.
            // The SDK derives the bump independently of the guest and observer.
            let (owner, ata) = (0..=255)
                .find_map(|seed| {
                    let owner = Address::new_from_array([seed; 32]);
                    let (ata, bump) = Address::find_program_address(
                        &[owner.as_ref(), token.as_ref(), mint.as_ref()],
                        &ix.program_id,
                    );
                    (bump == wanted_bump).then_some((owner, ata))
                })
                .expect("the fixed owner corpus covers both bump lengths");
            ix.accounts[1].address = ata;
            ix.accounts[2].address = owner;
            let run = runner::run(&fixture, &base)?;
            assert_eq!(run.error, None);
            let mut searches = run
                .meter
                .syscalls
                .iter()
                .filter(|c| c.frame_index == 0 && c.name == "sol_try_find_program_address");
            let call = searches
                .next()
                .expect("ATA derives its address in the caller");
            assert!(searches.next().is_none());
            let measured_pc = call.pc.expect("the syscall was traced");
            assert_eq!(*pc.get_or_insert(measured_pc), measured_pc);
            assert_eq!(call.pda_attempts, Some(256 - u64::from(wanted_bump)));
            assert_eq!(
                call.exclusive_cu,
                Some(1_500 * (256 - u64::from(wanted_bump)))
            );
        }
        Ok(())
    }

    #[test]
    fn all_registered_syscalls_are_observed() {
        use litesvm::LiteSVM;

        let mut all_active = LiteSVM::new_debuggable(true).get_feature_set_ref().clone();
        let inactive: Vec<_> = all_active.inactive().iter().copied().collect();
        for id in inactive {
            all_active.activate(&id, 0);
        }
        let all_inactive = Default::default();
        let stock = LiteSVM::new_debuggable(false);
        let stock_registry = stock
            .accounts_db()
            .environments
            .get_env_for_execution()
            .get_function_registry();
        for (label, mut svm) in [
            (
                "default",
                super::instrument(LiteSVM::new_debuggable(true)).with_default_programs(),
            ),
            (
                "all-active-after-instrument",
                super::instrument(LiteSVM::new_debuggable(true))
                    .with_default_programs()
                    .with_feature_set(all_active),
            ),
            (
                "all-inactive",
                super::instrument(LiteSVM::new_debuggable(true).with_feature_set(all_inactive))
                    .with_default_programs(),
            ),
        ] {
            let _ = svm.rebuild_caches();
            let env = svm.accounts_db().environments.get_env_for_execution();
            let mut missing = Vec::new();
            let mut unwrapped = Vec::new();
            for (_key, (name, (fn_ptr, _jit))) in env.get_function_registry().iter() {
                let name = String::from_utf8_lossy(name);
                if name == "svm_profiler_observer" {
                    continue;
                }
                if !super::OBSERVED_SYSCALLS.contains(&name.as_ref()) {
                    missing.push(name.into_owned());
                } else if let Some((_, (orig, _))) = stock_registry.lookup_by_name(name.as_bytes())
                    && std::ptr::fn_addr_eq(fn_ptr, orig)
                {
                    unwrapped.push(name.into_owned());
                }
            }
            missing.sort();
            unwrapped.sort();
            assert!(
                missing.is_empty(),
                "{label}: unobserved syscalls registered in Agave/LiteSVM: {missing:?}"
            );
            assert!(
                unwrapped.is_empty(),
                "{label}: syscalls lost observer wrapping: {unwrapped:?}"
            );
        }
    }

    #[test]
    fn partial_syscall_budget_attributes_guest_and_syscall_cu() -> anyhow::Result<()> {
        let base_fx = fixture(json!([
            {"program_id": MEMO, "data": STANDARD.encode("memo")},
        ]));
        let base_run = runner::run(&base_fx, Path::new("."))?;
        let batch = base_run.meter.syscalls[0].guest_batch_cu;
        for (delta, expected_guest, expected_syscall) in [
            (-1i64, batch - 1, 0),
            (0, batch, 0),
            (5, batch, 5),
            (10, batch, 10),
        ] {
            let limit = u32::try_from(150i64 + i64::try_from(batch)? + delta)?;
            let mut data = vec![2u8];
            data.extend_from_slice(&limit.to_le_bytes());
            let fx = fixture(json!([
                {"program_id": "ComputeBudget111111111111111111111111111111",
                 "data": STANDARD.encode(data)},
                {"program_id": MEMO, "data": STANDARD.encode("memo")},
            ]));
            let run = runner::run(&fx, Path::new("."))?;
            let profile = crate::profile::from_run("pre-syscall", run, &Default::default())?;
            let frame = &profile.frames[1];
            assert_eq!(frame.guest_cu, expected_guest, "delta={delta}");
            assert_eq!(frame.syscall_cu, expected_syscall, "delta={delta}");
            assert_eq!(frame.runtime_cu, Some(0), "delta={delta}");
            assert_eq!(profile.unattributed_cu, 0, "delta={delta}");
        }
        Ok(())
    }
}

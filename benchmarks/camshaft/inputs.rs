use std::{cell::RefCell, collections::BTreeMap, error::Error, fs, path::PathBuf};

use anyhow::{Result, ensure};
use clap::Parser;
use litesvm::{InvocationInspectCallback, LiteSVM};
use serde_json::{Value, json};
use solana_bpf_loader_program::Entrypoint;
use solana_program_runtime::{
    invoke_context::InvokeContext, program_cache_entry::ProgramCacheEntry,
};
use solana_sbpf::{
    declare_builtin_function, program::BuiltinFunctionDefinition, vm::ContextObject,
};
use solana_sdk_ids::{bpf_loader, bpf_loader_upgradeable};
use solana_transaction::sanitized::SanitizedTransaction;
use svm_profiler::fixture::Fixture;

thread_local! {
    static INPUTS: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
    static TRACE: RefCell<BTreeMap<usize, Vec<u64>>> = const { RefCell::new(BTreeMap::new()) };
}

fn accounts(ctx: &InvokeContext<'_, '_>) -> Result<Vec<Value>> {
    let ix = ctx.transaction_context.get_current_instruction_context()?;
    let mut accounts = Vec::new();
    for index in 0..ix.get_number_of_instruction_accounts() {
        let account = ix.try_borrow_instruction_account(index)?;
        #[expect(deprecated, reason = "Agave serializes this flag into the guest ABI")]
        let executable = account.is_executable();
        accounts.push(json!({
            "pubkey": account.get_key().to_string(),
            "owner": account.get_owner().to_string(),
            "lamports": account.get_lamports(),
            "is_signer": account.is_signer(),
            "is_writable": account.is_writable(),
            "executable": executable,
            "data": hex::encode(account.get_data()),
        }));
    }
    Ok(accounts)
}

fn frame_input(ctx: &InvokeContext<'_, '_>) -> Result<Value> {
    let ix = ctx.transaction_context.get_current_instruction_context()?;
    let sysvars = ctx.environment_config.sysvar_cache();
    let rent = sysvars.get_rent()?;
    // Camshaft names the two legacy Rent fields; guest programs see these exact bytes.
    #[expect(deprecated)]
    let rent = json!({
        "lamports_per_byte_year": rent.lamports_per_byte,
        "exemption_threshold": f64::from_le_bytes(rent.exemption_threshold),
        "burn_percent": rent.burn_percent,
    });
    Ok(json!({
        "index": ix.get_index_in_trace(),
        "depth": ix.get_stack_height(),
        "heap_bytes": ctx.get_compute_budget().heap_size,
        "input": {
            "program_id": ix.get_program_key()?.to_string(),
            "instruction_data": hex::encode(ix.get_instruction_data()),
            "accounts": accounts(ctx)?,
            "clock": *sysvars.get_clock()?,
            "rent": rent,
            "compute_unit_limit": ctx.get_remaining(),
        }
    }))
}

declare_builtin_function!(
    Capture,
    fn rust(
        ctx: &mut InvokeContext<'static, 'static>,
        a: u64,
        b: u64,
        c: u64,
        d: u64,
        e: u64,
    ) -> Result<u64, Box<dyn Error>> {
        let input = frame_input(ctx)?;
        let position = INPUTS.with_borrow_mut(|inputs| {
            inputs.push(input);
            inputs.len() - 1
        });
        let result = Entrypoint::rust(ctx, a, b, c, d, e);
        let after = accounts(ctx)?;
        INPUTS.with_borrow_mut(|inputs| inputs[position]["after"] = after.into());
        result
    }
);

struct GuestLoader;

impl InvocationInspectCallback for GuestLoader {
    fn before_invocation(
        &self,
        _: &LiteSVM,
        _: &SanitizedTransaction,
        _: &[u16],
        ctx: &mut InvokeContext,
        _: bool,
    ) {
        let cache = &mut ctx.program_cache_for_tx_batch;
        for id in [bpf_loader::ID, bpf_loader_upgradeable::ID] {
            let original = cache.find(&id).expect("standard BPF loader");
            let entry = ProgramCacheEntry::new_builtin(
                original.deployment_slot,
                original.account_size,
                Capture::register,
            );
            cache.replenish(id, entry.into());
        }
    }

    fn after_invocation(
        &self,
        _: &LiteSVM,
        _: &SanitizedTransaction,
        _: &[u16],
        ctx: &InvokeContext,
        tracing: bool,
    ) {
        if tracing {
            ctx.iterate_vm_traces(&|ix, _, regs| {
                TRACE.with_borrow_mut(|trace| {
                    trace.insert(
                        ix.get_index_in_trace(),
                        regs.iter().map(|r| r[11]).collect(),
                    );
                });
            });
        }
    }
}

#[derive(Parser)]
struct Args {
    fixture: PathBuf,
    elf_dir: PathBuf,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let fixture = Fixture::load(&args.fixture)?;
    let base = args
        .fixture
        .parent()
        .expect("fixture has a parent directory");
    let mut baseline = fixture.load_vm(base, LiteSVM::new_debuggable(false))?;
    let tx = fixture.message(&baseline)?;
    let reference = baseline.send_transaction(tx.clone());
    let mut inputs = Vec::new();
    for tracing in [false, true] {
        let mut svm = fixture.load_vm(base, LiteSVM::new_debuggable(tracing))?;
        svm.set_invocation_inspect_callback(GuestLoader);
        ensure!(
            svm.send_transaction(tx.clone()) == reference,
            "capture changed transaction metadata"
        );
        let captured = INPUTS.take();
        if tracing {
            ensure!(inputs == captured, "capture changed with register tracing");
        } else {
            inputs = captured;
        }
    }
    fs::create_dir_all(&args.elf_dir)?;
    for frame in &inputs {
        let program = frame["input"]["program_id"]
            .as_str()
            .expect("captured program ID");
        let elf = baseline
            .accounts_db()
            .try_program_elf_bytes(&program.parse()?)?;
        fs::write(args.elf_dir.join(format!("{program}.so")), elf)?;
    }
    let (meta, error) = match reference {
        Ok(meta) => (meta, None),
        Err(failed) => (failed.meta, Some(failed.err)),
    };
    let capture = json!({
        "frames": inputs, "pcs": TRACE.take(), "logs": meta.logs, "transaction_cu": meta.compute_units_consumed,
        "error": error, "signature": meta.signature.to_string(),
    });
    serde_json::to_writer(std::io::stdout().lock(), &capture)?;
    Ok(())
}

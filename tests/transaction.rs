use std::path::Path;

use anyhow::Result;
use svm_profiler::{fixture::Fixture, runner};

#[test]
fn associated_account_creation_and_rollback_use_the_same_meter_as_the_reference() -> Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut fixture = Fixture::load(&dir.join("create-ata.json"))?;
    let run = runner::run(&fixture, &dir)?;
    assert_eq!(run.error, None, "fixture failed: {:?}", run.metadata.logs);
    assert!(
        run.frames
            .iter()
            .any(|frame| frame.depth > 1 && !frame.pcs.is_empty())
    );
    let created = run
        .account_changes
        .iter()
        .find(|change| change.before.is_none())
        .expect("fixture creates the associated token account");
    assert_eq!(
        created
            .after
            .as_ref()
            .expect("created account exists")
            .data_len,
        165
    );
    let totals = run
        .meter
        .invocations
        .iter()
        .filter(|charge| charge.parent_index.is_none())
        .map(|charge| charge.inclusive_cu)
        .sum::<u64>();
    assert_eq!(totals, run.metadata.compute_units_consumed);
    assert!(run.meter.syscalls.iter().any(|syscall| {
        !syscall.child_frames.is_empty()
            && syscall
                .exclusive_cu
                .is_some_and(|own| own < syscall.inclusive_cu)
    }));

    // Invalid UTF-8 in the second instruction rolls back the first one's CPIs.
    fixture.instructions[1].data = "/w==".into();
    let rolled_back = runner::run(&fixture, &dir)?;
    assert!(rolled_back.error.is_some());
    assert_ne!(run.input_sha256, rolled_back.input_sha256);
    assert!(
        rolled_back
            .account_changes
            .iter()
            .all(|change| change.before.is_some())
    );
    assert_eq!(rolled_back.metadata.fee, run.metadata.fee);
    Ok(())
}

#[test]
fn failed_cpi_keeps_its_caller_and_its_own_heap_charge_separate() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use svm_profiler::{fixture::FixtureInstruction, flame, profile};

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut fixture = Fixture::load(&dir.join("create-ata.json"))?;
    fixture.name = "CPI;heap%\n".into();
    fixture.accounts[0].lamports = 900_000;
    fixture.instructions.insert(
        0,
        FixtureInstruction {
            program_id: solana_sdk_ids::compute_budget::ID,
            accounts: Vec::new(),
            data: STANDARD.encode([1, 0, 0, 1, 0]),
        },
    );
    let report = profile::profile(&fixture, &dir)?;
    assert_eq!(report.outcome.failed_instruction, Some(1));
    let ata = &report.frames[1];
    let native = report.frames.last().expect("System Program was invoked");
    assert_eq!(
        native.program,
        solana_sdk_ids::system_program::ID.to_string()
    );
    assert_eq!(report.outcome.failure_path, [ata.index, native.index]);
    let terminal = ata
        .failure
        .as_ref()
        .and_then(|f| f.terminal_syscall)
        .expect("failed CPI");
    let call = &ata.syscalls[terminal].charge;
    assert_eq!(call.child_frames, [native.index]);
    assert!(call.error.is_some());
    assert_eq!(ata.heap_cu, Some(8));
    assert_eq!(native.heap_cu, None);
    assert_eq!(report.unattributed_cu, 0);

    let graph = flame::graph(&report)?;
    let folded = graph.folded();
    let mut sum = 0;
    let mut native_cost = 0;
    let mut heap_cost = 0;
    for row in folded.lines() {
        let (path, cu) = row.rsplit_once(' ').unwrap();
        let cu: u64 = cu.parse()?;
        assert!(cu > 0);
        assert!(path.starts_with("Transaction · CPI%3Bheap%25%0A;"));
        let stack: Vec<_> = path.split(';').collect();
        if let Some(depth) = stack
            .iter()
            .position(|&s| s == format!("[{}] System", native.index))
        {
            assert!(stack[depth - 1].starts_with("syscall sol_invoke_signed_"));
            assert!(stack[depth - 2].starts_with("guest "));
            native_cost += cu;
        }
        if stack.last() == Some(&"VM heap") {
            heap_cost += cu;
        }
        sum += cu;
    }
    assert_eq!(Some(native_cost), native.inclusive_cu);
    assert_eq!(
        heap_cost,
        report
            .frames
            .iter()
            .filter_map(|frame| frame.heap_cu)
            .sum::<u64>()
    );
    assert_eq!(sum, report.transaction_cu);
    assert_eq!(graph.inclusive_cu, sum);
    Ok(())
}

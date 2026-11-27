use std::path::Path;

use anyhow::Result;
use svm_profiler::{fixture::Fixture, runner};

#[test]
fn associated_account_creation_and_rollback_use_the_same_meter_as_the_reference() -> Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures");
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

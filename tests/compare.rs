use std::{fs, process::Command};

use anyhow::Result;
use litesvm::LiteSVM;
use serde_json::Value;
use svm_profiler::fixture::{Fixture, Program};

#[test]
fn compare_accepts_an_identical_build_and_rejects_a_changed_outcome() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sample = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/create-ata.json");
    let mut fixture = Fixture::load(sample.as_ref())?;
    let memo = fixture.instructions[1].program_id;
    let token = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA".parse()?;
    let vm = LiteSVM::new_debuggable(false);
    let memo_elf = dir.path().join("memo.so");
    let candidate = dir.path().join("candidate.so");
    fs::write(&memo_elf, vm.accounts_db().try_program_elf_bytes(&memo)?)?;
    fs::write(&candidate, vm.accounts_db().try_program_elf_bytes(&token)?)?;
    fixture.programs.push(Program {
        id: memo,
        elf: memo_elf.clone(),
        symbols: None,
        loader: None,
    });
    let fixture_path = dir.path().join("fixture.json");
    fs::write(&fixture_path, serde_json::to_vec(&fixture)?)?;
    for (elf, expected_exit) in [(memo_elf, 0), (candidate, 2)] {
        let output = Command::new(env!("CARGO_BIN_EXE_svm-profiler"))
            .arg("compare")
            .arg(&fixture_path)
            .args([
                "--candidate",
                &format!("{memo}={}", elf.display()),
                "--format",
                "json",
                "--max-increase",
                "0",
            ])
            .output()?;
        assert_eq!(
            output.status.code(),
            Some(expected_exit),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout)?;
        let rows = report["fixtures"].as_array().expect("fixture comparisons");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["changes"]
                .as_array()
                .expect("change list")
                .is_empty(),
            expected_exit == 0
        );
        if expected_exit == 0 {
            assert_eq!(rows[0]["delta_cu"], 0);
        }
    }
    Ok(())
}

#[test]
fn profile_combines_artifacts_and_force_protects_input_fixture() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sample = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/create-ata.json");
    let fixture_path = dir.path().join("input.json");
    fs::copy(sample, &fixture_path)?;
    let html = dir.path().join("report.html");
    let svg = dir.path().join("flame.svg");
    let folded = dir.path().join("stacks.folded");

    let run = |extra: &[&str]| -> Result<std::process::Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_svm-profiler"))
            .arg("profile")
            .arg(&fixture_path)
            .args(["--html", html.to_str().unwrap()])
            .args(["--flamegraph", svg.to_str().unwrap()])
            .args(["--folded", folded.to_str().unwrap()])
            .args(extra)
            .output()?)
    };

    let first = run(&[])?;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        fs::read_to_string(&html)?.contains("<!doctype html>")
            || fs::read_to_string(&html)?.contains("<html")
    );
    assert!(fs::read_to_string(&svg)?.contains("<svg "));
    assert!(!fs::read_to_string(&folded)?.is_empty());

    // Without --force, overwriting existing outputs is rejected.
    assert!(!run(&[])?.status.success());

    // With --force, existing output artifacts can be refreshed.
    let second = run(&["--force"])?;
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );

    // Even with --force, overwriting the input fixture itself is refused.
    let overwrite_input = Command::new(env!("CARGO_BIN_EXE_svm-profiler"))
        .arg("profile")
        .arg(&fixture_path)
        .args(["--force", "-o", fixture_path.to_str().unwrap()])
        .output()?;
    assert!(!overwrite_input.status.success());
    assert!(
        String::from_utf8_lossy(&overwrite_input.stderr)
            .contains("refusing to overwrite input file")
    );
    Ok(())
}

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use anyhow::{Context, Result, ensure};
use litesvm::LiteSVM;
use serde_json::{Value, json};

const CAPTURE: &str = include_str!("../fixtures/create-ata.json");

fn profile(cwd: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_svm-profiler"))
        .current_dir(cwd)
        .args(["profile", "--format", "json"])
        .args(args)
        .output()?)
}

fn checked_report(output: Output) -> Result<Value> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn crate_at(path: &Path) -> Result<()> {
    fs::create_dir_all(path.join("src"))?;
    fs::write(path.join("src/lib.rs"), "")?;
    fs::write(
        path.join("Cargo.toml"),
        "[package]\nname='program'\nversion='0.1.0'\nedition='2024'\n",
    )?;
    Ok(())
}

#[test]
fn an_anchor_members_source_directory_replays_the_workspace_default() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let member = root.join("programs/swap");
    crate_at(&member)?;
    fs::write(root.join("Anchor.toml"), "[programs.localnet]\n")?;
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=['programs/swap']\nresolver='3'\n",
    )?;
    let cases = root.join("scenarios");
    fs::create_dir(&cases)?;
    let member_cases = member.join("tests/fixtures");
    fs::create_dir_all(&member_cases)?;
    fs::write(member_cases.join("local.json"), CAPTURE)?;
    let mut capture: Value = serde_json::from_str(CAPTURE)?;
    capture["name"] = "workspace default".into();
    let memo = capture["instructions"][1]["program_id"]
        .as_str()
        .context("expected memo program")?;
    let vm = LiteSVM::new();
    fs::write(
        cases.join("memo.so"),
        vm.accounts_db().try_program_elf_bytes(&memo.parse()?)?,
    )?;
    capture["programs"] = json!([{ "id": memo, "elf": "memo.so" }]);
    fs::write(cases.join("swap.json"), serde_json::to_vec(&capture)?)?;

    let explicit = checked_report(profile(root, &["--set-default", "scenarios/swap.json"])?)?;
    let config_path = root.join("svm-profiler.json");
    let config: Value = serde_json::from_slice(&fs::read(&config_path)?)?;
    let saved_path = Path::new(
        config["fixture"]
            .as_str()
            .context("expected fixture setting")?,
    );
    assert!(saved_path.is_relative());
    assert_eq!(
        checked_report(profile(&member.join("src"), &[])?)?,
        explicit
    );

    capture["programs"][0]["elf"] = "missing.so".into();
    fs::write(cases.join("broken.json"), serde_json::to_vec(&capture)?)?;
    assert!(
        !profile(root, &["--set-default", "scenarios/broken.json"])?
            .status
            .success()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(config_path)?)?,
        config
    );
    Ok(())
}

#[test]
fn a_pinocchio_crate_resolves_local_captures_and_rejects_ambiguity() -> Result<()> {
    let temp = tempfile::tempdir()?;
    fs::write(temp.path().join("svm-profiler.fixture.json"), CAPTURE)?;
    let root = temp.path().join("pinocchio-program");
    crate_at(&root)?;
    fs::create_dir(root.join(".git"))?;
    let src = root.join("src");
    assert!(!profile(&src, &[])?.status.success());

    let cases = root.join("tests/fixtures");
    fs::create_dir_all(&cases)?;
    fs::write(
        cases.join("mint.json"),
        r#"{"owner":"token","lamports":1000}"#,
    )?;
    fs::write(cases.join("first.json"), CAPTURE)?;
    let first = checked_report(profile(&src, &[])?)?;
    assert_eq!(first["name"], "create associated token account");
    let mut second: Value = serde_json::from_str(CAPTURE)?;
    second["name"] = "second case".into();
    fs::write(cases.join("second.json"), serde_json::to_vec(&second)?)?;
    let ambiguous = profile(&src, &[])?;
    assert!(!ambiguous.status.success());
    let error = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(
        error.contains("first.json") && error.contains("second.json"),
        "{error}"
    );

    fs::write(
        root.join("svm-profiler.fixture.json"),
        serde_json::to_vec(&second)?,
    )?;
    assert_eq!(checked_report(profile(&src, &[])?)?["name"], "second case");
    fs::write(
        root.join("svm-profiler.json"),
        r#"{"fixture":"missing.json"}"#,
    )?;
    assert!(!profile(&src, &[])?.status.success());
    let override_report = checked_report(profile(&src, &["../tests/fixtures/first.json"])?)?;
    assert_eq!(override_report, first);
    let unrelated = r#"{"workspace":"existing settings"}"#;
    fs::write(root.join("svm-profiler.json"), unrelated)?;
    assert!(
        !profile(&root, &["--set-default", "tests/fixtures/first.json"])?
            .status
            .success()
    );
    assert_eq!(
        fs::read_to_string(root.join("svm-profiler.json"))?,
        unrelated
    );
    Ok(())
}

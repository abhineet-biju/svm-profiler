use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use svm_profiler::fixture::Fixture;

const SETTINGS: &str = "svm-profiler.json";
const DEFAULT: &str = "svm-profiler.fixture.json";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    fixture: PathBuf,
}

fn settings(path: &Path) -> Result<Settings> {
    ensure!(
        path.is_file(),
        "settings must be a regular file: {}",
        path.display()
    );
    let data = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let config: Settings = serde_json::from_slice(&data)
        .with_context(|| format!("invalid project settings {}", path.display()))?;
    ensure!(
        !config.fixture.as_os_str().is_empty(),
        "empty fixture path in {}",
        path.display()
    );
    Ok(config)
}

fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn local_root(cwd: &Path) -> Result<&Path> {
    for dir in cwd.ancestors() {
        if dir.join("Cargo.toml").is_file()
            || dir.join("Anchor.toml").is_file()
            || present(&dir.join(SETTINGS))?
            || present(&dir.join(DEFAULT))?
            || present(&dir.join(".git"))?
        {
            return Ok(dir);
        }
    }
    Ok(cwd)
}

fn workspace_root(member: &Path) -> Result<Option<PathBuf>> {
    if !member.join("Cargo.toml").is_file()
        || member.join("Anchor.toml").is_file()
        || present(&member.join(".git"))?
    {
        return Ok(None);
    }
    let mut manifests = Vec::new();
    for parent in member.ancestors().skip(1) {
        if parent.join("Anchor.toml").is_file() && member.starts_with(parent.join("programs")) {
            return Ok(Some(parent.to_owned()));
        }
        if parent.join("Cargo.toml").is_file() {
            manifests.push(parent.join("Cargo.toml"));
        }
        if present(&parent.join(".git"))? {
            break;
        }
    }
    if !manifests.is_empty() {
        // Cargo knows which packages belong to a workspace, including its exclusions.
        if let Ok(output) = Command::new("cargo")
            .current_dir(member)
            .args(["locate-project", "--workspace", "--message-format", "plain"])
            .output()
            && output.status.success()
            && let Ok(stdout) = std::str::from_utf8(&output.stdout)
        {
            let workspace = Path::new(stdout.trim_end());
            if manifests.iter().any(|manifest| manifest == workspace) {
                return Ok(workspace.parent().map(Path::to_owned));
            }
        }
    }
    Ok(None)
}

fn named_fixture(root: &Path) -> Result<Option<PathBuf>> {
    let config = root.join(SETTINGS);
    if present(&config)? {
        let path = root.join(settings(&config)?.fixture);
        ensure!(
            path.is_file(),
            "{} selects a missing or non-file fixture: {}",
            config.display(),
            path.display()
        );
        return Ok(Some(path));
    }
    let conventional = root.join(DEFAULT);
    if present(&conventional)? {
        ensure!(
            conventional.is_file(),
            "default fixture must be a regular file: {}",
            conventional.display()
        );
        return Ok(Some(conventional));
    }
    Ok(None)
}

fn candidates(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for subdir in ["fixtures", "tests/fixtures"] {
        let dir = root.join(subdir);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("read {}", dir.display())),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && path.is_file()
                && Fixture::load(&path).is_ok()
            {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

pub(super) fn resolve(cwd: &Path) -> Result<PathBuf> {
    let root = local_root(cwd)?;
    if let Some(path) = named_fixture(root)? {
        return Ok(path);
    }
    let workspace = workspace_root(root)?;
    if let Some(parent) = &workspace
        && let Some(path) = named_fixture(parent)?
    {
        return Ok(path);
    }
    for root in std::iter::once(root).chain(workspace.as_deref()) {
        let found = candidates(root)?;
        match found.as_slice() {
            [] => {}
            [one] => return Ok(one.clone()),
            _ => {
                let paths = found
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n  ");
                bail!(
                    "multiple profiler fixtures in {}:\n  {paths}\nSelect one with `svm-profiler profile --set-default <fixture>`.",
                    root.display()
                );
            }
        }
    }
    bail!(
        "no profiler fixture found for {}. Capture a transaction and save it as {}, or select an existing fixture with `svm-profiler profile --set-default <fixture>`.",
        root.display(),
        root.join(DEFAULT).display()
    );
}

pub(super) fn set_default(cwd: &Path, fixture: &Path) -> Result<PathBuf> {
    let root = local_root(cwd)?;
    let mut path = std::path::absolute(cwd.join(fixture))?;
    if path.components().any(|c| c == Component::ParentDir) {
        // Keep the fixture symlink's filename so relative ELF paths use the same directory.
        let parent = path.parent().context("fixture has no parent directory")?;
        path = fs::canonicalize(parent)?.join(path.file_name().context("fixture has no filename")?);
    }
    let config = root.join(SETTINGS);
    let exists = present(&config)?;
    if exists {
        ensure!(
            config.symlink_metadata()?.file_type().is_file(),
            "settings must be a regular file: {}",
            config.display()
        );
        settings(&config)?;
    }
    let fixture = path.strip_prefix(root).unwrap_or(&path).to_owned();
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer_pretty(file.as_file_mut(), &Settings { fixture })?;
    file.write_all(b"\n")?;
    if exists {
        file.persist(&config)
    } else {
        file.persist_noclobber(&config)
    }
    .with_context(|| format!("save {}", config.display()))?;
    Ok(config)
}

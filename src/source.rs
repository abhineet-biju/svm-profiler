//! Optional excerpts from a user-selected Rust working tree.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::{profile::Profile, symbols::SourceFrame};

const MAX_FILE: usize = 2 * 1024 * 1024;
const MAX_READ: usize = 16 * 1024 * 1024;
const MAX_OUTPUT: usize = 256 * 1024;
const CONTEXT_LINES: u32 = 2;

#[derive(Debug, Default, Serialize)]
pub struct SourceExcerpts {
    /// Keys are the file paths in the executable's source locations.
    pub files: BTreeMap<String, ExcerptFile>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct ExcerptFile {
    pub relative_path: String,
    pub lines: BTreeMap<u32, String>,
}

/// Read referenced lines and their neighbors from Rust files beneath `root`.
/// Excerpts reflect the working tree at capture time and do not verify its contents.
pub fn excerpts(profile: &Profile, root: &Path) -> Result<SourceExcerpts> {
    let refs = profile.frames.iter().flat_map(|frame| {
        frame
            .sites
            .iter()
            .flat_map(|site| &site.source)
            .chain(frame.stacks.iter().flat_map(|caller| &caller.source))
    });
    read_locations(refs, root)
}

fn read_locations<'a>(
    locations: impl Iterator<Item = &'a SourceFrame>,
    root: &Path,
) -> Result<SourceExcerpts> {
    let supplied = std::path::absolute(root)?;
    let root = supplied
        .canonicalize()
        .with_context(|| format!("open source root {}", supplied.display()))?;
    ensure!(
        root.is_dir(),
        "source root must be a directory: {}",
        root.display()
    );
    let mut wanted = BTreeMap::<&str, BTreeSet<u32>>::new();
    for location in locations {
        if let (Some(path), Some(line)) = (location.file.as_deref(), location.line)
            && line != 0
            && Path::new(path).extension() == Some(OsStr::new("rs"))
        {
            wanted.entry(path).or_default().insert(line);
        }
    }
    let mut output = SourceExcerpts::default();
    let mut remaining_read = MAX_READ;
    let mut remaining_output = MAX_OUTPUT;
    for (recorded, requested) in wanted {
        let path = Path::new(recorded);
        // Avoid even looking up external absolute paths embedded in a binary.
        let path = if path.is_absolute() {
            let Some(relative) = path
                .strip_prefix(&root)
                .ok()
                .or_else(|| path.strip_prefix(&supplied).ok())
            else {
                continue;
            };
            relative
        } else {
            path
        };
        let Some((file, relative)) = open_rust_file(&root, path) else {
            continue;
        };
        let allowance = remaining_read.min(MAX_FILE);
        if file.metadata()?.len() > allowance as u64 {
            output.truncated = true;
            continue;
        }
        let mut bytes = Vec::new();
        file.take(allowance as u64 + 1).read_to_end(&mut bytes)?;
        remaining_read = remaining_read.saturating_sub(bytes.len());
        if bytes.len() > allowance {
            output.truncated = true;
            continue;
        }
        let Ok(content) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let mut lines = BTreeMap::new();
        let relative = relative.to_string_lossy();
        for (index, text) in content.lines().enumerate() {
            let number = index as u32 + 1;
            if requested
                .range(number.saturating_sub(CONTEXT_LINES)..=number.saturating_add(CONTEXT_LINES))
                .next()
                .is_none()
            {
                continue;
            }
            // Include map keys in the allowance so empty source lines also have a cost.
            let size = text.len()
                + 16
                + if lines.is_empty() {
                    recorded.len() + relative.len() + 32
                } else {
                    0
                };
            if size > remaining_output {
                output.truncated = true;
                continue;
            }
            remaining_output -= size;
            lines.insert(number, text.to_owned());
        }
        if !lines.is_empty() {
            output.files.insert(
                recorded.to_owned(),
                ExcerptFile {
                    relative_path: relative.into_owned(),
                    lines,
                },
            );
        }
    }
    Ok(output)
}

fn open_rust_file(root: &Path, path: &Path) -> Option<(File, PathBuf)> {
    let canonical = fs::canonicalize(root.join(path)).ok()?;
    let relative = canonical.strip_prefix(root).ok()?.to_owned();
    if relative.extension()? != "rs" || !canonical.is_file() {
        return None;
    }
    let file = File::open(&canonical).ok()?;
    // Check the opened descriptor before reading so a concurrent symlink swap
    // cannot redirect an otherwise valid Linux source path.
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let opened = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
        if opened != canonical {
            return None;
        }
    }
    file.metadata().ok()?.is_file().then_some((file, relative))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_only_referenced_rust_context_inside_root() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        fs::write(
            root.join("handler.rs"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        )?;
        let outside = temp.path().join("external.rs");
        fs::write(&outside, "one\ntwo\nthree\nexternal contents\nfive\n")?;
        fs::write(
            root.join("notes.txt"),
            "one\ntwo\nthree\nnotes contents\nfive\n",
        )?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("linked.rs"))?;
        let paths = [
            "handler.rs",
            "notes.txt",
            "linked.rs",
            "../external.rs",
            outside.to_str().unwrap(),
        ];
        let refs: Vec<_> = paths
            .iter()
            .map(|path| SourceFrame {
                function: None,
                file: Some(path.to_string()),
                line: Some(4),
                column: None,
                phase: None,
            })
            .collect();
        let display = read_locations(refs.iter(), &root)?;
        assert_eq!(display.files.len(), 1);
        let lines = &display.files["handler.rs"].lines;
        assert_eq!(lines.keys().copied().collect::<Vec<_>>(), [2, 3, 4, 5, 6]);
        assert_eq!(lines[&4], "four");
        assert!(!display.truncated);
        Ok(())
    }
}

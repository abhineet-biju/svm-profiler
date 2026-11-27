use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    str::FromStr,
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use solana_address::Address;
use svm_profiler::{
    diff,
    fixture::Fixture,
    profile::{self, Profile},
};

#[derive(Parser)]
#[command(
    version,
    about = "Measure where a Solana transaction spends its compute units"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Execute a frozen transaction and report its reconciled compute costs.
    Profile {
        fixture: PathBuf,
        #[command(flatten)]
        artifacts: Artifacts,
        #[command(flatten)]
        output: Output,
    },
    /// Compare two program builds on one or more identical transaction fixtures.
    Compare {
        #[arg(required = true)]
        fixtures: Vec<PathBuf>,
        #[command(flatten)]
        artifacts: Artifacts,
        /// Candidate executable. Repeat for coordinated upgrades.
        #[arg(long, value_name = "PROGRAM=ELF", required = true)]
        candidate: Vec<Mapping>,
        #[arg(long, value_name = "PROGRAM=ELF")]
        candidate_symbols: Vec<Mapping>,
        /// Fail if any candidate increases compute by more than this amount.
        #[arg(long)]
        max_increase: Option<u64>,
        /// Report changed transaction outcomes without failing the comparison.
        #[arg(long)]
        allow_behavior_change: bool,
        #[command(flatten)]
        output: Output,
    },
}

#[derive(Args, Default)]
struct Artifacts {
    /// Override a fixture program's executable.
    #[arg(long, value_name = "PROGRAM=ELF")]
    program: Vec<Mapping>,
    /// Read symbols from a matching unstripped executable or linked debug file.
    #[arg(long, value_name = "PROGRAM=ELF")]
    symbols: Vec<Mapping>,
}

#[derive(Args)]
struct Output {
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// Maximum number of hot spots in text output.
    #[arg(long, default_value_t = 10)]
    top: usize,
    /// Save the report to this file. The default is stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(Copy, Clone, ValueEnum)]
enum Format {
    Text,
    Json,
}

#[derive(Clone)]
struct Mapping {
    id: Address,
    path: PathBuf,
}

impl FromStr for Mapping {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        let (id, path) = value.split_once('=').context("expected PROGRAM=PATH")?;
        ensure!(!path.is_empty(), "empty artifact path");
        Ok(Self {
            id: id.parse().context("invalid program address")?,
            path: std::path::absolute(path)?,
        })
    }
}

fn apply(
    fixture: &mut Fixture,
    programs: &[Mapping],
    symbols: &[Mapping],
    used: &mut BTreeSet<Address>,
) -> Result<()> {
    for (list, is_symbol) in [(programs, false), (symbols, true)] {
        let mut unique = BTreeSet::new();
        for mapping in list {
            ensure!(
                unique.insert(mapping.id),
                "duplicate override for {}",
                mapping.id
            );
            if let Some(program) = fixture.programs.iter_mut().find(|p| p.id == mapping.id) {
                if is_symbol {
                    program.symbols = Some(mapping.path.clone());
                } else {
                    program.elf.clone_from(&mapping.path);
                    program.symbols = None;
                }
                used.insert(mapping.id);
            }
        }
    }
    Ok(())
}

fn used_all(used: &BTreeSet<Address>, values: impl Iterator<Item = Address>) -> Result<()> {
    for id in values {
        ensure!(used.contains(&id), "no fixture declares program {id}");
    }
    Ok(())
}

fn main() -> ExitCode {
    match execute(Cli::parse().command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("svm-profiler: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn execute(command: Command) -> Result<ExitCode> {
    match command {
        Command::Profile {
            fixture: path,
            artifacts,
            output,
        } => {
            let mut fixture = Fixture::load(&path)?;
            let mut used = BTreeSet::new();
            apply(
                &mut fixture,
                &artifacts.program,
                &artifacts.symbols,
                &mut used,
            )?;
            used_all(
                &used,
                artifacts
                    .program
                    .iter()
                    .chain(&artifacts.symbols)
                    .map(|m| m.id),
            )?;
            let p = profile::profile(&fixture, directory(&path))?;
            output.write(&p, || display(&p, output.top))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Compare {
            fixtures,
            artifacts,
            candidate,
            candidate_symbols,
            max_increase,
            allow_behavior_change,
            output,
        } => {
            for mapping in &candidate_symbols {
                ensure!(
                    candidate.iter().any(|c| c.id == mapping.id),
                    "candidate symbol override needs a candidate ELF for {}",
                    mapping.id
                );
            }
            let mut comparisons = Vec::new();
            let mut used_base = BTreeSet::new();
            let mut used_candidate = BTreeSet::new();
            let mut failed = false;
            for path in fixtures {
                let mut f = Fixture::load(&path)?;
                apply(
                    &mut f,
                    &artifacts.program,
                    &artifacts.symbols,
                    &mut used_base,
                )?;
                let base = profile::profile(&f, directory(&path))?;
                ensure!(
                    candidate
                        .iter()
                        .any(|c| f.programs.iter().any(|p| p.id == c.id)),
                    "{} declares no candidate program",
                    path.display()
                );
                apply(&mut f, &candidate, &candidate_symbols, &mut used_candidate)?;
                let next = profile::profile(&f, directory(&path))?;
                let row = diff::compare(&base, &next)?;
                failed |= (!allow_behavior_change && !row.changes.is_empty())
                    || max_increase.is_some_and(|limit| row.delta_cu > i128::from(limit));
                comparisons.push(row);
            }
            used_all(
                &used_base,
                artifacts
                    .program
                    .iter()
                    .chain(&artifacts.symbols)
                    .map(|m| m.id),
            )?;
            used_all(&used_candidate, candidate.iter().map(|m| m.id))?;
            output.write(&comparisons, || display_diff(&comparisons, output.top))?;
            Ok(if failed {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}

fn directory(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("."))
}

impl Output {
    fn write(
        &self,
        value: &impl serde::Serialize,
        text: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        let bytes = match self.format {
            Format::Text => text()?.into_bytes(),
            Format::Json => {
                let mut result = serde_json::to_vec_pretty(value)?;
                result.push(b'\n');
                result
            }
        };
        if let Some(path) = &self.output {
            fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
        } else {
            io::stdout()
                .lock()
                .write_all(&bytes)
                .context("write report")
        }
    }
}

fn display(p: &Profile, top: usize) -> Result<String> {
    let mut out = String::new();
    writeln!(
        out,
        "{}   {} CU   {}",
        p.name,
        p.transaction_cu,
        p.outcome.error.as_deref().unwrap_or("success")
    )?;
    writeln!(
        out,
        "{}   slot {}   stock execution matched\n",
        p.runtime, p.slot
    )?;
    writeln!(
        out,
        "{:>8} {:>8} {:>8} {:>8} {:>8}  Invocation",
        "Total", "Self", "Guest", "Syscall", "Runtime"
    )?;
    fn show(out: &mut String, p: &Profile, parent: Option<usize>) -> Result<()> {
        for f in p.frames.iter().filter(|f| f.parent == parent) {
            let unit = |v: Option<u64>| v.map_or_else(|| "?".into(), |v| v.to_string());
            writeln!(
                out,
                "{:>8} {:>8} {:>8} {:>8} {:>8}  {}[{}] {}",
                unit(f.inclusive_cu),
                unit(f.exclusive_cu),
                f.guest_cu,
                f.syscall_cu,
                unit(f.runtime_cu),
                "  ".repeat(f.depth.saturating_sub(1)),
                f.index,
                f.program
            )?;
            show(out, p, Some(f.index))?;
        }
        Ok(())
    }
    show(&mut out, p, None)?;
    if p.unattributed_cu > 0 {
        writeln!(out, "{} CU outside observed frames", p.unattributed_cu)?;
    }
    if top > 0 {
        let mut sites = Vec::new();
        for f in &p.frames {
            let mut locations = BTreeMap::new();
            for site in &f.sites {
                for pc in site.pc_hits.keys() {
                    locations.insert((Some(site.stack), *pc), site);
                }
            }
            let mut calls = BTreeMap::new();
            for c in &f.syscalls {
                if let Some(cu) = c.charge.exclusive_cu {
                    let e = calls
                        .entry((&c.charge.name, c.charge.pc, c.stack))
                        .or_insert((0u64, 0u64));
                    e.0 += cu;
                    e.1 += 1;
                }
            }
            for ((name, pc, stack), (cu, n)) in calls {
                let loc = pc
                    .and_then(|pc| locations.get(&(stack, pc)))
                    .map(|s| location(s))
                    .filter(|s| !s.is_empty());
                let suffix = loc
                    .or_else(|| pc.map(|pc| format!("pc {pc}")))
                    .unwrap_or_default();
                sites.push((cu, format!("[{}] {name} ×{n}  {suffix}", f.index)));
            }
            for s in &f.sites {
                let suffix = location(s);
                sites.push((
                    s.guest_cu,
                    format!(
                        "[{}] {}  {suffix}",
                        f.index,
                        s.source
                            .first()
                            .and_then(|s| s.function.as_deref())
                            .unwrap_or("unresolved guest instructions")
                    ),
                ));
            }
        }
        sites.sort_by_key(|s| std::cmp::Reverse(s.0));
        if !sites.is_empty() {
            writeln!(out, "\nHot spots (exclusive CU)")?;
            for (cu, label) in sites.into_iter().take(top) {
                writeln!(out, "{cu:>8}  {label}")?;
            }
        }
    }
    writeln!(out, "\n{} changed accounts", p.outcome.accounts.len())?;
    Ok(out)
}

fn location(site: &profile::Site) -> String {
    site.source
        .iter()
        .find_map(|f| Some(format!("{}:{}", f.file.as_ref()?, f.line?)))
        .unwrap_or_default()
}

fn display_diff(rows: &[diff::Comparison], top: usize) -> Result<String> {
    let mut out = String::new();
    for r in rows {
        writeln!(
            out,
            "{}   {} → {} CU ({:+})",
            r.scenario, r.before_cu, r.after_cu, r.delta_cu
        )?;
        if r.changes.is_empty() {
            writeln!(out, "  Same observed outcome and account changes")?;
        }
        for change in &r.changes {
            writeln!(out, "  {change}")?;
        }
        for c in r.cost_changes.iter().take(top) {
            writeln!(
                out,
                "  {:+8} CU  {}  {}  ({} → {} events)",
                c.delta_cu, c.program, c.operation, c.before_events, c.after_events
            )?;
        }
    }
    if rows.len() > 1 {
        let mut sorted: Vec<_> = rows.iter().collect();
        sorted.sort_by_key(|r| r.delta_cu);
        if let Some(worst) = sorted.last() {
            writeln!(
                out,
                "{} fixtures, median delta {:+} CU (nearest rank), largest increase {:+} CU on {}",
                rows.len(),
                sorted[(rows.len() - 1) / 2].delta_cu,
                worst.delta_cu,
                worst.scenario
            )?;
        }
    }
    Ok(out)
}

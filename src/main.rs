use std::{
    collections::BTreeSet,
    fs,
    io::{self, IsTerminal as _, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    str::FromStr,
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use solana_address::Address;
use svm_profiler::{archive, diff, fixture::Fixture, profile, runner};

mod project;
mod terminal;
mod text;
use text::{display, display_diff};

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
        /// Transaction fixture. Omit to use the project's default.
        fixture: Option<PathBuf>,
        /// Save the supplied fixture as the project default after profiling it.
        #[arg(long, requires = "fixture")]
        set_default: bool,
        /// Explore the CPI tree, functions, syscalls and logs in a terminal.
        #[arg(long, conflicts_with_all = ["html", "frame", "logs", "output", "format", "top"])]
        tui: bool,
        /// Show details and hot spots for one recorded invocation ID.
        #[arg(long, value_name = "ID", conflicts_with = "html")]
        frame: Option<usize>,
        /// Include the full transaction log in the text report.
        #[arg(long, conflicts_with = "html")]
        logs: bool,
        /// Write an interactive, self-contained HTML report.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["output","format","top"])]
        html: Option<PathBuf>,
        /// Write a zoomable SVG flame graph weighted by measured compute units.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["html", "folded", "tui", "frame", "logs", "output", "format", "top"])]
        flamegraph: Option<PathBuf>,
        /// Export charged CU as folded call stacks for external flame graph viewers.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["html", "tui", "frame", "logs", "output", "format", "top"])]
        folded: Option<PathBuf>,
        /// Include working-tree Rust excerpts from this directory.
        #[arg(long, value_name = "DIR")]
        source_root: Option<PathBuf>,
        #[command(flatten)]
        artifacts: Artifacts,
        #[command(flatten)]
        output: Output,
    },
    /// Turn saved Helius account reads and a landed RPC receipt into an offline fixture.
    ImportArchive {
        capture: PathBuf,
        receipt: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Compare a signed wire fixture against the fields recorded by getTransaction.
    VerifyReceipt { fixture: PathBuf, receipt: PathBuf },
    /// Export committed message accounts from an execution that matches a landed receipt.
    ExportPostAccounts {
        fixture: PathBuf,
        receipt: PathBuf,
        #[arg(required = true)]
        addresses: Vec<Address>,
        #[arg(short, long)]
        output: Option<PathBuf>,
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
    let mut unique = BTreeSet::new();
    for mapping in programs {
        ensure!(
            unique.insert(mapping.id),
            "duplicate ELF override for {}",
            mapping.id
        );
        if let Some(program) = fixture.programs.iter_mut().find(|p| p.id == mapping.id) {
            program.elf.clone_from(&mapping.path);
            program.symbols = None;
        } else if fixture.has_embedded_program(&mapping.id) {
            fixture.replace_embedded_program(&mapping.id, &read(&mapping.path)?)?;
        } else {
            continue;
        }
        fixture.symbol_files.remove(&mapping.id.to_string());
        used.insert(mapping.id);
    }
    unique.clear();
    for mapping in symbols {
        ensure!(
            unique.insert(mapping.id),
            "duplicate symbol override for {}",
            mapping.id
        );
        if let Some(program) = fixture.programs.iter_mut().find(|p| p.id == mapping.id) {
            program.symbols = Some(mapping.path.clone());
        } else if fixture.has_embedded_program(&mapping.id) {
            fixture
                .symbol_files
                .insert(mapping.id.to_string(), mapping.path.clone());
        } else {
            continue;
        }
        used.insert(mapping.id);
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
            fixture: supplied,
            set_default,
            html,
            flamegraph,
            folded,
            tui,
            frame,
            logs,
            source_root,
            artifacts,
            output,
        } => {
            ensure!(
                !(matches!(output.format, Format::Json) && (logs || frame.is_some())),
                "--frame and --logs require text output"
            );
            if tui {
                ensure!(
                    io::stdin().is_terminal() && io::stdout().is_terminal(),
                    "--tui requires terminal input and output. Use the default text report in a pipe."
                );
            }
            let path = match supplied {
                Some(path) => path,
                None => {
                    let path = project::resolve(&std::env::current_dir()?)?;
                    eprintln!("Profiling {}", text::safe_line(&path.to_string_lossy()));
                    path
                }
            };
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
            let mut p = profile::profile(&fixture, directory(&path))?;
            if let Some(root) = source_root {
                p.sources = Some(svm_profiler::source::excerpts(&p, &root)?);
            }
            if let Some(path) = html {
                write_output(Some(&path), svm_profiler::view::html(&p)?.as_bytes())?;
            } else if let Some(path) = flamegraph {
                let graph = svm_profiler::flame::graph(&p)?;
                write_output(
                    Some(&path),
                    svm_profiler::flame_svg::render(&graph)?.as_bytes(),
                )?;
            } else if let Some(path) = folded {
                let graph = svm_profiler::flame::graph(&p)?;
                write_output(Some(&path), graph.folded().as_bytes())?;
            } else if tui {
                terminal::explore(&p)?;
            } else {
                output.write(&p, || {
                    let width = if output.output.is_none() && io::stdout().is_terminal() {
                        crossterm::terminal::size().map_or(80, |(cols, _)| usize::from(cols))
                    } else {
                        80
                    };
                    display(&p, output.top, frame, logs, width)
                })?;
            }
            let differs = p
                .node_observation
                .is_some_and(|o| !o.differences.is_empty());
            if set_default && !differs {
                let config = project::set_default(&std::env::current_dir()?, &path)?;
                eprintln!(
                    "Saved default in {}",
                    text::safe_line(&config.to_string_lossy())
                );
            }
            Ok(if differs {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            })
        }
        Command::ImportArchive {
            capture,
            receipt,
            output,
        } => {
            let fixture = archive::import_helius(&read(&capture)?, &read(&receipt)?)?;
            write_output(output.as_deref(), &json_bytes(&fixture)?)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::VerifyReceipt { fixture, receipt } => {
            let f = Fixture::load(&fixture)?;
            let run = runner::run(&f, directory(&fixture))?;
            let result = archive::compare_receipt(&read(&receipt)?, &f, &run)?;
            write_output(None, &json_bytes(&result)?)?;
            Ok(if result.matches {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            })
        }
        Command::ExportPostAccounts {
            fixture,
            receipt,
            addresses,
            output,
        } => {
            let f = Fixture::load(&fixture)?;
            let (run, bank) = runner::run_with_poststate(&f, directory(&fixture))?;
            let check = archive::compare_receipt(&read(&receipt)?, &f, &run)?;
            ensure!(
                check.matches,
                "post-account export requires a matching receipt: {:?}",
                check.fields
            );
            let mut accounts = Vec::new();
            let mut seen = BTreeSet::new();
            for address in addresses {
                ensure!(seen.insert(address), "duplicate post-account {address}");
                let key = address.to_string();
                ensure!(
                    run.balances.iter().any(|b| b.address == key),
                    "{address} is outside the resolved transaction"
                );
                let account = bank.get_account(&address).unwrap_or_default();
                accounts.push(svm_profiler::fixture::FixtureAccount::from_account(
                    address, account,
                ));
            }
            write_output(output.as_deref(), &json_bytes(&accounts)?)?;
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
            let mut exercised = BTreeSet::new();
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
                        .any(|c| f.programs.iter().any(|p| p.id == c.id)
                            || f.has_embedded_program(&c.id)),
                    "{} declares no candidate program",
                    path.display()
                );
                apply(&mut f, &candidate, &candidate_symbols, &mut used_candidate)?;
                let next = profile::profile(&f, directory(&path))?;
                for c in &candidate {
                    let id = c.id.to_string();
                    if base
                        .frames
                        .iter()
                        .chain(&next.frames)
                        .any(|f| f.program == id && f.inclusive_cu.is_some())
                    {
                        exercised.insert(c.id);
                    }
                }
                let mut row = diff::compare(&base, &next)?;
                row.fixture = Some(path);
                failed |= (!allow_behavior_change
                    && (!row.changes.is_empty()
                        || !row.baseline_observation_differences.is_empty()))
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
            for c in &candidate {
                ensure!(
                    exercised.contains(&c.id),
                    "no fixture invoked candidate program {}",
                    c.id
                );
            }
            let suite = diff::Suite::summarize(comparisons)?;
            output.write(&suite, || display_diff(&suite, output.top))?;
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
            Format::Json => json_bytes(value)?,
        };
        write_output(self.output.as_deref(), &bytes)
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("read {}", path.display()))
}

fn json_bytes(value: &impl serde::Serialize) -> Result<Vec<u8>> {
    let mut data = serde_json::to_vec_pretty(value)?;
    data.push(b'\n');
    Ok(data)
}

fn write_output(path: Option<&Path>, bytes: &[u8]) -> Result<()> {
    if let Some(path) = path {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        temp.persist_noclobber(path)
            .with_context(|| format!("create {}", path.display()))?;
    } else {
        if let Err(error) = io::stdout().lock().write_all(bytes)
            && error.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(error).context("write report");
        }
    }
    Ok(())
}

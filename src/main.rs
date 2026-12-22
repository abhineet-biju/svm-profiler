use std::{
    collections::{BTreeMap, BTreeSet},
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
    Profile(ProfileArgs),
    /// Turn saved Helius account reads and a landed RPC receipt into an offline fixture.
    ImportArchive {
        capture: PathBuf,
        receipt: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Overwrite existing output files (never overwrites input files).
        #[arg(long)]
        force: bool,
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
        /// Overwrite existing output files (never overwrites input files).
        #[arg(long)]
        force: bool,
    },
    /// Compare two program builds on one or more identical transaction fixtures.
    Compare(CompareArgs),
}

#[derive(Args)]
struct ProfileArgs {
    /// Transaction fixture. Omit to use the project's default.
    fixture: Option<PathBuf>,
    /// Save the supplied fixture as the project default after profiling it.
    #[arg(long, requires = "fixture")]
    set_default: bool,
    /// Explore the CPI tree, functions, syscalls, phases and logs in a terminal.
    #[arg(long, conflicts_with_all = ["html", "flamegraph", "folded", "frame", "logs", "output", "format", "top"])]
    tui: bool,
    /// Show details and hot spots for one recorded invocation ID.
    #[arg(long, value_name = "ID")]
    frame: Option<usize>,
    /// Include the full transaction log in the text report.
    #[arg(long)]
    logs: bool,
    /// Write an interactive, self-contained HTML report.
    #[arg(long, value_name = "FILE")]
    html: Option<PathBuf>,
    /// Write a zoomable SVG flame graph weighted by measured compute units.
    #[arg(long, value_name = "FILE")]
    flamegraph: Option<PathBuf>,
    /// Export charged CU as folded call stacks for external flame graph viewers.
    #[arg(long, value_name = "FILE")]
    folded: Option<PathBuf>,
    /// Include working-tree Rust excerpts from this directory.
    #[arg(long, value_name = "DIR")]
    source_root: Option<PathBuf>,
    /// Overwrite existing output files (never overwrites the input fixture).
    #[arg(long)]
    force: bool,
    #[command(flatten)]
    artifacts: Artifacts,
    #[command(flatten)]
    output: Output,
}

#[derive(Args)]
struct CompareArgs {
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
    /// Overwrite existing output files (never overwrites input fixtures).
    #[arg(long)]
    force: bool,
    #[command(flatten)]
    output: Output,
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

#[derive(Copy, Clone, Eq, PartialEq)]
enum WriteMode {
    CreateNew,
    Overwrite,
}

impl WriteMode {
    fn from_force(force: bool) -> Self {
        if force {
            Self::Overwrite
        } else {
            Self::CreateNew
        }
    }
}

fn preload_elfs(mappings: &[Mapping]) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut cache = BTreeMap::new();
    for mapping in mappings {
        if !cache.contains_key(&mapping.path) {
            cache.insert(mapping.path.clone(), read(&mapping.path)?);
        }
    }
    Ok(cache)
}

fn apply(
    fixture: &mut Fixture,
    programs: &[Mapping],
    symbols: &[Mapping],
    elf_cache: &BTreeMap<PathBuf, Vec<u8>>,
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
            let bytes = match elf_cache.get(&mapping.path) {
                Some(cached) => cached.as_slice(),
                None => &read(&mapping.path)?,
            };
            fixture.replace_embedded_program(&mapping.id, bytes)?;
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
        Command::Profile(args) => cmd_profile(args),
        Command::ImportArchive {
            capture,
            receipt,
            output,
            force,
        } => {
            let fixture = archive::import_helius(&read(&capture)?, &read(&receipt)?)?;
            let protected = [capture.as_path(), receipt.as_path()];
            write_output(
                output.as_deref(),
                &json_bytes(&fixture)?,
                WriteMode::from_force(force),
                &protected,
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Command::VerifyReceipt { fixture, receipt } => {
            let f = Fixture::load(&fixture)?;
            let run = runner::run(&f, directory(&fixture))?;
            let result = archive::compare_receipt(&read(&receipt)?, &f, &run)?;
            write_output(None, &json_bytes(&result)?, WriteMode::CreateNew, &[])?;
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
            force,
        } => cmd_export_post_accounts(&fixture, &receipt, addresses, output.as_deref(), force),
        Command::Compare(args) => cmd_compare(args),
    }
}

fn cmd_profile(args: ProfileArgs) -> Result<ExitCode> {
    let has_artifact_output =
        args.html.is_some() || args.flamegraph.is_some() || args.folded.is_some();
    ensure!(
        !(matches!(args.output.format, Format::Json) && (args.logs || args.frame.is_some())),
        "--frame and --logs require text output"
    );
    if args.tui {
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "--tui requires terminal input and output. Use the default text report in a pipe."
        );
    }
    let path = match args.fixture {
        Some(path) => path,
        None => {
            let path = project::resolve(&std::env::current_dir()?)?;
            eprintln!("Profiling {}", text::safe_line(&path.to_string_lossy()));
            path
        }
    };
    let mut fixture = Fixture::load(&path)?;
    let elf_cache = preload_elfs(&args.artifacts.program)?;
    let mut used = BTreeSet::new();
    apply(
        &mut fixture,
        &args.artifacts.program,
        &args.artifacts.symbols,
        &elf_cache,
        &mut used,
    )?;
    used_all(
        &used,
        args.artifacts
            .program
            .iter()
            .chain(&args.artifacts.symbols)
            .map(|m| m.id),
    )?;
    let mut p = profile::profile(&fixture, directory(&path))?;
    if let Some(root) = args.source_root {
        p.sources = Some(svm_profiler::source::excerpts(&p, &root)?);
    }
    let mode = WriteMode::from_force(args.force);
    let protected = [path.as_path()];
    if let Some(html_path) = &args.html {
        write_output(
            Some(html_path),
            svm_profiler::view::html(&p)?.as_bytes(),
            mode,
            &protected,
        )?;
    }
    if args.flamegraph.is_some() || args.folded.is_some() {
        let graph = svm_profiler::flame::graph(&p)?;
        if let Some(svg_path) = &args.flamegraph {
            write_output(
                Some(svg_path),
                svm_profiler::flame_svg::render(&graph)?.as_bytes(),
                mode,
                &protected,
            )?;
        }
        if let Some(folded_path) = &args.folded {
            write_output(
                Some(folded_path),
                graph.folded().as_bytes(),
                mode,
                &protected,
            )?;
        }
    }
    if args.tui {
        terminal::explore(&p)?;
    } else if !has_artifact_output || args.output.output.is_some() {
        args.output.write(&p, mode, &protected, || {
            let width = if args.output.output.is_none() && io::stdout().is_terminal() {
                crossterm::terminal::size().map_or(80, |(cols, _)| usize::from(cols))
            } else {
                80
            };
            display(&p, args.output.top, args.frame, args.logs, width)
        })?;
    }
    let differs = p
        .node_observation
        .is_some_and(|o| !o.differences.is_empty());
    if args.set_default && !differs {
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

fn cmd_export_post_accounts(
    fixture: &Path,
    receipt: &Path,
    addresses: Vec<Address>,
    output: Option<&Path>,
    force: bool,
) -> Result<ExitCode> {
    let f = Fixture::load(fixture)?;
    let (run, bank) = runner::run_with_poststate(&f, directory(fixture))?;
    let check = archive::compare_receipt(&read(receipt)?, &f, &run)?;
    ensure!(
        check.matches,
        "post-account export requires a matching receipt: {:?}",
        check.fields
    );
    let mut accounts = Vec::with_capacity(addresses.len());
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
    let protected = [fixture, receipt];
    write_output(
        output,
        &json_bytes(&accounts)?,
        WriteMode::from_force(force),
        &protected,
    )?;
    Ok(ExitCode::SUCCESS)
}

struct ComparedFixture {
    row: diff::Comparison,
    used_base: BTreeSet<Address>,
    used_candidate: BTreeSet<Address>,
    exercised: BTreeSet<Address>,
}

fn compare_one(
    path: PathBuf,
    args: &CompareArgs,
    base_elfs: &BTreeMap<PathBuf, Vec<u8>>,
    candidate_elfs: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<ComparedFixture> {
    let mut base_fixture = Fixture::load(&path)?;
    let mut used_base = BTreeSet::new();
    apply(
        &mut base_fixture,
        &args.artifacts.program,
        &args.artifacts.symbols,
        base_elfs,
        &mut used_base,
    )?;
    ensure!(
        args.candidate.iter().any(|c| {
            base_fixture.programs.iter().any(|p| p.id == c.id)
                || base_fixture.has_embedded_program(&c.id)
        }),
        "{} declares no candidate program",
        path.display()
    );
    let mut candidate_fixture = base_fixture.clone();
    let mut used_candidate = BTreeSet::new();
    apply(
        &mut candidate_fixture,
        &args.candidate,
        &args.candidate_symbols,
        candidate_elfs,
        &mut used_candidate,
    )?;

    let dir = directory(&path);
    let (base, next) = std::thread::scope(|scope| {
        let next_handle = scope.spawn(|| profile::profile(&candidate_fixture, dir));
        let base = profile::profile(&base_fixture, dir);
        let next = next_handle
            .join()
            .expect("candidate profiling thread panicked");
        Ok::<_, anyhow::Error>((base?, next?))
    })?;

    let mut exercised = BTreeSet::new();
    for c in &args.candidate {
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
    Ok(ComparedFixture {
        row,
        used_base,
        used_candidate,
        exercised,
    })
}

fn cmd_compare(args: CompareArgs) -> Result<ExitCode> {
    for mapping in &args.candidate_symbols {
        ensure!(
            args.candidate.iter().any(|c| c.id == mapping.id),
            "candidate symbol override needs a candidate ELF for {}",
            mapping.id
        );
    }
    let base_elfs = preload_elfs(&args.artifacts.program)?;
    let candidate_elfs = preload_elfs(&args.candidate)?;

    // Run fixtures in parallel chunks bounded by CPU count while preserving output order.
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(args.fixtures.len().max(1));
    let mut results = Vec::with_capacity(args.fixtures.len());
    for chunk in args.fixtures.chunks(workers) {
        let batch: Vec<Result<ComparedFixture>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|path| {
                    let path = path.clone();
                    let args_ref = &args;
                    let base_ref = &base_elfs;
                    let cand_ref = &candidate_elfs;
                    scope.spawn(move || compare_one(path, args_ref, base_ref, cand_ref))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("fixture comparison thread panicked"))
                .collect()
        });
        for item in batch {
            results.push(item?);
        }
    }

    let mut comparisons = Vec::with_capacity(results.len());
    let mut used_base = BTreeSet::new();
    let mut used_candidate = BTreeSet::new();
    let mut exercised = BTreeSet::new();
    let mut failed = false;
    for item in results {
        used_base.extend(item.used_base);
        used_candidate.extend(item.used_candidate);
        exercised.extend(item.exercised);
        failed |= (!args.allow_behavior_change
            && (!item.row.changes.is_empty()
                || !item.row.baseline_observation_differences.is_empty()))
            || args
                .max_increase
                .is_some_and(|limit| item.row.delta_cu > i128::from(limit));
        comparisons.push(item.row);
    }
    used_all(
        &used_base,
        args.artifacts
            .program
            .iter()
            .chain(&args.artifacts.symbols)
            .map(|m| m.id),
    )?;
    used_all(&used_candidate, args.candidate.iter().map(|m| m.id))?;
    for c in &args.candidate {
        ensure!(
            exercised.contains(&c.id),
            "no fixture invoked candidate program {}",
            c.id
        );
    }
    let suite = diff::Suite::summarize(comparisons)?;
    let protected: Vec<&Path> = args.fixtures.iter().map(PathBuf::as_path).collect();
    args.output.write(
        &suite,
        WriteMode::from_force(args.force),
        &protected,
        || display_diff(&suite, args.output.top),
    )?;
    Ok(if failed {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

fn directory(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("."))
}

impl Output {
    fn write(
        &self,
        value: &impl serde::Serialize,
        mode: WriteMode,
        protected: &[&Path],
        text: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        let bytes = match self.format {
            Format::Text => text()?.into_bytes(),
            Format::Json => json_bytes(value)?,
        };
        write_output(self.output.as_deref(), &bytes, mode, protected)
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

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => std::path::absolute(a).ok() == std::path::absolute(b).ok(),
    }
}

fn write_output(
    path: Option<&Path>,
    bytes: &[u8],
    mode: WriteMode,
    protected: &[&Path],
) -> Result<()> {
    if let Some(path) = path {
        for input in protected {
            ensure!(
                !same_path(path, input),
                "refusing to overwrite input file {}",
                path.display()
            );
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        match mode {
            WriteMode::CreateNew => temp.persist_noclobber(path),
            WriteMode::Overwrite => temp.persist(path),
        }
        .with_context(|| format!("create {}", path.display()))?;
    } else if let Err(error) = io::stdout().lock().write_all(bytes)
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(error).context("write report");
    }
    Ok(())
}

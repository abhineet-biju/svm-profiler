use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use litesvm::{
    InvocationInspectCallback, LiteSVM, register_tracing::DefaultRegisterTracingCallback,
};
use pina_profile::{
    trace::read_trace_dir,
    trace_report::{TracedProgram, analyze_traces, sha256_hex},
};
use serde_json::{Value, json};
use solana_program_runtime::invoke_context::InvokeContext;
use solana_transaction::sanitized::SanitizedTransaction;
use svm_profiler::fixture::Fixture;

struct Recorder {
    directory: PathBuf,
    errors: Arc<Mutex<Vec<String>>>,
}

impl InvocationInspectCallback for Recorder {
    fn before_invocation(
        &self,
        _: &LiteSVM,
        _: &SanitizedTransaction,
        _: &[u16],
        _: &mut InvokeContext,
        _: bool,
    ) {
    }

    fn after_invocation(
        &self,
        svm: &LiteSVM,
        tx: &SanitizedTransaction,
        _: &[u16],
        ctx: &InvokeContext,
        _: bool,
    ) {
        ctx.iterate_vm_traces(&|ix, executable, registers| {
            let dir = self.directory.join(ix.get_index_in_trace().to_string());
            let writer = DefaultRegisterTracingCallback {
                sbf_trace_dir: dir.to_string_lossy().into_owned(),
                sbf_trace_filter: String::new(),
                sbf_trace_disassemble: false,
            };
            if let Err(err) = writer.post_handler(svm, tx, ix, executable, registers) {
                self.errors
                    .lock()
                    .expect("trace writer lock")
                    .push(err.to_string());
            }
        });
    }
}

fn benchmark(path: &Path, output: &Path) -> Result<()> {
    let fixture = Fixture::load(path)?;
    let base = path.parent().context("fixture has no parent")?;
    let scratch = tempfile::tempdir_in(output)?;
    let errors = Arc::new(Mutex::new(Vec::new()));
    let mut vm = fixture.load_vm(base, LiteSVM::new_debuggable(true))?;
    vm.set_invocation_inspect_callback(Recorder {
        directory: scratch.path().to_path_buf(),
        errors: errors.clone(),
    });
    let wire = STANDARD.decode(
        fixture
            .transaction
            .as_ref()
            .context("expected signed fixture")?,
    )?;
    let transaction = fixture.message(&vm)?;
    let signature = transaction.signatures[0].to_string();
    let (meta, error) = match vm.send_transaction(transaction) {
        Ok(meta) => (meta, Value::Null),
        Err(failed) => (failed.meta, serde_json::to_value(failed.err)?),
    };
    ensure!(
        errors.lock().expect("trace writer lock").is_empty(),
        "trace write failed: {errors:?}"
    );

    let mut directories = Vec::new();
    for entry in scratch.path().read_dir()? {
        let entry = entry?;
        let index = entry.file_name().to_string_lossy().parse::<usize>()?;
        directories.push((index, entry.path()));
    }
    directories.sort_by_key(|(index, _)| *index);
    let mut frames = Vec::new();
    for (index, dir) in directories {
        let traces = read_trace_dir(&dir)?;
        let [trace] = traces.as_slice() else {
            anyhow::bail!("expected one trace in {dir:?}")
        };
        let id = trace
            .program_id
            .as_deref()
            .context("missing trace program ID")?
            .parse()?;
        let loaded = vm.accounts_db().try_program_elf_bytes(&id)?;
        let executable = dir.join(format!("{id}.so"));
        fs::write(&executable, loaded)?;
        let symbols = fixture
            .programs
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.symbols.as_ref())
            .or_else(|| fixture.symbol_files.get(&id.to_string()))
            .map(|p| base.join(p));
        let program = TracedProgram::load(&executable, symbols.as_deref().unwrap_or(&executable))?;
        let report = analyze_traces(&traces, &program);
        ensure!(
            report.skipped_traces == 0 && report.instructions.len() == 1,
            "Pina skipped frame {index}"
        );
        let pcs: BTreeSet<_> = trace.steps.iter().map(|step| step.pc()).collect();
        let leaf_by_pc: BTreeMap<_, _> = pcs
            .into_iter()
            .map(|pc| {
                let location = program
                    .symbolizer
                    .frames(pc)
                    .pop()
                    .and_then(|leaf| leaf.location);
                (pc, location)
            })
            .collect();
        frames.push(json!({
            "index": index, "program_id": id.to_string(), "report": report, "leaf_by_pc": leaf_by_pc,
        }));
    }

    let result = json!({
        "case": fixture.name,
        "signature": signature,
        "wire_sha256": sha256_hex(&wire),
        "host": { "compute_units": meta.compute_units_consumed, "error": error },
        "frames": frames,
    });
    let file = output.join(path.file_name().context("fixture has no file name")?);
    let mut writer = BufWriter::new(fs::File::create(file)?);
    serde_json::to_writer(&mut writer, &result)?;
    writer.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    let [output, fixtures @ ..] = args.as_slice() else {
        anyhow::bail!("usage: pina-benchmark OUT FIXTURE...")
    };
    ensure!(!fixtures.is_empty(), "pass at least one signed fixture");
    fs::create_dir_all(output)?;
    let directory = output.canonicalize()?;
    for path in fixtures {
        eprintln!("Pina: {}", path.display());
        benchmark(path, &directory).with_context(|| path.display().to_string())?;
    }
    Ok(())
}

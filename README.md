# svm-profiler

Compute-unit profiler for Solana transactions. Measures CU from top-level instructions and nested CPIs down to sBPF functions, syscalls, and Rust source lines.

Runs unmodified release ELFs locally on Agave 4.2.2, `solana-sbpf` 0.21.1, and LiteSVM 0.16.0. No macros, no recompiling with logging, no CU overhead.

## Quick start

Requires Rust and Cargo (tested on x86-64 Linux, Rust 1.97.1):

```sh
cargo install --locked --path .
svm-profiler profile fixtures/create-ata.json
```

Inside an Anchor, Pinocchio, or Rust project, run `svm-profiler profile` with no arguments to auto-discover the project fixture (`--set-default` saves one).

## Profile with symbols and reports

Build with release debuginfo so the unstripped ELF keeps `.debug_line`:

```sh
CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none cargo build-sbf --debug
```

Pass the deployable ELF to `--program` and the matching unstripped build to `--symbols`:

```sh
svm-profiler profile swap.json \
  --program "$PROGRAM_ID=target/deploy/amm.so" \
  --symbols "$PROGRAM_ID=target/sbpf-solana-solana/release/amm.so" \
  --source-root . --html swap.html --flamegraph swap.svg --folded swap.folded
```

Add `--tui` for an interactive terminal view, or `--format json` for machine-readable output. Run `svm-profiler profile --help` for all flags.

## Capture transactions from tests

In Rust (`litesvm 0.16`), capture a signed `VersionedTransaction` before sending it:

```rust
use svm_profiler::fixture::Fixture;

let fixture = Fixture::capture(&svm, &signed_transaction, "swap")?;
std::fs::write("svm-profiler.fixture.json", serde_json::to_vec_pretty(&fixture)?)?;
```

Signing keys stay in the test process, and capture verifies the restored VM reproduces the original simulation. For Node (`litesvm@1.4.1` + `@solana/kit`), see [adapters/litesvm.mjs](adapters/litesvm.mjs).

## Compare builds in CI

```sh
svm-profiler compare fixtures/amm/pinocchio-swap.json \
  --program "$PROGRAM_ID=baseline.so" \
  --candidate "$PROGRAM_ID=candidate.so" \
  --candidate-symbols "$PROGRAM_ID=candidate_unstripped.so" \
  --max-increase 100 --format json -o comparison.json
```

Pass multiple fixtures to run a suite in parallel. Checks status, return data, logs/events, inner instructions, fees, and committed post-accounts. Exit codes: `0` pass, `2` behavior change (unless `--allow-behavior-change`) or budget exceeded, `1` error.

## Mainnet archive replay

Replay saved [Helius historical account reads](https://www.helius.dev/docs/rpc/historical-accounts) against a base64 [`getTransaction`](https://solana.com/docs/rpc/http/gettransaction) receipt:

```sh
svm-profiler import-archive capture.json receipt.json -o historical.json
svm-profiler verify-receipt historical.json receipt.json
```

See [fixtures/mainnet/README.md](fixtures/mainnet/README.md) for chaining same-block transactions and feature activations.

## How it works

Every profile runs the transaction twice in parallel: once on unmodified LiteSVM and once with builtin/syscall meter observers and `solana-sbpf` register tracing. Any mismatch in CU, status, receipt, or post-accounts aborts the run.

- Builtin observers measure each invocation's inclusive CU (including VM heap setup) and subtract direct children for self CU.
- Syscall observers read the VM's pending guest instruction batch right before entering the host syscall, separating guest CU from variable syscall CU and caller-side CPI overhead from child frames.
- The physical call tree is reconstructed from executed PCs and bytecode (`CALL_IMM`, `CALL_REG`, `EXIT`) and grouped by `entry_pc`, giving exact per-function self CU, inclusive CU, and call counts even on stripped binaries.
- DWARF/ELF symbols are verified against the executed ELF and attached strictly after execution.

## Benchmarks and verification

- [Mainnet replays](fixtures/mainnet/README.md): 5 finalized mainnet txs verified against on-chain receipts (`python3 -B fixtures/mainnet/replay.py --format text`).
- [Protocol corpus](fixtures/protocols/README.md): 13 signed txs (Meteora DAMM v2, Squads v4, Subscriptions, P-Token) with 0 CU diff vs. stock Agave 4.2.2.
- [AMM swaps](fixtures/amm/README.md): Anchor vs. Pinocchio swaps verified against stock Agave 4.2.2.
- [Profiler benchmarks](benchmarks/README.md): head-to-head check against Pina, svmScope, and Camshaft.

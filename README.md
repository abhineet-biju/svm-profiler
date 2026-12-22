# SVM Profiler

Measure compute units (CU) in a Solana transaction from each program invocation through its sBPF call stack to the syscall and Rust source line. The profiler runs release ELFs locally on Agave 4.2.2, solana-sbpf 0.21.1, and LiteSVM 0.16.0 with no program macros or extra logging.

## Install and quick start

Build or install with Rust and Cargo (tested on x86-64 Linux with Rust 1.97.1):

```sh
cargo install --locked --path .
```

Or run directly from a release build:

```sh
cargo build --release --locked
./target/release/svm-profiler profile fixtures/create-ata.json
```

`fixtures/create-ata.json` runs offline once Cargo dependencies are fetched. It creates an associated token account and executes a memo across native and sBPF CPIs.

### Project defaults

From an Anchor, Pinocchio, or native Rust project directory, run:

```sh
svm-profiler profile
```

Discovery checks, in order:
1. A saved default in `svm-profiler.json` (set with `svm-profiler profile <fixture> --set-default`).
2. `svm-profiler.fixture.json` in the crate or workspace root.
3. A single valid fixture directly in `fixtures/` or `tests/fixtures/`.

From a workspace member crate, the local crate is checked before the enclosing workspace. If a directory has multiple fixtures, the CLI lists them. Paths saved by `--set-default` are relative to `svm-profiler.json` so you can commit it with the fixture.

## Profiling options and reports

### Program and symbol overrides

Fixtures can reference ELFs by relative path or embed captured on-chain account bytes. Override either per program ID:

```sh
svm-profiler profile swap.json \
  --program "$PROGRAM_ID=target/deploy/amm.so" \
  --symbols "$PROGRAM_ID=target/sbpf-solana-solana/release/amm.so" \
  --source-root . --html swap.html
```

Keep the unstripped linker output from the same build as the deployable ELF. For file and line locations, build with release debuginfo:

```sh
CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none cargo build-sbf --debug
```

Check the unstripped ELF for `.debug_line`. A name-only symbol table recovers function names; a separated debug file without code bytes requires a matching GNU build ID or debuglink. `--source-root` attaches working-tree Rust excerpts for display only. The VM always executes the specified binary.

### Output formats

You can generate an offline HTML inspector, a zoomable SVG flame graph, folded stacks, and a text or JSON report in the same run:

```sh
svm-profiler profile fixtures/create-ata.json \
  --html report.html --flamegraph compute.svg --folded compute.folded
```

Output flags refuse to overwrite existing files by default. Pass `--force` to overwrite output files (input fixtures, captures, and receipts are always protected).

- Plain text (default) prints the outcome, CPI tree with transaction CU shares, top functions, framework phases, and hot spots. Use `--top 0` for the tree only, `--frame ID` to inspect one bracketed invocation ID, `--logs` for the full transaction log, or `--format json` for machine-readable output.
- `--html FILE` writes a self-contained browser report with an invocation tree, flame graph (`CPI first` and `Call stacks` layouts; double-click or press `F` to zoom, `Esc` to reset), functions, source sites, syscalls, phases, logs, account changes, coverage, and provenance.
- `--flamegraph FILE` writes a standalone zoomable SVG. `--folded FILE` writes Brendan Gregg semicolon-delimited stacks with exclusive CU weights.

### Interactive TUI

```sh
svm-profiler profile fixtures/create-ata.json --tui
```

| Keys | Action |
|---|---|
| `↑` / `↓`, `j` / `k`, `PgUp` / `PgDn`, `g` / `G` | Move or scroll |
| `Enter` | Open functions for the selected invocation |
| `Tab` / `Shift+Tab`, `1`-`6` | Switch views: Tree, Functions, Syscalls, Logs, Sites, Phases |
| `/` | Filter rows in the current view (`Esc` clears) |
| `[` / `]` | Previous / next invocation |
| `f` | Jump to the failed or hottest invocation |
| `h` / `l` | Pan long lines |
| `q` | Quit |

## Capture a transaction from tests

### Rust (`litesvm 0.16`)

Add a path dev-dependency on this checkout and capture a `VersionedTransaction` before submitting it. Capture freezes the wire message, lookup tables, programs and ProgramData, and relevant sysvars, then checks that the restored VM reproduces the original simulation. Signing keys stay in the test process.

```rust
use svm_profiler::fixture::Fixture;

let fixture = Fixture::capture(&svm, &signed_transaction, "swap")?;
std::fs::write("svm-profiler.fixture.json", serde_json::to_vec_pretty(&fixture)?)?;
```

Capture requires the pinned runtime's standard feature, stake, and fee configuration.

### Node (`litesvm@1.4.1` and `@solana/kit`)

Export a signed legacy transaction or a v0 transaction with static accounts (requires Node with `JSON.rawJSON` support):

```js
import { writeFileSync } from 'node:fs';
import * as kit from '@solana/kit';
import { captureLiteSvmCandidate } from './adapters/litesvm.mjs';

const fixture = captureLiteSvmCandidate(svm, signedTransaction, 'swap', kit);
writeFileSync('svm-profiler.fixture.json', JSON.stringify(fixture));
```

The adapter records transaction status, CU, logs, return data, and (on success) changed accounts. Subsequent `profile` runs exit with code `2` if any recorded observation differs. Rent epochs and bank settings omitted by the Node SDK are documented in the fixture.

## Compare builds in CI

```sh
svm-profiler compare fixtures/amm/pinocchio-swap.json \
  --program "$PROGRAM_ID=baseline.so" \
  --candidate "$PROGRAM_ID=candidate.so" \
  --candidate-symbols "$PROGRAM_ID=candidate_unstripped.so" \
  --max-increase 100 --format json -o comparison.json
```

Pass multiple fixture paths to run a suite in parallel. Every candidate must be invoked by at least one fixture. `compare` checks transaction status, return data, program logs/events, inner instructions, fees, and committed account post-states, and reports per-operation CU/event deltas plus p50 and p95 suite deltas. Synthetic rent changes from file-based deployments are reported separately.

Exit codes:
- `0`: within budget and behavior matches (or `--allow-behavior-change` was passed)
- `2`: unexpected behavior change or `--max-increase` exceeded
- `1`: input, execution, or accounting error

A failed guest transaction is a valid profiling result.

## How compute is measured

Every profile runs the transaction twice in parallel: once on unmodified LiteSVM and once with builtin/syscall meter observers and sBPF register tracing. Any mismatch in CU, status, receipt, or watched accounts aborts the profile.

- Inclusive CU is an invocation's meter delta; self CU subtracts direct child invocations. A CPI syscall's self cost covers caller-side runtime work while the child executes in its own frame.
- Guest CU counts funded sBPF instructions. On instruction-meter exhaustion, the remaining budget at the last checkpoint funds the matching prefix of the trace, and extra JIT-recorded visits are kept separate. Unassignable fault costs stay in `runtime_cu`.
- Guest functions group costs by executed entry PC (including indirect calls in stripped binaries). Self CU combines guest instructions and exclusive syscall charges; inclusive CU adds in-frame guest callees and counts recursion once.
- VM heap setup is tracked as part of `runtime_cu` on guest invocations (including nested CPIs). If heap setup exhausts the budget before guest entry, the report records required vs. available CU.
- Successful PDA searches (`sol_try_find_program_address`) report observed CU and derived bump attempt count. Native builtins record invocation CU without guest frames.
- Failure paths follow a parent into a child only when the last observed guest step was a failed CPI syscall and the child also failed.

These numbers measure execution CU for the supplied inputs, not validator wall time, landing probability, or priority fees.

## Historical mainnet transactions

`import-archive` turns saved Helius `getHistoricalAccountInfo` request/response pairs and a base64 `getTransaction` receipt into an offline fixture. The capture envelope contains `slot`, `transactionIndex`, `signature`, a `block` pair (`getBlock` with `transactionDetails: "signatures"`), an `accounts` array of full base64 reads immediately before the transaction (or at parent slot close for index 0), and an optional bank `clock`.

```sh
svm-profiler import-archive capture.json receipt.json -o historical.json
svm-profiler profile historical.json
svm-profiler verify-receipt historical.json receipt.json
```

`verify-receipt` checks the signed wire transaction, status, CU, fee, logs, inner instructions, return data, lamport balances, and SPL token balances (`preTokenBalances` / `postTokenBalances`). `export-post-accounts FIXTURE RECEIPT ADDRESS...` exports committed message accounts from a verified replay for chaining later transactions in the same block. Fixtures may also specify `feature_activations` as a map of feature gate IDs to activation slots.

References: [Helius account-history format](https://www.helius.dev/docs/rpc/historical-accounts), [Solana `getTransaction` metadata](https://solana.com/docs/rpc/http/gettransaction).

## Accuracy corpora and tests

- [Finalized mainnet corpus](fixtures/mainnet/README.md): signed Bubblegum, Light Protocol, Titan, and Jupiter transactions replayed against on-chain receipts (`python3 -B fixtures/mainnet/replay.py --format text`).
- [External protocol corpus](fixtures/protocols/README.md): Meteora DAMM v2, Squads v4, Solana Foundation Subscriptions, and P-Token, covering depth-4 CPIs, rollbacks, budget exhaustion, and enlarged heaps.
- [AMM fixtures](fixtures/amm/README.md): matched Anchor and Pinocchio swap binaries verified against a stock Agave 4.2.2 validator.
- [Profiler comparison](benchmarks/README.md): side-by-side checks against Pina, svmScope, and Camshaft.

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets
```

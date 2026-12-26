# svm-profiler

Compute-unit profiler for Solana transactions. Measures CU from top-level instructions and nested CPIs down to individual sBPF functions, syscalls, and Rust source lines.

Runs unmodified release ELFs locally on Agave 4.2.2, `solana-sbpf` 0.21.1, and LiteSVM 0.16.0. No macros, no recompiling with logging, no CU overhead.

## Quick start

Requires Rust and Cargo (tested on x86-64 Linux, Rust 1.97.1):

```sh
cargo install --locked --path .
svm-profiler profile fixtures/create-ata.json
```

Or run from a local release build:

```sh
cargo build --release --locked
./target/release/svm-profiler profile fixtures/create-ata.json
```

Inside an Anchor, Pinocchio, or Rust project, omit the path (`svm-profiler profile`) to auto-discover `svm-profiler.json` (set via `--set-default`), `svm-profiler.fixture.json`, or a single fixture in `fixtures/` or `tests/fixtures/`.

## Usage

### Profile with symbols and source lines

Build with release debuginfo so the unstripped ELF keeps `.debug_line`:

```sh
CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none cargo build-sbf --debug
```

Then point `--program` at the deployable ELF and `--symbols` at the matching unstripped build:

```sh
svm-profiler profile swap.json \
  --program "$PROGRAM_ID=target/deploy/amm.so" \
  --symbols "$PROGRAM_ID=target/sbpf-solana-solana/release/amm.so" \
  --source-root . \
  --html swap.html --flamegraph swap.svg --folded swap.folded
```

- Text output (default) shows outcome, CPI tree, top functions, framework phases, and hot spots (`--top 0`, `--frame ID`, `--logs`, `--format json`).
- `--html` writes a self-contained inspector with CPI/call-stack flame graphs, tables, account diffs, and source excerpts.
- `--flamegraph` writes a standalone zoomable SVG; `--folded` writes Brendan Gregg folded stacks.
- Output flags refuse to overwrite existing files unless `--force` is passed (input fixtures and receipts are always protected).
- `--source-root` attaches working-tree Rust snippets for display only; the VM always runs the binary in `--program`.

### Interactive TUI

```sh
svm-profiler profile fixtures/create-ata.json --tui
```

| Keys | Action |
| --- | --- |
| `↑`/`↓`, `j`/`k`, `PgUp`/`PgDn`, `g`/`G` | Move / scroll |
| `Enter` | Open functions for invocation |
| `Tab`/`Shift+Tab`, `1`-`6` | Switch view (Tree, Functions, Syscalls, Logs, Sites, Phases) |
| `/` (`Esc` clears) | Filter rows |
| `[` / `]` | Prev / next invocation |
| `f` | Jump to failed or hottest invocation |
| `h` / `l` | Pan long lines |
| `q` | Quit |

## Capturing fixtures from tests

### Rust (`litesvm 0.16`)

Add a path dev-dependency on this repo and capture a signed `VersionedTransaction` before sending it:

```rust
use svm_profiler::fixture::Fixture;

let fixture = Fixture::capture(&svm, &signed_transaction, "swap")?;
std::fs::write("svm-profiler.fixture.json", serde_json::to_vec_pretty(&fixture)?)?;
```

Freezes the wire tx, lookup tables, programs, ProgramData, and sysvars, and verifies the restored VM matches the original simulation. Signing keys never leave the test process.

### Node (`litesvm@1.4.1` + `@solana/kit`)

```js
import { writeFileSync } from 'node:fs';
import * as kit from '@solana/kit';
import { captureLiteSvmCandidate } from './adapters/litesvm.mjs';

const fixture = captureLiteSvmCandidate(svm, signedTransaction, 'swap', kit);
writeFileSync('svm-profiler.fixture.json', JSON.stringify(fixture));
```

Supports signed legacy and static-account v0 transactions (needs Node with `JSON.rawJSON`). Records status, CU, logs, return data, and changed accounts; `profile` exits `2` if any recorded field drifts.

## CI regression checks (`compare`)

```sh
svm-profiler compare fixtures/amm/pinocchio-swap.json \
  --program "$PROGRAM_ID=baseline.so" \
  --candidate "$PROGRAM_ID=candidate.so" \
  --candidate-symbols "$PROGRAM_ID=candidate_unstripped.so" \
  --max-increase 100 --format json -o comparison.json
```

Pass multiple fixtures to run a suite in parallel. Verifies status, return data, logs/events, inner instructions, fees, and committed post-accounts, and prints per-operation deltas plus suite p50/p95 deltas.

Exit codes: `0` pass, `2` behavior changed (unless `--allow-behavior-change`) or `--max-increase` exceeded, `1` execution/input error. Failed guest transactions are valid profile inputs.

## Mainnet archive replay

Convert saved [Helius historical account reads](https://www.helius.dev/docs/rpc/historical-accounts) and a base64 [`getTransaction`](https://solana.com/docs/rpc/http/gettransaction) receipt into an offline fixture:

```sh
svm-profiler import-archive capture.json receipt.json -o historical.json
svm-profiler profile historical.json
svm-profiler verify-receipt historical.json receipt.json
```

Use `export-post-accounts FIXTURE RECEIPT ADDRESS...` to chain committed state between transactions in the same block, and `feature_activations` in fixtures to enable supported feature gates at specific slots.

## How it works

Every profile runs the transaction twice in parallel: once on unmodified LiteSVM and once with builtin/syscall meter observers and `solana-sbpf` register tracing. If CU, status, receipt, or watched post-accounts differ by anything, the run aborts.

- Builtin observers measure each invocation's inclusive CU (including VM heap setup) and subtract direct children for self CU.
- Syscall observers read the VM's pending guest instruction batch right before entering the host syscall, cleanly separating guest instruction CU from variable host syscall CU (and caller-side CPI overhead from child frames).
- The physical guest call tree is reconstructed from executed PCs and bytecode (`CALL_IMM`, `CALL_REG` indirect targets, `EXIT`), then grouped by `entry_pc` so stripped binaries still get exact per-function self CU, inclusive CU (recursion counted once), and call counts.
- On budget exhaustion, only the funded trace prefix gets guest CU; extra JIT-recorded visits are kept separate, and unassignable fault costs stay in `runtime_cu`.
- DWARF/ELF symbols are verified against the executed ELF (build ID, debuglink, or loadable bytes) and applied strictly after execution.

## Benchmarks and verification

- [Mainnet replays](fixtures/mainnet/README.md): 5 finalized mainnet txs (Light Protocol, Bubblegum, Titan, Jupiter) verified against on-chain receipts (`python3 -B fixtures/mainnet/replay.py --format text`).
- [Protocol corpus](fixtures/protocols/README.md): 13 signed txs (Meteora DAMM v2, Squads v4, Subscriptions, P-Token) verified with 0 CU diff against stock Agave 4.2.2.
- [AMM swaps](fixtures/amm/README.md): Anchor vs. Pinocchio swaps verified against stock Agave 4.2.2.
- [Profiler benchmarks](benchmarks/README.md): head-to-head accuracy check against Pina, svmScope, and Camshaft.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets
```

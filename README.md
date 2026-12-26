# svm-profiler

Compute-unit profiler for Solana transactions. Breaks down exact CU across top-level instructions, nested CPIs, sBPF functions, syscalls, and Rust source lines.

Runs unmodified release ELFs locally on Agave 4.2.2, `solana-sbpf` 0.21.1, and LiteSVM 0.16.0. No macros, no recompiling with logging, no CU overhead.

## Quick start

Requires Rust and Cargo (tested on x86-64 Linux, Rust 1.97.1):

```sh
cargo install --locked --path .
svm-profiler profile fixtures/create-ata.json --top 0
```

```text
create associated token account
SUCCEEDED   15,211 CU   fee 5,000 lamports   slot 440208000

Invocation                     Total CU  Share  Self CU  Guest  Syscall  Runtime
[0] Associated Token             14,924  98.1%   14,318  7,099    7,219        0
├─ [2] Token                        183   1.2%      183     83      100        0
├─ [3] System                       150   1.0%      150      0        0      150
├─ [4] Token                         38   0.2%       38     38        0        0
└─ [5] Token                        235   1.5%      235    125      110        0
[1] Memo                            287   1.9%      287     77      210        0
```

Inside an Anchor, Pinocchio, or Rust project, run `svm-profiler profile` with no arguments to auto-discover the project fixture (`--set-default` saves one).

## Commands

| Command | Purpose |
| --- | --- |
| `profile [FIXTURE]` | Profile a transaction (text, `--tui`, `--html`, `--flamegraph`, `--folded`, `--format json`) |
| `compare <FIXTURES...>` | Diff CU and behavior between baseline and candidate builds in CI |
| `import-archive <CAPTURE> <RECEIPT>` | Convert Helius historical account reads and a `getTransaction` receipt into a fixture |
| `verify-receipt <FIXTURE> <RECEIPT>` | Check an offline replay against a landed RPC receipt |

Run `svm-profiler <command> --help` for all flags.

<details>
<summary>Symbols, source lines, HTML reports, and flame graphs</summary>

Build with release debuginfo so the unstripped ELF keeps `.debug_line`:

```sh
CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none cargo build-sbf --debug
```

Pass the deployable binary to `--program` and the matching unstripped ELF to `--symbols`:

```sh
svm-profiler profile swap.json \
  --program "$PROGRAM_ID=target/deploy/amm.so" \
  --symbols "$PROGRAM_ID=target/sbpf-solana-solana/release/amm.so" \
  --source-root . --html swap.html --flamegraph swap.svg --folded swap.folded
```

</details>

<details>
<summary>Capture a fixture from LiteSVM tests (Rust / Node)</summary>

In Rust (`litesvm 0.16`), capture a signed `VersionedTransaction` before sending it (signing keys stay in the test process, and capture checks that the restored VM matches the original simulation):

```rust
use svm_profiler::fixture::Fixture;

let fixture = Fixture::capture(&svm, &signed_transaction, "swap")?;
std::fs::write("svm-profiler.fixture.json", serde_json::to_vec_pretty(&fixture)?)?;
```

For Node (`litesvm@1.4.1` + `@solana/kit`), see [adapters/litesvm.mjs](adapters/litesvm.mjs).

</details>

<details>
<summary>Compare builds in CI</summary>

```sh
svm-profiler compare fixtures/amm/pinocchio-swap.json \
  --program "$PROGRAM_ID=baseline.so" \
  --candidate "$PROGRAM_ID=candidate.so" \
  --candidate-symbols "$PROGRAM_ID=candidate_unstripped.so" \
  --max-increase 100 --format json -o comparison.json
```

Pass multiple fixtures to run a suite in parallel. Checks status, return data, logs/events, inner instructions, fees, and committed post-accounts. Exit codes: `0` pass, `2` behavior changed (unless `--allow-behavior-change`) or budget exceeded, `1` error.

</details>

<details>
<summary>Replay historical mainnet transactions</summary>

Convert saved [Helius historical account reads](https://www.helius.dev/docs/rpc/historical-accounts) and a base64 [`getTransaction`](https://solana.com/docs/rpc/http/gettransaction) receipt into an offline fixture:

```sh
svm-profiler import-archive capture.json receipt.json -o historical.json
svm-profiler verify-receipt historical.json receipt.json
```

See [fixtures/mainnet/README.md](fixtures/mainnet/README.md) for chaining same-block transactions and feature activations.

</details>

## How it works

Every profile executes the transaction twice in parallel: once on unmodified LiteSVM and once with builtin/syscall meter observers and `solana-sbpf` register tracing, aborting on any difference in CU, status, receipt, or post-accounts. Builtin observers measure each invocation's inclusive CU (including VM heap setup) and subtract direct children for self CU, while syscall observers read the VM's pending guest instruction batch right before entering the host syscall to separate guest CU from variable syscall and CPI overhead. The physical call tree is reconstructed from executed PCs and bytecode (`CALL_IMM`, `CALL_REG`, `EXIT`) and grouped by `entry_pc` for exact per-function self and inclusive CU even on stripped binaries, with verified DWARF/ELF symbols attached after execution.

## Verification and benchmarks

- [Mainnet replays](fixtures/mainnet/README.md): 5 finalized mainnet txs verified against on-chain receipts (`python3 -B fixtures/mainnet/replay.py --format text`)
- [Protocol corpus](fixtures/protocols/README.md): 13 signed txs (Meteora DAMM v2, Squads v4, Subscriptions, P-Token) with 0 CU diff vs. stock Agave 4.2.2
- [AMM swaps](fixtures/amm/README.md): Anchor vs. Pinocchio swaps verified against stock Agave 4.2.2
- [Profiler benchmarks](benchmarks/README.md): head-to-head accuracy check against Pina, svmScope, and Camshaft

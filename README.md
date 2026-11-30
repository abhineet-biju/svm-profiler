# SVM Profiler

Measure compute units in a Solana transaction and follow a charge from a program invocation through its guest call stack to the syscall and Rust source location. The profiler runs release ELFs locally. Programs need no profiling macros or extra logging.

## Run from an Anchor or Pinocchio project

Install the CLI from this checkout with `cargo install --locked --path .`. Run the profiler from your program’s project directory.

```sh
svm-profiler profile
```

If your project already has a single profiler fixture directly in `fixtures/` or `tests/fixtures/`, the command finds it and prints the terminal report. To choose a particular transaction, profile it once with `--set-default`.

```sh
svm-profiler profile tests/fixtures/swap.json --set-default
svm-profiler profile
```

The first command profiles the transaction and saves its path in `svm-profiler.json`. Project-local paths are relative to that file, so you can commit it with the fixture. Passing another path without `--set-default` selects it for that run only. The setting stores the fixture path. Keep any ELF and symbol paths needed for bare runs in the fixture itself, relative to that file.

From a member crate, the profiler checks for a named default in that crate and then in its enclosing workspace. If neither has one, it looks for a single fixture in the crate before trying the workspace. When a directory has several eligible fixtures, the CLI lists the choices.

For a new project, [capture a representative transaction](#capture-a-test) and save it as `svm-profiler.fixture.json` in the project root. Cargo tests normally run in their member crate. To use a member’s capture as the workspace default, run `--set-default` from the workspace root. The capture supplies the instruction, accounts and starting state for the measurement. If it embeds the program binary, refresh the capture or use `--program` to measure a different build.

## Run a profile

Build the CLI from this checkout with Rust and Cargo. The commands below were tested on x86-64 Linux with Rust 1.97.1.

```sh
cargo build --release --locked
./target/release/svm-profiler profile fixtures/create-ata.json
./target/release/svm-profiler profile fixtures/create-ata.json --html create-ata.html
```

The example creates an associated token account and executes a memo. It runs offline once Cargo has downloaded the locked dependencies. It includes a native System Program invocation and several sBPF token invocations. The terminal report shows the execution outcome, the CPI tree and the most expensive functions and call sites. Total CU includes child invocations. Self CU is the work charged to the selected invocation. The offline HTML report lets you inspect source costs, guest functions, framework phases, individual syscalls, accounts, and logs. Use `--format json` for machine-readable results. Output files use new paths so an accidental `-o fixture.json` cannot overwrite an input.

A fixture for Anchor, Pinocchio or native Rust can refer to a release ELF by relative path or carry the program as captured on-chain account bytes. The CLI accepts a program ID for each artifact override.

```sh
./target/release/svm-profiler profile swap.json \
  --program "$PROGRAM_ID=target/deploy/amm.so" \
  --symbols "$PROGRAM_ID=target/sbpf-solana-solana/release/amm.so" \
  --source-root . --html swap.html
```

Keep the unstripped linker output from the same build as the deployable ELF. For source lines, build with release debuginfo enabled, for example `CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none cargo build-sbf --debug`. Check the unstripped artifact for `.debug_line`. A name-only symbol table can recover function names. A separated debug file requires a matching build ID or GNU debuglink when its code bytes are absent. The optional source root supplies working-tree text for display. The meter always runs the specified executable.

## Flame graphs

```sh
svm-profiler profile --html report.html
svm-profiler profile --flamegraph compute.svg
svm-profiler profile --folded compute.folded
```

Open `report.html` in a browser to inspect the transaction offline. The invocation tree, flame graph and function table open on the invocation with the highest measured self CU. Select a program to see its charges and parent. Click the transaction status to inspect the deepest recorded failure, or the transaction receipt when there is no failed frame. The selector above the function table also opens source sites, syscalls, phases, logs, accounts, coverage and replay provenance.

In **CPI first**, each program sits under its invoking program. Guest and syscall blocks show the work within that invocation. Choose **Call stacks** to see the CPI under the guest call and syscall that dispatched it, where the trace captured that link. Each block spans its share of compute units within the current zoom. Percentages use the full transaction total. Double-click a block to zoom in, or select an invocation and press **F**. **Esc** restores the full transaction.

Open the SVG directly in a browser to explore the measured CU. A block’s width includes its descendants. Child program invocations sit under the guest function and CPI syscall that dispatched them when the trace records that link. Guest widths count funded instructions, syscall self widths use exclusive host charges, and VM heap setup is separated from the remaining runtime cost. Stripped functions retain their ELF entry PCs. The folded file exports the same tree as semicolon-delimited stacks with positive exclusive CU weights.

## Terminal reports

Run `profile` for a plain-text report that you can scroll, pipe or save. Use `--top 0` for the CPI tree without the rankings. Add `--tui` to explore the same execution interactively.

```sh
./target/release/svm-profiler profile fixtures/create-ata.json --tui
./target/release/svm-profiler profile fixtures/create-ata.json --frame 0 --top 5
./target/release/svm-profiler profile fixtures/create-ata.json --logs -o report.txt
```

In the interactive tree, use **↑ / ↓** or **j / k** to select an invocation. The explorer starts on the failed invocation when one is recorded. **Enter** opens its functions. **Tab** cycles through views, or press **1** for the tree, **2** for functions, **3** for syscalls, **4** for transaction logs and **5** for source sites. **[ / ]** changes the selected invocation, **h / l** pans long lines, and **q** exits. Stripped programs show guest entry PCs and call-site PCs. Matching symbols add function names and source lines.

In plain text, `--frame ID` uses the bracketed ID printed in the tree. `--logs` prints the full transaction log even when one frame is selected. The mainnet replay command prints landed and replayed CU side by side for all five transactions.

```sh
python3 -B fixtures/mainnet/replay.py --format text
```

## Capture a test

A Rust LiteSVM 0.16 test can freeze a transaction immediately before sending it. The capture includes the wire transaction, lookup tables, program accounts and their backing ProgramData, and relevant sysvars. It checks the restored simulation against the original test VM before returning a fixture.

```rust
use svm_profiler::fixture::Fixture;

let fixture = Fixture::capture(&svm, &signed_transaction, "swap")?;
std::fs::write("svm-profiler.fixture.json", serde_json::to_vec_pretty(&fixture)?)?;
```

Use a path dev-dependency on this checkout. `signed_transaction` is a `VersionedTransaction`. Capture expects the pinned runtime's standard feature, stake and fee configuration. It reports unsupported custom runtime settings. The fixture records the submitted message, signatures and account data. Signing keys stay in the test process.

Node tests with `JSON.rawJSON` support using `litesvm@1.4.1` and `@solana/kit` can export a signed legacy transaction or a v0 transaction with static accounts, including supported program errors and pre-execution rejections. Import the adapter from this checkout, adjusting the path for your test.

```js
import { writeFileSync } from 'node:fs';
import * as kit from '@solana/kit';
import { captureLiteSvmCandidate } from './adapters/litesvm.mjs';

const fixture = captureLiteSvmCandidate(svm, signedTransaction, 'swap', kit);
writeFileSync('svm-profiler.fixture.json', JSON.stringify(fixture));
```

The adapter records the exact transaction status, CU, logs and return data. Successful Node simulations also supply changed accounts. Failed Node simulations omit post-accounts, and the report marks that observation unavailable. A subsequent `profile` reports differences and returns exit code 2 if any recorded observation differs. The Node SDK omits rent epochs and some bank settings. Their assumed values are documented in the fixture. Rust capture supports v0 address lookups.

## Compare builds in CI

```sh
./target/release/svm-profiler compare fixtures/amm/pinocchio-swap.json \
  --program "$PROGRAM_ID=baseline.so" \
  --candidate "$PROGRAM_ID=candidate.so" \
  --max-increase 100 --format json -o comparison.json
```

Supply additional fixture paths to run a suite. Each candidate must be exercised by at least one fixture. The report records the input and executable hashes, per-operation CU and event-count changes, observed p50 and p95 CU deltas, and the most expensive candidate scenario. It checks transaction status, return data, program output, inner instructions, fees and committed account changes. Program-log comparisons cover the log bytes retained by the runtime.

A comparison exits with **0** when it satisfies the policy, **2** on an unexpected behavioral change or budget regression, and **1** for an execution, input, or accounting error. A failed *guest transaction* is a valid profiling result. Use `--allow-behavior-change` when a change in behavior is intentional. `--candidate-symbols` accepts the matching symbols for the new build. File-based synthetic deployments can have different rent balances when ELF sizes change. The report records any such rent difference separately.

## Where the numbers come from

The pinned engine is **Agave 4.2.2, solana-sbpf 0.21.1 and LiteSVM 0.16.0**. One run uses the unmodified runtime. The second observes its registered builtin and syscall entry points and captures the sBPF instruction trace. Both runs use the same input. A discrepancy in CU, result, receipt or watched account state stops the profile.

- **Inclusive CU** is the invocation's meter delta. **Self CU** subtracts its direct child invocations. A CPI syscall's self cost includes caller-side runtime charges. The child program's execution appears in its own frame.
- **Guest CU** counts funded instructions. On a typed instruction-meter exhaustion, the final known budget pays for the corresponding prefix of the ordered trace. The JIT can record additional PCs before checking the meter. The report preserves those visits separately. Other VM failures can burn the remaining budget. Any cost that cannot be assigned stays in the frame’s runtime remainder.
- **Guest functions** group measured costs by executed entry PC, including indirect calls in stripped binaries. Self CU combines guest instructions with their exclusive syscall charges. Inclusive CU includes guest callees within the same Solana invocation and counts recursion once. A larger VM heap or a child CPI has its own accounting. The Functions tab links each entry to its contributing source or PC groups.
- **Source coverage** counts CU with a matched file and line in the debug information. A phase carries the symbol that supports its label. Optimized code can assign several constraints to one derive location. Stripped callees retain their invocation costs, guest PCs and syscall charges.
- A failed transaction can expose a chain of terminal CPI calls. The report follows a parent into a child only when the final observed guest step was a failed syscall and that child also failed. The remaining budget at entry and exit shows where a deep call ran out. An error before dispatch or during transaction post-processing may have no failed guest frame.
- A larger heap can cost CU on every guest invocation, including nested calls. Heap CU is part of the runtime charge. If setup exhausts the budget before guest entry, the Agave diagnostic and meter identify the required and available CU.
- A successful PDA search records its observed cost and derives its attempt count using the pinned runtime's per-round charge. Native builtins have invocation costs without guest source frames.

These are execution CU for the supplied inputs. Elapsed validator CPU time, landing probability and the requested priority fee are different measurements.

## Historical transactions

`import-archive` reads saved Helius `getHistoricalAccountInfo` request/response pairs and a base64 `getTransaction` response. The envelope has `slot`, `transactionIndex`, `signature`, a `block` pair for `getBlock` with `transactionDetails: "signatures"`, and an `accounts` array of pairs. Each pair contains the original JSON-RPC `request` and `response`. Request full base64 account data immediately after the previous transaction in the block, or at the parent slot's close for the first transaction. Include lookup tables, resolved accounts and upgradeable program backing accounts. An optional `clock` supplies the target bank Clock.

```sh
./target/release/svm-profiler import-archive capture.json receipt.json -o historical.json
./target/release/svm-profiler profile historical.json
./target/release/svm-profiler verify-receipt historical.json receipt.json
```

The importer records missing sysvars, the Clock source, and assumptions about the historical runtime. Receipt verification compares the original signed wire to the supplied fixture and checks the recorded fields, including CU and balances. An unavailable field is marked unrecorded. Matching a receipt establishes agreement on those observations. The pinned runtime and a historical bank can still differ. [Helius account-history format](https://www.helius.dev/docs/rpc/historical-accounts) · [Solana transaction metadata](https://solana.com/docs/rpc/http/gettransaction)

`verify-receipt` also checks raw amounts, mints and any recorded token owners and program IDs in `preTokenBalances` and `postTokenBalances`. `export-post-accounts FIXTURE RECEIPT ADDRESS...` exports named message accounts after a receipt-checked replay, including fee and rollback effects. Use these bytes as a later transaction’s inputs once the intervening ledger history establishes which writes apply. A fixture can specify `feature_activations` as a map of additional known gate IDs to their activation slots. The runner rebuilds both VM caches before loading the guest programs.

## Reproduce the accuracy checks

The [finalized mainnet corpus](fixtures/mainnet/README.md) includes real signed Bubblegum, Light Protocol, Titan and Jupiter transactions, their receipts, historical input bytes, and the dependency between two transfers in the same block.

The [external protocol corpus](fixtures/protocols/README.md) covers Meteora DAMM v2, Squads v4, Solana Foundation Subscriptions and P-Token, including depth-four CPI, policy denial, fee and rollback checks, VM budget exhaustion, and enlarged heaps. The [profiler comparison](benchmarks/README.md) runs Pina, svmScope and Camshaft on the same corpus and lists agreement for each supported measurement.

The [AMM fixtures and build instructions](fixtures/amm/README.md) cover matched Anchor and Pinocchio release binaries. A separate stock Agave 4.2.2 validator reproduced both swap totals and their account effects.

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets
```

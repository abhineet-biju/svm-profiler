# Camshaft benchmark

Runs [Camshaft 1.0.0](https://github.com/simplysabir/camshaft/tree/e5395233d04d5aa28317e913d22e65f0f684c52c) (single-ELF, single-instruction interpreter targeting Agave 4.4.1) on every guest invocation captured from the 13 signed Agave 4.2.2 fixtures.

| Scope | Frames | Result |
| --- | ---: | --- |
| Isolated guest, 32 KiB heap | 30 | All matched stock VM and inclusive CU (incl. 2 denials, 1 exhaustion) |
| Isolated guest, 64 KiB fixture | 3 | Matched VM CU (178, 127, 7,872) vs. stock inclusive (186, 135, 7,880); Camshaft fixes heap at 32 KiB |
| Unavailable syscall | 29 | 20 stopped at `sol_invoke_signed_rust`, 9 at `sol_get_sysvar` |
| Native invocation | 23 | System and ComputeBudget have no guest ELF |

- Across the 33 supported runs, Camshaft reproduced logs, return bytes, exit reason, local account mutations, and all 40,360 executed PCs in order against Agave's register trace. P-Token matched 183 CU and returned 165. (Camshaft has no signed-tx, fee, or multi-instruction rollback model.)
- On the depth-4 budget-exhausted hook (100 CU left), Camshaft charged 90 CU to the entrypoint (PC 404) and 10 CU to its callee (PC 169), ending at PC 225. Agave also recorded the pre-execution snapshot at PC 226. SVM Profiler agrees on charged CU and keeps PC 226 with 0 guest CU.
- Camshaft bundles the 1-CU guest `CALL` into its syscall row (101 CU for `sol_set_return_data` on P-Token vs. our 1 guest + 100 syscall). After rolling Camshaft's syscall rows into their immediate physical callers via folded stacks, all 553 function rows across the 33 runs agreed on self CU, inclusive CU, and call count.
- On unsupported syscalls, Camshaft's CLI reports the full entry budget after fault handling (e.g. on denied Squads, 19,817 VM CU before the first CPI, 400,000 CU reported by CLI, vs. 51,214 CU in stock Agave).

[Measured frames](results.json) · [Stock receipts](../../fixtures/protocols/README.md)

## Reproduce

Build the corpus ELFs and signed fixtures ([protocol corpus](../../fixtures/protocols/README.md)), then run:

```sh
cargo build --release --locked
python3 fixtures/protocols/replay.py --out target/protocol-reports
git clone https://github.com/simplysabir/camshaft.git target/upstream-camshaft
git -C target/upstream-camshaft checkout --detach e5395233d04d5aa28317e913d22e65f0f684c52c
python3 benchmarks/camshaft/run.py target/upstream-camshaft > target/camshaft-results.json
diff -u benchmarks/camshaft/results.json target/camshaft-results.json
```

A benchmark-only loader callback captures ordered account snapshots (duplicates, signer/writable flags, Clock, Rent, instruction data, remaining CU) at each dispatch while verifying the transaction metadata matches an unwrapped run and snapshots match with tracing on/off. Output artifacts stay under `target/`.

# Camshaft frame comparison

Camshaft 1.0.0 runs one ELF and one instruction. We ran its released CLI source at commit `e5395233d04d5aa28317e913d22e65f0f684c52c` on every guest invocation from the 13 signed Agave 4.2.2 fixtures. Camshaft's own conformance suite targets Agave 4.4.1. [Upstream source and usage](https://github.com/simplysabir/camshaft/tree/e5395233d04d5aa28317e913d22e65f0f684c52c)

| Scope | Frames | Measured result |
| --- | ---: | --- |
| Isolated guest, 32 KiB heap | 30 | All matched stock VM and inclusive CU, including two denials and one budget exhaustion. |
| Isolated guest from the 64 KiB fixture | 3 | Hook, event, and close matched stock VM CU at 178, 127, and 7,872. Stock inclusive CU were 186, 135, and 7,880. Camshaft runs with a fixed 32 KiB heap. |
| Unavailable syscall | 29 | Twenty stopped at `sol_invoke_signed_rust`, nine at `sol_get_sysvar`. |
| Native invocation | 23 | System and Compute Budget run inside Agave. They have no guest ELF to pass to Camshaft. |

The 33 supported VM runs reproduced the frame's program logs, return bytes when logged, terminal reason, and local changes to owner, lamports, and account data. Across those runs, all 40,360 PCs that Camshaft executed matched the ordered prefix of Agave's register trace. The standalone P-Token size instruction matched the complete transaction's execution total of 183 CU and returned 165. Camshaft has no signed-transaction, fee, or multi-instruction rollback API. A successful isolated inner instruction can be rolled back by its parent. [Measured frames](results.json) · [Stock receipts and scope](../../fixtures/protocols/README.md)

The depth-four hook entered with 100 CU in the exhaustion case. Camshaft attributed 90 CU to the entrypoint at PC 404 and 10 to the callee at PC 169. The last charged PC was 225. Agave also recorded the pre-execution state at PC 226. The profiler's function rows agree on charged CU and retain that additional observation. The stock validator independently establishes the 100-CU total and failure. The function split comes from comparing the two profilers.

Camshaft charges a syscall's guest CALL to its syscall row. On P-Token's size query, Camshaft attributed 101 CU to `sol_set_return_data`. Our profiler counted the 1-CU guest CALL and the 100-CU host debit separately. The runner adds Camshaft's syscall rows to their immediate physical caller using upstream folded stacks. All 553 physical function rows across the 33 runs then agreed on self CU, inclusive CU, and call count.

An unsupported syscall still produces a CLI charge. On the denied Squads route, for example, Camshaft's VM logged 19,817 CU before stopping at its first CPI. Its CLI reported the full 400,000-CU entry budget after fault handling. Stock Agave reached the denying hook and charged 51,214 CU. The evidence labels unsupported frames and records both CLI numbers.

## Reproduce

Build the corpus ELFs and generate the signed fixtures as described in the [protocol replay instructions](../../fixtures/protocols/README.md). From the repository root, run:

```sh
cargo build --release --locked
python3 fixtures/protocols/replay.py --out target/protocol-reports
git clone https://github.com/simplysabir/camshaft.git target/upstream-camshaft
git -C target/upstream-camshaft checkout --detach e5395233d04d5aa28317e913d22e65f0f684c52c
python3 benchmarks/camshaft/run.py target/upstream-camshaft > target/camshaft-results.json
diff -u benchmarks/camshaft/results.json target/camshaft-results.json
```

The runner builds upstream with its lockfile and checks for edits to its tracked source. A benchmark-only Agave loader callback takes ordered account snapshots at each dispatch, including duplicates, signer and writable flags, Clock, Rent, instruction bytes, and the remaining budget. The callback forwards execution to Agave's loader. Capture must produce the same full transaction metadata as an unwrapped run and identical snapshots with register tracing on and off. The runner checks each deployed ELF against its recorded hash. It leaves the CLI inputs, reports, and folded stacks under the printed directory in `target/`.

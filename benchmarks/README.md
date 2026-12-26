# Profiler benchmarks

Head-to-head check on 13 signed transactions against stock Agave 4.2.2 (8 successes, 5 failures, including a depth-4 hook denial and a 100-CU budget exhaustion). [Stock receipts](../fixtures/protocols/agave-4.2.2.json)

| Metric | SVM Profiler | Pina 0.25.1 | svmScope 0.6.0 | Camshaft 1.0.0 |
| --- | --- | --- | --- | --- |
| Signed tx CU & outcome | 13/13 exact | Host matched 13/13; report counts guest insns | 13/13 exact | Single-ix only (P-Token matched 183 CU, ret 165) |
| Inclusive frame CU | 62/62 exact | No meter | 56/62 exact | 30/30 on 32 KiB frames (+3 VM-only on 64 KiB) |
| Exclusive frame CU | 50/50 exact | No meter | 47/50 exact | Leaves only |
| Guest instructions | 299,847 across 62 frames | 299,847 + 1,076 syscalls | Same trace lengths | 40,360 PCs across 33 frames matched Agave prefix |
| Function CU | Self, inclusive, calls, steps by entry PC | Per-function insn counts | Proportional estimates + labels | All 553 comparable rows matched after aligning `CALL` |

Stock Agave logs independently check 62 inclusive and 50 exclusive frames out of 85 invocations (native System/ComputeBudget instructions emit no VM meter line; inclusive includes heap setup). Per-function numbers are cross-checked against Camshaft's interpreter. [Stock methodology](../fixtures/protocols/README.md) · [Camshaft details](camshaft/README.md)

## Where the tools differ

- 64 KiB heaps: switching from 32 to 64 KiB adds 48 CU across 6 guest frames on the Squads route (8 CU/frame). svmScope missed 8 CU on all 6 inclusive rows and 3 checkable exclusive rows. Camshaft hardcodes a 32 KiB heap, so its 3 isolated leaves matched VM work only.
- Stripped programs: on P-Token's anonymous function at PC 6917, svmScope estimated 92 CU there and 90 CU in the entrypoint. Actual runtime cost was 142 CU at PC 6917 (42 guest + 100 for `sol_set_return_data`) and 41 CU in the entrypoint. [svmScope details](svmscope/README.md)
- Budget exhaustion: with a 51,450-CU limit, the depth-4 hook entered with 100 CU left. Camshaft's first 100 PCs matched Agave's trace in order (90 entrypoint, 10 callee); SVM Profiler matches that split and keeps the extra JIT observation at PC 226 with 0 guest CU. On a 205-input P-Token sweep, all 202 runs entering the VM matched Camshaft; the 3 runs with 0, 1, or 7 CU left for 8 CU of heap setup report the partial pre-entry debit. [Camshaft details](camshaft/README.md)
- DWARF source lines: across 4 external ELFs (15,880 distinct PCs), SVM Profiler matched LLVM's decoded line table at every PC (5,768 mapped, 10,112 unmapped). Pina reported 223 wrong file/lines, 40 lines on unmapped PCs, and missed 41 mapped PCs (while recovering all 62 leading instruction discriminators). [Pina details](pina/README.md)

## Per-fixture results

Tx CU matches stock Agave, SVM Profiler, and svmScope on every row. `svmScope` columns count exact matches over stock-checkable frames; `Pina steps` counts guest instruction visits; `Camshaft` counts completed or expected-failure guest frames (3 frames in `squads-heap-65536` matched VM work only).

| Fixture | Outcome | Tx CU | svmScope incl. | svmScope excl. | Pina steps | Camshaft |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `hook-denial` | Failure | 30,444 | 3/3 | 2/2 | 13,299 | 1/3 |
| `hook-success` | Success | 32,822 | 4/4 | 3/3 | 14,711 | 2/4 |
| `meteora-create-position-disabled` | Failure | 34,348 | 5/5 | 4/4 | 20,656 | 4/5 |
| `meteora-create-position` | Success | 47,520 | 8/8 | 7/7 | 29,352 | 7/8 |
| `p-token-account-size` | Success | 183 | 1/1 | 1/1 | 83 | 1/1 |
| `squads-heap-32768` | Success | 63,337 | 6/6 | 5/5 | 34,043 | 3/6 |
| `squads-heap-65536` | Success | 63,385 | 0/6 | 2/5 | 34,043 | 3/6 |
| `squads-limit-51450` | Failure | 51,450 | 4/4 | 3/3 | 26,433 | 1/4 |
| `squads-limit-64000` | Success | 63,487 | 6/6 | 5/5 | 34,043 | 3/6 |
| `squads-transfer-hook-denial` | Failure | 51,214 | 4/4 | 3/3 | 26,496 | 1/4 |
| `squads-transfer-hook-success` | Success | 63,187 | 6/6 | 5/5 | 34,043 | 3/6 |
| `squads-vault-ata-unfunded` | Failure | 25,220 | 3/3 | 2/2 | 12,306 | 1/3 |
| `squads-vault-ata` | Success | 38,806 | 6/6 | 5/5 | 20,339 | 3/6 |

## Reproduce

Build the corpus ELFs and signed fixtures first ([protocol corpus](../fixtures/protocols/README.md)), then run the individual adapters:

- [Pina](pina/README.md): reads stock LiteSVM register traces with matching ELFs.
- [svmScope](svmscope/README.md): replays signed wire bytes on Agave 4.2.1 (zeros rent epochs, skips sigverify/blockhash checks).
- [Camshaft](camshaft/README.md): runs isolated guest frames captured at entry (20/62 stopped on unsupported CPI syscalls, 9/62 on unsupported sysvar syscalls).

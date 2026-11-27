# Profiler accuracy on deep CPI and failed transactions

SVM Profiler and svmScope matched stock Agave 4.2.2 on transaction CU and outcome in all 13 cases. Five failed, including a depth-four policy denial and a hook that exhausted its last 100 CU. SVM Profiler matched every independently checkable invocation charge. The largest svmScope frame difference was 8 CU, the cost of setting up the larger heap for one invocation. [Stock receipts and signed inputs](../fixtures/protocols/agave-4.2.2.json)

| Measurement | SVM Profiler | Pina 0.25.1 | svmScope 0.6.0 | Camshaft 1.0.0 |
| --- | --- | --- | --- | --- |
| Signed transaction CU and outcome | 13/13 exact | Its trace host matched 13/13. Pina reports guest instructions. | 13/13 exact | Single-instruction runner. Its direct P-Token control matched 183 CU and returned 165. |
| Inclusive invocation CU | 62/62 exact | No meter in the trace report | 56/62 exact | 30/30 exact on supported standard-heap frames. Three additional frames matched the VM portion only. |
| Exclusive invocation CU | 50/50 exact | No meter in the trace report | 47/50 exact | Supported frames were leaves. No full caller with children completed. |
| Guest instructions | Retains all 299,847 register observations across 62 frames | Same 299,847 observations and 1,076 named syscall invocations | Same guest trace lengths, including the final over-budget observation | 40,360 executed PCs on 33 supported frames matched their Agave traces through the last funded step. |
| Physical function CU | Self, inclusive, calls and observed steps by entry PC | Per-function instruction counts | Proportional CU estimates and behavior labels | All 553 comparable function rows agreed with ours on self CU, inclusive CU and calls after aligning the syscall CALL convention. |

Stock logs let us check 62 inclusive and 50 exclusive charges across 85 invocations. Native System and Compute Budget instructions do not emit a VM meter line. An inclusive reading includes the frame's own heap setup. Exclusive coverage requires independently observable children. Stock does not publish per-PC or per-function CU. The function comparison uses Camshaft’s interpreter as an independent check. [Stock frame methodology](../fixtures/protocols/README.md) · [Camshaft method and evidence](camshaft/README.md)

## Where the tools differ

- **Larger heaps.** Moving from 32 to 64 KiB added 48 CU to the Squads route. Both transaction profilers saw all 48. svmScope missed 8 CU in each of six inclusive rows and three stock-checkable exclusive rows. Camshaft matched the VM work on three isolated leaves. Its fixed heap omits their setup charges.
- **Stripped programs.** svmScope identified the anonymous P-Token function at PC 6917 as setting return data. Its estimate was 92 CU there and 90 in the entrypoint. The measured split was 142 and 41. At PC 6917, 42 guest instructions and a 100-CU host call account for the full 142. SVM Profiler now shows each executed function entry, the syscalls observed there and the contributing source or PC groups. [svmScope results](svmscope/README.md)
- **Budget exhaustion.** With 51,450 CU available to the whole transaction, the deepest hook entered with 100 CU. Camshaft's first 100 instructions matched the Agave register trace in order. Our previous report kept those 100 CU in the runtime remainder. It now assigns 90 to the entrypoint and 10 to its callee, and preserves the extra Agave observation at PC 226 with zero guest CU. A separate P-Token sweep varied the budget across 205 inputs. All 202 that entered the VM agreed with Camshaft on the per-PC guest charges, host debit and outcome. The three remaining runs had 0, 1 or 7 CU available for 8 CU of heap setup. The report now shows the partial debit before guest entry. The stock receipt for the depth-four hook confirms the transaction total, failed instruction and rollback. [Camshaft results](camshaft/README.md)
- **Source locations.** Across four external ELFs, an audit of the linked DWARF line tables checked 15,880 distinct executed PCs. Our leaf file and line, including absent lines, agreed at every PC. Pina reported a different mapped location at 223 PCs, a line at 40 unmapped PCs, and no line at 41 mapped PCs. Pina also recovered the correct leading instruction discriminator bytes on all 62 guest frames. [Pina results and line-table methodology](pina/README.md)

## Transactions

The CU column is the value independently returned by stock Agave, SVM Profiler and svmScope. The two svmScope columns count exact readings over stock-observable frames. Pina steps are observed guest instructions. The last column counts Camshaft frames that completed or reached the same expected failure, out of all guest frames attempted. The three supported frames in the 64 KiB case reproduced VM work with Camshaft’s fixed 32 KiB heap.

| Fixture | Outcome | Transaction CU | svmScope inclusive | svmScope exclusive | Pina steps | Camshaft VM frames |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| hook-denial | Failure | 30,444 | 3/3 | 2/2 | 13,299 | 1/3 |
| hook-success | Success | 32,822 | 4/4 | 3/3 | 14,711 | 2/4 |
| meteora-create-position-disabled | Failure | 34,348 | 5/5 | 4/4 | 20,656 | 4/5 |
| meteora-create-position | Success | 47,520 | 8/8 | 7/7 | 29,352 | 7/8 |
| p-token-account-size | Success | 183 | 1/1 | 1/1 | 83 | 1/1 |
| squads-heap-32768 | Success | 63,337 | 6/6 | 5/5 | 34,043 | 3/6 |
| squads-heap-65536 | Success | 63,385 | 0/6 | 2/5 | 34,043 | 3/6 |
| squads-limit-51450 | Failure | 51,450 | 4/4 | 3/3 | 26,433 | 1/4 |
| squads-limit-64000 | Success | 63,487 | 6/6 | 5/5 | 34,043 | 3/6 |
| squads-transfer-hook-denial | Failure | 51,214 | 4/4 | 3/3 | 26,496 | 1/4 |
| squads-transfer-hook-success | Success | 63,187 | 6/6 | 5/5 | 34,043 | 3/6 |
| squads-vault-ata-unfunded | Failure | 25,220 | 3/3 | 2/2 | 12,306 | 1/3 |
| squads-vault-ata | Success | 38,806 | 6/6 | 5/5 | 20,339 | 3/6 |

## Reproduce

Start with the [corpus build and signed replay](../fixtures/protocols/README.md). Each adapter has a pinned version, commands and machine-readable per-frame results. Pina analyzes stock LiteSVM register traces with matching ELF files. svmScope replays the original signed bytes on its locked Agave 4.2.1 dependencies. Its fixture API normalizes rent epochs and disables signature and blockhash checking. For Camshaft we captured instruction data, account state at invocation entry, sysvars and remaining CU. Of its 62 isolated attempts, 20 stopped at an unsupported CPI syscall and nine at an unsupported sysvar syscall. [Pina](pina/README.md) · [svmScope](svmscope/README.md) · [Camshaft](camshaft/README.md)

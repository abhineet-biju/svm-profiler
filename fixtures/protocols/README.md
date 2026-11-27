# External program conformance on Agave 4.2.2

All 13 transactions had a **0 CU difference** between the profiler and a separate stock Agave 4.2.2 validator. Eight succeeded and five failed. Each pair executed the same signed wire bytes. Transaction status, fee, full execution logs, inner instructions and stack heights matched. The landed pre/post balances and confirmed account reads matched the embedded reference, including data, owner, executable flag and rent epoch for each watched account. The P-Token return-data case also matched the recorded program ID and return bytes.

| Workload | Depth | Outcome | Profiler CU | Stock CU |
| --- | ---: | --- | ---: | ---: |
| Meteora DAMM v2 opens a position | 2 | Success | 47,520 | 47,520 |
| Meteora DAMM v2 opens a position in a disabled pool | 2 | `PoolDisabled` (6003) | 34,348 | 34,348 |
| Squads vault funds an associated token account and reclaims rent | 3 | Success | 38,806 | 38,806 |
| Squads vault has insufficient funds for the ATA | 3 | System error 1 | 25,220 | 25,220 |
| Subscriptions pulls tokens through an allowed hook | 3 | Success | 32,822 | 32,822 |
| Subscriptions pulls tokens through a denying hook | 3 | `InvalidAccountOwner` | 30,444 | 30,444 |
| Squads executes the allowed Subscriptions transfer | 4 | Success | 63,187 | 63,187 |
| Squads executes the denied Subscriptions transfer | 4 | `InvalidAccountOwner` | 51,214 | 51,214 |
| Squads transfer with a 32 KiB heap request | 4 | Success | 63,337 | 63,337 |
| Squads transfer with a 64 KiB heap request | 4 | Success | 63,385 | 63,385 |
| Earlier SOL transfer, then Squads transfer with a 51,450-CU limit | 4 | Budget exhausted inside the hook | 51,450 | 51,450 |
| Same two transfers with a 64,000-CU limit | 4 | Success | 63,487 | 63,487 |
| P-Token returns a token account's size | 1 | Returns the integer 165 in eight bytes | 183 | 183 |

Depth counts the top-level invocation as one. The four-level route is Squads v4 → Solana Foundation Subscriptions → Token-2022 → the upstream example transfer hook. Inputs use public test identities and prepared local state. Program revisions, build flags, and ELF hashes are in the [Anchor fixture notes](anchor/README.md) and [Pinocchio fixture notes](pinocchio/README.md).

## What the comparisons establish

- **Frame costs.** The corpus contains 85 invocations. Stock logs independently confirmed the entry budget and inclusive CU of 62. They confirmed exclusive CU for 50, where every direct child also had a usable observation. Every available comparison matched. Native programs can omit a meter line. A VM fault can consume more budget after the runtime logs the VM result. The verifier records coverage per frame and stops using frame logs at the first truncation marker.
- **Heap costs.** The two heap fixtures differ only in the requested heap size. The 64 KiB heap adds 48 CU across six guest invocations. Agave charges 8 CU per additional started 32 KiB page before entering each VM. Its per-program log excludes that VM's own setup charge. Adding it to the raw log recovers the inclusive frame cost. Child charges are already included.
- **Failed CPI and rollback.** In the 51,450-CU fixture, the hook entered with 100 CU remaining and exhausted them. A 7,000-lamport transfer had already succeeded in an earlier instruction. After confirmation the recipient still had 2,000,000 lamports and the payer alone had changed, by the 5,000-lamport fee. The 64,000-CU control credited the recipient to 2,007,000 lamports. In the disabled-pool fixture, earlier successful inner operations also rolled back.
- **Bank context.** The active feature IDs and seeded account fingerprints matched. The temporary validator advanced its own slots and maintained its own clock and history sysvars. The embedded run verified the live test signature using its fresh blockhash with blockhash-age checking disabled locally. The snapshot lists the observed sysvar differences and which receipt fields were recorded. These tests measure local executions of the pinned programs.

The [machine-readable evidence](agave-4.2.2.json) includes signed transaction bytes and digests, account-change summaries, deployed ELF hashes, raw and adjusted frame meters, and the results of the individual checks. A separate local sweep across 365 compute limits on the two-transfer route produced six successes and 359 failures. Every total matched the uninstrumented embedded runtime and reconciled with the frame breakdown. The standalone comparison above covers the 13 listed cases.

## Replay the signed results offline

Build the four external ELFs following the fixture notes. Place each build under a separate directory in `target/external-builds`, retaining its `deploy/<name>.so` path. For example, the Meteora binary can be at `target/external-builds/damm/deploy/cp_amm.so`. A matching unstripped file at `sbpf-solana-solana/release/<name>.so` in the same build supplies symbols to the report. P-Token, Token-2022 and the ATA program are supplied by the pinned runtime.

```sh
cargo build --release --locked
python3 fixtures/protocols/replay.py
```

The script rebuilds each input from the saved signed bytes, checks the resulting profile against the recorded measurements, and writes an `index.html` linking the individual reports. Use `--out` to choose a new output directory.

## Repeat the independent validator experiment

On Linux with user and network namespaces enabled, run the following from the repository root. Use a stock `solana-test-validator` 4.2.2 executable. The harness creates temporary ledgers, signs using public local-test seeds, and sends the transactions to an isolated loopback validator. It exits nonzero for a discrepancy.

```bash
work=$(mktemp -d)
for limit in 51450 64000; do
  python3 fixtures/protocols/pinocchio/budget_case.py --limit "$limit" > "$work/limit-$limit.json"
done
for heap in 32768 65536; do
  python3 fixtures/protocols/pinocchio/budget_case.py --heap "$heap" > "$work/heap-$heap.json"
done

builds=target/external-builds
python3 -B scripts/validator-parity.py --commit --validator /path/to/solana-test-validator \
  --program "cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG=$builds/damm/deploy/cp_amm.so" \
  --program "SQDS4ep65T869zMMBKyuUq6aD6EgTu8psMjkvj52pCf=$builds/squads/deploy/squads_multisig_program.so" \
  --program "De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44=$builds/subscriptions/deploy/subscriptions_program.so" \
  --program "3qbR1eZRqXUWroWKKYhbDmR3FfqTHfqSU8zZSxtANzYh=$builds/hook/deploy/transfer_hook_example.so" \
  fixtures/protocols/anchor/*.json fixtures/protocols/pinocchio/*.json "$work"/*.json > "$work/landed.json"
```

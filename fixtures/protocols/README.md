# External protocol corpus (Agave 4.2.2)

Thirteen signed transactions verified against a stock Agave 4.2.2 validator: **0 CU difference** on all 13 (8 successes, 5 failures). Status, fee, full logs, inner instructions, stack heights, pre/post balances, watched post-accounts (data, owner, executable, rent epoch), and P-Token return data all matched. [Machine-readable evidence](agave-4.2.2.json)

| Workload | Depth | Outcome | Profiler CU | Stock CU |
| --- | ---: | --- | ---: | ---: |
| Meteora DAMM v2 opens a position | 2 | Success | 47,520 | 47,520 |
| Meteora DAMM v2 opens a position in a disabled pool | 2 | `PoolDisabled` (6003) | 34,348 | 34,348 |
| Squads vault funds an ATA and reclaims rent | 3 | Success | 38,806 | 38,806 |
| Squads vault has insufficient funds for the ATA | 3 | System error 1 | 25,220 | 25,220 |
| Subscriptions pulls tokens through an allowed hook | 3 | Success | 32,822 | 32,822 |
| Subscriptions pulls tokens through a denying hook | 3 | `InvalidAccountOwner` | 30,444 | 30,444 |
| Squads executes the allowed Subscriptions transfer | 4 | Success | 63,187 | 63,187 |
| Squads executes the denied Subscriptions transfer | 4 | `InvalidAccountOwner` | 51,214 | 51,214 |
| Squads transfer with a 32 KiB heap request | 4 | Success | 63,337 | 63,337 |
| Squads transfer with a 64 KiB heap request | 4 | Success | 63,385 | 63,385 |
| SOL transfer + Squads transfer with a 51,450-CU limit | 4 | Budget exhausted in hook | 51,450 | 51,450 |
| Same two transfers with a 64,000-CU limit | 4 | Success | 63,487 | 63,487 |
| P-Token returns a token account's size | 1 | Returns `165` (8 bytes) | 183 | 183 |

The depth-4 route is Squads v4 -> Solana Foundation Subscriptions -> Token-2022 -> example transfer hook. Build flags, commits, and ELF hashes are in [anchor/README.md](anchor/README.md) and [pinocchio/README.md](pinocchio/README.md).

## What this covers

- Frame meters: out of 85 invocations, stock logs independently confirmed 62 inclusive and 50 exclusive frame costs (100% match). Native frames can omit meter lines; frame-log checking stops at the first truncation marker.
- Heap setup: requesting 64 KiB instead of 32 KiB adds 48 CU across 6 guest invocations (8 CU per extra 32 KiB page before VM entry). Stock per-program logs omit the frame's own setup debit, so the verifier adds it back to match inclusive cost.
- Rollback on budget exhaustion: at 51,450 CU, the depth-4 hook enters with 100 CU left and runs out. The earlier 7,000-lamport transfer rolls back (recipient stays at 2,000,000 lamports; payer pays the 5,000-lamport fee), while the 64,000-CU control credits the recipient to 2,007,000 lamports. A 365-limit local sweep on this route (6 successes, 359 failures) reconciled on every run.
- Bank parity: active features and seeded account fingerprints matched; the standalone validator keeps its own clock/history sysvars, and the local replay verifies the live signature with blockhash-age checks disabled.

## Replay offline

Build the four external ELFs (see [anchor/README.md](anchor/README.md) and [pinocchio/README.md](pinocchio/README.md)) and place each under `target/external-builds/<name>/deploy/<prog>.so` (with optional unstripped symbols at `sbpf-solana-solana/release/<prog>.so`). P-Token, Token-2022, and ATA come from LiteSVM.

```sh
cargo build --release --locked
python3 fixtures/protocols/replay.py
```

Writes verified profiles and an `index.html` (pass `--out DIR` to pick the output directory).

## Re-run against stock `solana-test-validator` 4.2.2

Requires Linux user/network namespaces and a stock `solana-test-validator` 4.2.2 binary:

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

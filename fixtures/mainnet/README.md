# Finalized mainnet replays

Five signed mainnet transactions replayed offline against finalized RPC receipts. All 5 matched on CU, outcome, fee, logs, inner instructions, stack heights, resolved keys, and pre/post lamport balances. The two swaps also matched mint, raw amount, owner, and token program on all 34 pre/post token balance entries (none recorded return data). [Per-transaction results](results.json)

| Transaction | Slot / index | Depth | Outcome | On-chain CU | Replay CU |
| --- | --- | ---: | --- | ---: | ---: |
| [Light System proof commit](https://explorer.solana.com/tx/RUNWjzkQCV4WBiHCfAxAXF53o4HvdF3uFBtYU8HNBRRUJoC5DKtMNmRtM8awNduDZPVqcpYHRr62DhUbUYzKa9R) | 474581158 / 131 | 3 | Success | 171,043 | 171,043 |
| [Metaplex Bubblegum TransferV2](https://explorer.solana.com/tx/3ChcTzwZbJhTJYwDTWxCmJqYijjJh1yJHWvqdSBXfQRBN9NoENkNt1pFryiCzYFxbdcG8C9uAYANwKyKLkqMGsvm) | 474581697 / 282 | 3 | Success | 63,176 | 63,176 |
| [Nested Bubblegum TransferV2](https://explorer.solana.com/tx/2oSie4JENEqecvYUY948Vv72Fn59Jkk5z9riB5Lu1puYDyVuytYmpx1mP6Bg5BXHeUTyGunA2VyFnZefUxCU3JRS) | 474581697 / 350 | 4 | Success | 117,466 | 117,466 |
| [Titan via Orca and Raydium](https://explorer.solana.com/tx/5FzFLLPAMavQaFtfqjCn1kT7pANELSigPjQotfDg9KdYrqRbdRpNLxrZoxvH3ruMYpEykH1AjDvG3AcL7FpxRgoB) | 474582573 / 150 | 3 | Min output (`6008`) | 126,171 | 126,171 |
| [Jupiter via Raydium CLMM](https://explorer.solana.com/tx/3qbnJJTaUyt55McWJ5Ty9RsykGzCZvCjbgDzAUXK3EEBLdquUjmZ6fdYdWKEFbeqA5PQEUhp5SFDH6t9HuFh41iB) | 474584245 / 595 | 3 | Slippage (`6001`) | 56,680 | 56,680 |

Across 42 invocations, on-chain logs independently verified 28 inclusive and 25 exclusive frame costs (53/53 agreed; native invocations can omit meter lines).

## State reconstruction notes

- Light System (Pinocchio -> System + Account Compression): account snapshot taken 3 slots before execution across 1,174 intervening transactions with no writes to required accounts. The Light System ELF matches the [v2.3.0 release](https://github.com/Lightprotocol/light-protocol/releases/tag/light-system-program-v2.3.0) hash once trailing allocation padding is trimmed (replay uses the original padded bytes). [witness](light-commit-proof/witness.json)
- Bubblegum ([source](https://github.com/metaplex-foundation/mpl-bubblegum/blob/main/programs/bubblegum/program/src/lib.rs)): index 282 was the first writer after the parent slot. Replaying index 350 directly from the parent slot succeeds in 117,364 CU with mismatched logs and balances; chaining the 3 accounts committed by index 282 (including the Merkle tree) reproduces the exact 117,466-CU receipt. Zero-balance addresses are treated as absent, and the runtime supplies the Instructions sysvar. [index 282 witness](bubblegum-transfer/witness.json) · [index 350 witness](bubblegum-nested-transfer/witness.json)
- Jupiter (Raydium CLMM + P-Token): failed swap rolled back its writes, so accounts come from target slot close with no intervening writes through the program-data reads; payer prebalance is restored via the 6,167-lamport fee. Deployed P-Token matches its [verified build](https://verify.osec.io/status/TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA). [witness](jupiter-slippage/witness.json)
- Titan: same slot-close rollback method (5,001-lamport fee). One later tx marked the USDC mint writable but only ran legacy Token `TransferChecked` (reading decimals) with unchanged lamports. [witness](titan-min-output/witness.json) · [intervening tx](titan-min-output/mint-transfer.json)

Replays run on Agave 4.2.2 / LiteSVM 0.16.0 with 11 extra mainnet feature gates active at slot 474579742 (including account data direct mapping; see [feature-accounts.json.gz](feature-accounts.json.gz)). Clock uses the target slot, block time, and same-epoch fields from a finalized Clock read (Jupiter also matched an exact-slot read). Native builtins and unused sysvars come from the pinned runtime.

## Run offline

```sh
cargo build --release --locked
python3 -B fixtures/mainnet/replay.py --format text
python3 -B fixtures/mainnet/replay.py --out target/mainnet-reports > target/mainnet-results.json
diff -u fixtures/mainnet/results.json target/mainnet-results.json
```

`replay.py` checks SHA-256 digests of every archived fixture and signed wire tx, chains Bubblegum index 282 into index 350 via `export-post-accounts`, and fails on any receipt or frame mismatch.

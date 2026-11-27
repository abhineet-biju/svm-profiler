# Finalized mainnet transaction replays

Five original signed transactions matched their finalized Solana receipts on CU, outcome, fee, log sequence, inner instructions, stack heights, resolved keys and pre/post lamport balances. The two swaps also matched the mint, raw token amount, owner and token program on all 34 recorded pre/post token balance entries. None of the five receipts recorded return data. [Per-transaction results](results.json)

| Transaction | Slot / index | Depth | Outcome | On-chain CU | Replay CU |
| --- | --- | ---: | --- | ---: | ---: |
| [Light System proof commit](https://explorer.solana.com/tx/RUNWjzkQCV4WBiHCfAxAXF53o4HvdF3uFBtYU8HNBRRUJoC5DKtMNmRtM8awNduDZPVqcpYHRr62DhUbUYzKa9R) | 474581158 / 131 | 3 | Success | 171,043 | 171,043 |
| [Metaplex Bubblegum TransferV2](https://explorer.solana.com/tx/3ChcTzwZbJhTJYwDTWxCmJqYijjJh1yJHWvqdSBXfQRBN9NoENkNt1pFryiCzYFxbdcG8C9uAYANwKyKLkqMGsvm) | 474581697 / 282 | 3 | Success | 63,176 | 63,176 |
| [Nested Bubblegum TransferV2](https://explorer.solana.com/tx/2oSie4JENEqecvYUY948Vv72Fn59Jkk5z9riB5Lu1puYDyVuytYmpx1mP6Bg5BXHeUTyGunA2VyFnZefUxCU3JRS) | 474581697 / 350 | 4 | Success | 117,466 | 117,466 |
| [Titan via Orca and Raydium](https://explorer.solana.com/tx/5FzFLLPAMavQaFtfqjCn1kT7pANELSigPjQotfDg9KdYrqRbdRpNLxrZoxvH3ruMYpEykH1AjDvG3AcL7FpxRgoB) | 474582573 / 150 | 3 | Minimum output, custom 6008 | 126,171 | 126,171 |
| [Jupiter via Raydium CLMM](https://explorer.solana.com/tx/3qbnJJTaUyt55McWJ5Ty9RsykGzCZvCjbgDzAUXK3EEBLdquUjmZ6fdYdWKEFbeqA5PQEUhp5SFDH6t9HuFh41iB) | 474584245 / 595 | 3 | Slippage, custom 6001 | 56,680 | 56,680 |

The profiler captured 42 invocations. The on-chain logs independently established inclusive CU for 28 and exclusive CU for 25. All 53 measurements agreed. Native invocations can omit meter lines. A parent’s exclusive CU can be checked when the receipt establishes the costs of its children.

## How the historical account state was established

- **Light System.** The caller invoked the Pinocchio Light System Program, which called the native System Program and Account Compression. The account snapshot preceded execution by three slots. The finalized block prefixes contained 1,174 transactions and no intervening writes to required accounts. Separate address histories covered earlier reads of the upgradeable programs’ backing accounts. The Light System ELF matched the v2.3.0 release hash after removing trailing allocation padding. The replay used the original padded program bytes. [Account evidence](light-commit-proof/witness.json) · [Light Protocol release](https://github.com/Lightprotocol/light-protocol/releases/tag/light-system-program-v2.3.0)
- **Bubblegum.** The Anchor transfer at index 282 was the first writer to the relevant accounts after the observed parent slot. At index 350, the parent-slot input still ran successfully, but consumed **117,364 CU**, and its inner-instruction bytes, logs and balances differed. The only earlier writer to the second transaction’s inputs was index 282. Its three committed accounts, including the Merkle tree, yielded the exact receipt at index 350. Ordinary addresses with zero receipt prebalance were treated as absent. The Instructions sysvar was supplied by the runtime. [First transfer evidence](bubblegum-transfer/witness.json) · [Same-block dependency](bubblegum-nested-transfer/witness.json) · [Bubblegum program source](https://github.com/metaplex-foundation/mpl-bubblegum/blob/main/programs/bubblegum/program/src/lib.rs)
- **Jupiter.** The transaction failed after calling Raydium CLMM and the deployed P-Token program. Accounts were observed at the close of the target’s own finalized slot. The later block suffix through the backing-program reads contained no applicable writes or rewards. The ordinary recent-blockhash transaction rolled back its writes. Reconstructing its payer’s prebalance used the recorded 6,167-lamport fee, so that particular balance check depends on the receipt. The deployed P-Token hash matched its verified build. [Rollback evidence](jupiter-slippage/witness.json) · [P-Token build attestation](https://verify.osec.io/status/TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA)
- **Titan.** This failed ordinary swap used the same rollback method with a 5,001-lamport fee. Its proof requires one additional inference. A later transaction declared the USDC mint writable. Its only invocation of the mint’s owner was a legacy Token `TransferChecked` that read the mint’s decimals. The mint’s lamport balance also stayed constant. The observed mint and program hashes are recorded with the intervening transaction. [Titan evidence](titan-min-output/witness.json) · [Intervening transaction](titan-min-output/mint-transfer.json)

The replay uses Agave 4.2.2 and LiteSVM 0.16.0. A finalized mainnet feature-account read at slot 474579742 identified 11 additional supported gates that were already active before these transactions, including account data direct mapping. Their activation slots are in each fixture. Other cluster gates fall outside the pinned feature catalog. The Clock uses the target slot, its block time and same-epoch fields from a finalized Clock read. The Jupiter Clock also matched an exact-slot read. Native builtins, unused bank sysvars and validator internals are supplied by the pinned runtime. The comparison establishes agreement on the recorded fields for these executions. [Finalized feature-account response](feature-accounts.json.gz)

## Replay offline

From the repository root, build the profiler and run the saved corpus. The archive contains ordinary JSON fixtures with full account and program bytes. The receipt and witness for each transaction remain readable separately. The driver checks SHA-256 of each archived fixture and signed wire, applies the Bubblegum predecessor through the CLI, then runs the receipt and frame comparisons.

```sh
cargo build --release --locked
python3 -B fixtures/mainnet/replay.py --format text
python3 -B fixtures/mainnet/replay.py --out target/mainnet-reports > target/mainnet-results.json
diff -u fixtures/mainnet/results.json target/mainnet-results.json
```

The terminal table shows the landed outcome, deepest CPI level, and replay CU minus receipt CU. A `Failed` row means the replay reproduced the transaction’s on-chain failure. A receipt or frame mismatch exits with an error before printing a verified table. The default output is JSON.

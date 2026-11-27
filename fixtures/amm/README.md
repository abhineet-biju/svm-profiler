# AMM swap fixtures

Both fixtures start with two funded pool vaults and existing trader accounts. They swap 100,000 base units in the A-to-B direction. The deployed programs have different account layouts and CPI paths, so results are specific to each implementation.

| Fixture | Transaction CU | Program self CU | Child invocations |
| --- | ---: | ---: | --- |
| `anchor-swap.json` | 28,593 | 28,383 | Two checked SPL Token transfers |
| `pinocchio-swap.json` | 20,466 | 7,138 | Two idempotent ATA calls and two SPL Token transfers |

The test builds used Solana cargo-build-sbf 3.1.10, platform-tools v1.57, and the upstream lockfiles. From the profiler checkout:

```sh
work=$(mktemp -d)
git clone https://github.com/abhineet-biju/anchor-amm "$work/anchor"
git -C "$work/anchor" checkout --detach c4854dc74001b08c510472f88f10d6556424fb1b
git clone https://github.com/abhineet-biju/pinocchio-amm "$work/pinocchio"
git -C "$work/pinocchio" checkout --detach ea8a8f4cab214958327906ebefea1cc941e4114a

for program in anchor pinocchio; do
  (cd "$work/$program" && CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none \
    cargo build-sbf --tools-version v1.57 --debug -- --locked)
done

anchor_id=CNKWbEdckorAEQJVoDnC5HNLgsqGsotqMnCbV9h4jVne
pinocchio_id=GGZzCxQb9D7v84Ai1WkQgeqRx79j8pRZfk8yQmF3Jvqo
cargo run --release --locked -- profile fixtures/amm/anchor-swap.json \
  --program "$anchor_id=$work/anchor/target/deploy/anchor_amm.so" \
  --symbols "$anchor_id=$work/anchor/target/sbpf-solana-solana/release/anchor_amm.so"
cargo run --release --locked -- profile fixtures/amm/pinocchio-swap.json \
  --program "$pinocchio_id=$work/pinocchio/target/deploy/pinocchio_amm.so" \
  --symbols "$pinocchio_id=$work/pinocchio/target/sbpf-solana-solana/release/pinocchio_amm.so"
```

## Independent validator check

On Linux with user network namespaces, Python 3, iproute2 and util-linux, the harness starts a temporary loopback Agave 4.2.2 validator per fixture, imports the program accounts, aligns the active features, and simulates the transaction. It checks CU, status, logs and all nine supplied post-accounts. The simulation replaces the recent blockhash and disables signature verification for the synthetic fixtures. The two test banks had different Clock, EpochRewards, EpochSchedule, Fees, RecentBlockhashes, SlotHashes, SlotHistory and StakeHistory data or availability. These swaps produced the same outputs under those conditions.

```sh
python3 scripts/validator-parity.py \
  --validator /path/to/4.2.2/solana-test-validator \
  --program "$anchor_id=$work/anchor/target/deploy/anchor_amm.so" \
  --program "$pinocchio_id=$work/pinocchio/target/deploy/pinocchio_amm.so" \
  fixtures/amm/anchor-swap.json fixtures/amm/pinocchio-swap.json
```

The [recorded run](parity.json) matched status, CU, logs and the lamports, owner, executable flag, rent epoch and data hash of each supplied account. Set `--port` to choose a free range for the temporary validator.

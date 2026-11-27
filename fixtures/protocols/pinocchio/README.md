# Solana Foundation Subscriptions

These fixtures execute a fixed delegation in the Solana Foundation's Pinocchio payments program. Both transfer 10,000,000 base units through Token-2022. The mint's transfer hook checks the initiating delegate against its policy account.

| Fixture | Expected outcome |
| --- | --- |
| `hook-success.json` | Token-2022 invokes the hook at depth 3. The hook increments its counter, the token balances change, and Subscriptions emits an event through a self-CPI. |
| `hook-denial.json` | The hook returns `InvalidAccountOwner` at depth 3. The error propagates to the top-level program and the transaction rolls back. |

The inputs come from the upstream `allowed_initiator_can_pull` and `initiator_outside_the_policy_cannot_pull` tests. The program and its example hook are unmodified. We captured each test immediately before submission, using public deterministic identities for the delegator and delegatee and a fixed delegation expiry of 2100-01-01 UTC. The instruction and all starting accounts match between fixtures except for the allowed address stored by the hook. The delegatee pays the fee and signs using public fixture seed `[1; 32]`. The counter hook is the upstream integration-test program. These executions use synthetic accounts. [Upstream scenarios](https://github.com/solana-foundation/subscriptions/blob/973ffd2f9b7bcbeb9d3f33685a222b4470cbeff8/tests/integration-tests/src/test_transfer_context.rs) · [Pinocchio program manifest](https://github.com/solana-foundation/subscriptions/blob/973ffd2f9b7bcbeb9d3f33685a222b4470cbeff8/program/Cargo.toml) · [Hook implementation](https://github.com/solana-foundation/subscriptions/blob/973ffd2f9b7bcbeb9d3f33685a222b4470cbeff8/tests/transfer-hook-example/src/lib.rs)

## Build and run

The test ELFs were built with `cargo-build-sbf` 3.1.10, platform-tools v1.57 and the checked-in lockfiles.

```sh
work=$(mktemp -d)
git clone https://github.com/solana-foundation/subscriptions.git "$work/subscriptions"
git -C "$work/subscriptions" checkout --detach 973ffd2f9b7bcbeb9d3f33685a222b4470cbeff8

for pkg in program tests/transfer-hook-example; do
  (cd "$work/subscriptions/$pkg" && CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none \
    cargo build-sbf --tools-version v1.57 --debug -- --locked)
done

subscriptions="De1egAFMkMWZSN5rYXRj9CAdheBamobVNubTsi9avR44=$work/subscriptions/target/deploy/subscriptions_program.so"
hook="3qbR1eZRqXUWroWKKYhbDmR3FfqTHfqSU8zZSxtANzYh=$work/subscriptions/tests/transfer-hook-example/target/deploy/transfer_hook_example.so"
cargo run --release --locked -- profile fixtures/protocols/pinocchio/hook-success.json \
  --program "$subscriptions" --program "$hook"
```

| Release ELF | SHA-256 in the measured run |
| --- | --- |
| `subscriptions_program.so` | `c9f207953dbebc301dc13c127195218c265b1edf7ed745edc512bea5481dbf24` |
| `transfer_hook_example.so` | `a255b079d07569d5169baeb1637ca3bb6395fa537fe5e0ceed017ec2292f0988` |

## Exhaustion inside a hook

The [budget case generator](budget_case.py) prepends a compute-budget instruction and a 7,000-lamport System transfer to the [approved Squads vault fixture](../anchor/squads-transfer-hook-success.json). The transfer goes to a dedicated observer wallet with a starting balance of 2,000,000 lamports.

```sh
python3 fixtures/protocols/pinocchio/budget_case.py > "$work/budget.json"
python3 fixtures/protocols/pinocchio/budget_case.py --limit 64000 > "$work/control.json"
```

Supply the Squads, Subscriptions, and hook ELF overrides when profiling either file. On the measured builds, the 51,450-CU limit leaves exactly 100 CU when the depth-four hook enters. The hook exhausts the budget, the earlier System transfer rolls back, and the fee is charged. The 64,000-CU control completes in 63,487 CU and leaves the observer with 2,007,000 lamports.

To measure heap provisioning instead, pass `--heap 32768` or `--heap 65536`. Both cases prepend a single `RequestHeapFrame` instruction to the original vault transaction. The 32 KiB heap consumes 63,337 CU. With a 64 KiB heap the same transaction consumes 63,385 CU, an additional 8 CU for each of six sBPF invocations.

## P-Token return data

`p-token-account-size.json` queries an initialized legacy SPL mint using `GetAccountDataSize`. It uses the `pinocchio_token_program.so` included with LiteSVM 0.16.0 under the active P-Token replacement feature. The standalone validator receives the same ELF (SHA-256 `53e587eee80c786bcfba1450397d92179a0f01def776d19fb4ddf690d64431cc`). The embedded run and confirmed Agave receipt both used 183 CU and returned the token account size of 165 as an eight-byte little-endian integer. This fixture runs without an ELF override.

```sh
cargo run --release --locked -- profile fixtures/protocols/pinocchio/p-token-account-size.json
```

# Pinocchio protocol fixtures

Fixtures for Solana Foundation Subscriptions (Pinocchio payments program + Token-2022 transfer hook) and P-Token.

## Subscriptions transfer hook

Both fixtures transfer 10,000,000 base units through Token-2022, captured from upstream `allowed_initiator_can_pull` and `initiator_outside_the_policy_cannot_pull` with deterministic identities, expiry `2100-01-01 UTC`, and delegatee/payer seed `[1; 32]`. They differ only in the allowed address stored by the hook. [Upstream tests](https://github.com/solana-foundation/subscriptions/blob/973ffd2f9b7bcbeb9d3f33685a222b4470cbeff8/tests/integration-tests/src/test_transfer_context.rs) · [Program Cargo.toml](https://github.com/solana-foundation/subscriptions/blob/973ffd2f9b7bcbeb9d3f33685a222b4470cbeff8/program/Cargo.toml) · [Hook source](https://github.com/solana-foundation/subscriptions/blob/973ffd2f9b7bcbeb9d3f33685a222b4470cbeff8/tests/transfer-hook-example/src/lib.rs)

| Fixture | Outcome |
| --- | --- |
| `hook-success.json` | Token-2022 invokes the hook at depth 3; hook increments its counter, balances update, Subscriptions emits an event via self-CPI. |
| `hook-denial.json` | Hook returns `InvalidAccountOwner` at depth 3; error propagates and transaction rolls back. |

### Build and run

Built with `cargo-build-sbf` 3.1.10 and platform-tools `v1.57`:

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

| Release ELF | Tested SHA-256 |
| --- | --- |
| `subscriptions_program.so` | `c9f207953dbebc301dc13c127195218c265b1edf7ed745edc512bea5481dbf24` |
| `transfer_hook_example.so` | `a255b079d07569d5169baeb1637ca3bb6395fa537fe5e0ceed017ec2292f0988` |

## Budget exhaustion and heap cases

[budget_case.py](budget_case.py) prepends a compute-budget instruction and a 7,000-lamport System transfer (to an observer wallet starting at 2,000,000 lamports) to [squads-transfer-hook-success.json](../anchor/squads-transfer-hook-success.json):

```sh
python3 fixtures/protocols/pinocchio/budget_case.py > "$work/budget.json"
python3 fixtures/protocols/pinocchio/budget_case.py --limit 64000 > "$work/control.json"
```

Pass the Squads, Subscriptions, and hook `--program` overrides when profiling:
- Default 51,450-CU limit: depth-4 hook enters with 100 CU left and exhausts it, rolling back the 7,000-lamport transfer while keeping the fee.
- 64,000-CU control: completes in 63,487 CU; observer ends at 2,007,000 lamports.
- Heap sizing (`--heap 32768` vs. `--heap 65536`, prepending `RequestHeapFrame`): 63,337 CU vs. 63,385 CU (+8 CU for each of 6 sBPF invocations).

## P-Token return data

`p-token-account-size.json` runs `GetAccountDataSize` on a legacy SPL mint using LiteSVM 0.16.0's bundled `pinocchio_token_program.so` (SHA-256 `53e587eee80c786bcfba1450397d92179a0f01def776d19fb4ddf690d64431cc`). Consumes 183 CU and returns `165` (8-byte little-endian). Runs with no `--program` override:

```sh
cargo run --release --locked -- profile fixtures/protocols/pinocchio/p-token-account-size.json
```

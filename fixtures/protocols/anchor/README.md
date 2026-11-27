# Anchor protocol fixtures

These transactions exercise two independently maintained Anchor programs on a local bank. They use public test signers and prepared accounts. The bank inputs can be inspected and replayed offline.

| Fixture | Operation |
| --- | --- |
| `meteora-create-position.json` | Open a Meteora DAMM v2 position. Anchor initializes the position NFT mint and token account before the program writes metadata, mints one token and emits its event through CPI. |
| `meteora-create-position-disabled.json` | The same instruction against a disabled pool. It returns `PoolDisabled` (6003) after seven inner invocations have succeeded. |
| `squads-vault-ata.json` | Execute a Squads v4 vault proposal that pays for an associated token account. The ATA program invokes the System and Token programs. A second top-level instruction reclaims rent for the executed proposal and transaction. |
| `squads-vault-ata-unfunded.json` | The vault starts with 1,000,000 lamports. The System Program rejects the ATA creation for insufficient funds. The rent-reclamation instruction is skipped. |
| `squads-transfer-hook-success.json` | An approved Squads proposal executes the Pinocchio Subscriptions transfer. Token-2022 invokes the SPL example hook at depth four. The final instruction reclaims rent. |
| `squads-transfer-hook-denial.json` | The same proposal with the hook policy from the upstream denial case. The hook's `InvalidAccountOwner` propagates through Token-2022, Subscriptions and Squads. |

Meteora's enabled pool payload is its upstream `pool_account.bin` compatibility vector. The disabled variant changes the `pool_status` byte from zero to one at offset 481, including the discriminator. The NFT mint uses public seed `[2; 32]`. The payer for all six fixtures uses `[1; 32]`. [Pool fixture and source](https://github.com/MeteoraAg/damm-v2/blob/5398b5c7c534de014091132da37c6478cce671a8/programs/cp-amm/src/tests/test_layout.rs) · [Position handler](https://github.com/MeteoraAg/damm-v2/blob/5398b5c7c534de014091132da37c6478cce671a8/programs/cp-amm/src/instructions/ix_create_position.rs)

The Squads snapshots model a one-member multisig with threshold one, approved proposal index one, vault index zero and an enabled rent collector. These are serialized test accounts. The close instruction removes the executed proposal's bank-dependent timestamp from the final state. The combined fixtures store the transfer and account state from the [Pinocchio cases](../pinocchio). [Squads vault execution](https://github.com/Squads-Protocol/v4/blob/3a39735d0c56249bf2ce4b16b3229d7be87ad55f/programs/squads_multisig_program/src/instructions/vault_transaction_execute.rs)

## Build the executables

Use `cargo-build-sbf` 3.1.10 in a disposable development environment. Its SDK installer can change rustup toolchain registrations. Build the pinned checkouts with their committed Cargo lockfiles.

```sh
git clone https://github.com/MeteoraAg/damm-v2.git
git -C damm-v2 checkout --detach 5398b5c7c534de014091132da37c6478cce671a8
(cd damm-v2 && cargo build-sbf --tools-version v1.52 \
    --manifest-path programs/cp-amm/Cargo.toml -- --locked)

git clone https://github.com/Squads-Protocol/v4.git squads-v4
git -C squads-v4 checkout --detach 3a39735d0c56249bf2ce4b16b3229d7be87ad55f
(cd squads-v4 && CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none \
    cargo build-sbf --tools-version v1.57 --debug \
    --manifest-path programs/squads_multisig_program/Cargo.toml -- --locked)
```

| Deployment artifact | Address | Tested ELF SHA-256 |
| --- | --- | --- |
| `damm-v2/target/deploy/cp_amm.so` | `cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG` | `ca7a32627e284798de74eab2c8c3fe5c904c02b282f93a3314d5ad5bc92e5a67` |
| `squads-v4/target/deploy/squads_multisig_program.so` | `SQDS4ep65T869zMMBKyuUq6aD6EgTu8psMjkvj52pCf` | `6378ea286aa4f9a9766f8ae38f7fbc56d9e05846d2e9ce84cc80b6b31e373a48` |

Pass the ELF with `--program ADDRESS=PATH` when profiling or running validator parity. The Squads transfer-hook fixtures also require the two [Pinocchio executables](../pinocchio).

# Anchor protocol fixtures

Local fixtures for Meteora DAMM v2 and Squads v4 using public test signers (payer seed `[1; 32]`, Meteora NFT mint seed `[2; 32]`).

| Fixture | Scenario |
| --- | --- |
| `meteora-create-position.json` | Open a DAMM v2 position: initializes NFT mint and token account, writes metadata, mints 1 token, emits event via CPI. |
| `meteora-create-position-disabled.json` | Same instruction on a disabled pool (`pool_status` set to `1` at offset 481); returns `PoolDisabled` (`6003`) after 7 successful inner calls. |
| `squads-vault-ata.json` | Squads v4 proposal creates an ATA (ATA -> System + Token), then a second top-level instruction reclaims rent for the executed proposal/transaction. |
| `squads-vault-ata-unfunded.json` | Vault starts with 1,000,000 lamports; System rejects ATA funding and skips rent reclamation. |
| `squads-transfer-hook-success.json` | Squads proposal executes the Pinocchio Subscriptions transfer (Token-2022 -> example hook at depth 4), then reclaims rent. |
| `squads-transfer-hook-denial.json` | Same proposal with the hook's denial policy; `InvalidAccountOwner` propagates back through Token-2022, Subscriptions, and Squads. |

Meteora uses upstream `pool_account.bin` ([test_layout.rs](https://github.com/MeteoraAg/damm-v2/blob/5398b5c7c534de014091132da37c6478cce671a8/programs/cp-amm/src/tests/test_layout.rs) · [ix_create_position.rs](https://github.com/MeteoraAg/damm-v2/blob/5398b5c7c534de014091132da37c6478cce671a8/programs/cp-amm/src/instructions/ix_create_position.rs)). Squads uses a 1-member, threshold-1 multisig (proposal 1, vault 0, rent collector enabled; [vault_transaction_execute.rs](https://github.com/Squads-Protocol/v4/blob/3a39735d0c56249bf2ce4b16b3229d7be87ad55f/programs/squads_multisig_program/src/instructions/vault_transaction_execute.rs)); the close instruction removes the bank-dependent timestamp from post-state. The two transfer-hook fixtures also need the [Pinocchio ELFs](../pinocchio).

## Build

Use `cargo-build-sbf` 3.1.10 (in a disposable environment, since its SDK installer can change rustup toolchains):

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

| ELF | Program ID | Tested SHA-256 |
| --- | --- | --- |
| `damm-v2/target/deploy/cp_amm.so` | `cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG` | `ca7a32627e284798de74eab2c8c3fe5c904c02b282f93a3314d5ad5bc92e5a67` |
| `squads-v4/target/deploy/squads_multisig_program.so` | `SQDS4ep65T869zMMBKyuUq6aD6EgTu8psMjkvj52pCf` | `6378ea286aa4f9a9766f8ae38f7fbc56d9e05846d2e9ce84cc80b6b31e373a48` |

Pass ELFs with `--program ADDRESS=PATH` when profiling or running validator parity.

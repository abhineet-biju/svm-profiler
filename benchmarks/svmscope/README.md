# svmScope benchmark

Replays all 13 signed corpus transactions through [svmScope 0.6.0](https://github.com/alizeeshan1234/svmScope/blob/0e3b941db4802756542bf249db0ed3bc8fadfe20/src/profile.rs) (Agave 4.2.1). All 13 totals, errors, and logs matched stock Agave 4.2.2; its step debugger located the innermost failure in all 5 failed cases and represented all 85 invocations (plus a trailing unexecuted instruction in 3 failed txs).

| Metric | Exact / stock-checkable | Max diff |
| --- | ---: | ---: |
| Transaction CU | 13 / 13 | 0 CU |
| Inclusive frame CU (step debugger) | 56 / 62 | 8 CU |
| Exclusive frame CU (compute profiler) | 47 / 50 | 8 CU |

## Discrepancies

- 64 KiB heap: all 9 frame mismatches occur in the 64 KiB heap fixture, where svmScope drops the 8 CU heap setup debit per frame.
- Native child calls: on Meteora's success case, svmScope put 35,993 CU on the parent; SVM Profiler measured 35,393 CU on the parent plus 4 x 150 CU on System Program calls (frames with native children are left unscored against stock since stock logs omit native CU).
- Stripped functions and PDA lookups: on P-Token PC 6917 ("sets return data"), svmScope estimated 92 CU vs. 90 CU in the entrypoint; actual runtime cost was 142 CU (42 guest + 100 syscall) vs. 41 CU. On Squads' 3 Token-2022 PDA lookups, svmScope's base-cost estimate was 4,500 CU vs. 10,500 CU measured.
- Indirect calls (`callx`): on `meteora-create-position-disabled` frame 0, Agave jumped from `callx` at PC 160763 to PC 4211 (`<String as core::fmt::Write>::write_str`, PCs 4211-4234, 24 insns). svmScope attributed all 24 instructions to PC 3784 (`BuildHasher::hash_one`, PCs 3784-4123, 0 observations). SVM Profiler attributed them to PC 4211.

## Reproduce

Materialize the [13 signed inputs](../../fixtures/protocols/README.md) under `target/protocol-reports`, then run:

```sh
git clone https://github.com/alizeeshan1234/svmScope.git target/svmscope-upstream
git -C target/svmscope-upstream checkout --detach 0e3b941db4802756542bf249db0ed3bc8fadfe20
cp benchmarks/svmscope/driver.rs target/svmscope-upstream/examples/compare_profiles.rs
export CARGO_TARGET_DIR="$PWD/target/head-to-head/svmscope"
cargo build --locked --manifest-path target/svmscope-upstream/Cargo.toml --features single-run-trace --example compare_profiles
python3 benchmarks/svmscope/run.py --driver "$CARGO_TARGET_DIR/debug/examples/compare_profiles" > target/head-to-head/svmscope-result.json
```

The driver calls `Replay::profile` and `Replay::trace` ([upstream replay](https://github.com/alizeeshan1234/svmScope/blob/0e3b941db4802756542bf249db0ed3bc8fadfe20/src/replay.rs)), validates wire/ELF hashes, and supplies the reference clock. Upstream disables sigverify/blockhash checks and zeros rent epochs on data accounts (normalizing 32 entries). Default and `single-run-trace` modes produced identical numbers.

Inspect the Meteora indirect call directly (`.text` starts at `0x120`, 8 bytes/PC; symbols at `0x7760` and `0x84b8`):

```sh
cargo run --quiet --locked --example camshaft-inputs -- target/protocol-reports/meteora-create-position-disabled.json target/meteora-audit-elf > target/meteora-audit.json
jq '.pcs["0"] | {targets: [range(length - 1) as $i | select(.[$i] == 160763) | .[$i+1]], write_str: map(select(. >= 4211 and . < 4235)) | length, hash_one: map(select(. >= 3784 and . < 4124)) | length}' target/meteora-audit.json
llvm-nm -nCS target/external-builds/damm/sbpf-solana-solana/release/cp_amm.so | grep -E '^0*(7760|84b8) '
jq '.frames[-1].functions[] | select(.pc == 4211 or .pc == 3784) | [.pc,.self_insns]' target/head-to-head/svmscope-raw/meteora-create-position-disabled.json
```

[Results](results.json) (stock frame IDs; `null` = unexecuted trailing ix; `failed_step` indexes `steps`; `instructions` includes the final over-budget observation; raw dumps go to `target/head-to-head/svmscope-raw`) · [Stock evidence](../../fixtures/protocols/agave-4.2.2.json)

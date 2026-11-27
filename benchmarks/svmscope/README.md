# svmScope on the signed Agave corpus

All 13 transaction totals, statuses and errors matched stock Agave 4.2.2. All 13 log sequences matched the embedded logs previously checked against stock. svmScope's step debugger located the innermost failure in all five failed transactions. It represented all 85 executed invocations with the correct program, depth and status, and included a trailing unexecuted instruction in each of three failed transactions.

| Measurement | Exact / stock-observable | Largest difference |
| --- | ---: | ---: |
| Transaction CU | 13 / 13 | 0 CU |
| Inclusive invocation CU, step debugger | 56 / 62 | 8 CU |
| Exclusive invocation CU, compute profiler | 47 / 50 | 8 CU |

All nine frame mismatches occurred with a 64 KiB heap. Each affected reading excludes the frame's 8 CU heap charge. For frames with native children, stock does not print the child's CU, so the benchmark leaves those exclusive comparisons unscored. In Meteora's success case, svmScope attributed 35,993 CU to the parent. Our meter attributed 35,393 CU there and 150 CU to each of four System Program calls.

svmScope labeled P-Token's stripped function at PC 6917 “sets return data.” Its proportional estimate assigned the function 92 CU and the entrypoint 90 CU. The runtime charged 42 guest CU and 100 CU for the return-data syscall in that function, plus 41 guest CU in the entrypoint. svmScope also labeled two anonymous Token-2022 functions “PDA derivation.” Its documented base-cost estimate for three PDA lookups on the Squads success route was 4,500 CU. Our syscall meter recorded 10,500 CU. [Upstream profiler](https://github.com/alizeeshan1234/svmScope/blob/0e3b941db4802756542bf249db0ed3bc8fadfe20/src/profile.rs)

Meteora's disabled-pool transaction exposed an indirect-call attribution error. In frame 0, Agave's register trace went from `callx` at PC 160763 to PC 4211. The matching ELF identifies PCs 4211–4234 as `<String as core::fmt::Write>::write_str`. Agave observed 24 instructions in that range. svmScope assigned all 24 to function PC 3784. Its ELF range, PCs 3784–4123 in `BuildHasher::hash_one`, had zero observations. Our function report assigned the 24 to PC 4211.

## Reproduce

Start in the profiler repository. Materialize the [13 exact-wire inputs](../../fixtures/protocols/README.md) under `target/protocol-reports`, with the release profiler binary and protocol ELFs in place.

```sh
git clone https://github.com/alizeeshan1234/svmScope.git target/svmscope-upstream
git -C target/svmscope-upstream checkout --detach 0e3b941db4802756542bf249db0ed3bc8fadfe20
cp benchmarks/svmscope/driver.rs target/svmscope-upstream/examples/compare_profiles.rs
export CARGO_TARGET_DIR="$PWD/target/head-to-head/svmscope"
cargo build --locked --manifest-path target/svmscope-upstream/Cargo.toml --features single-run-trace --example compare_profiles
python3 benchmarks/svmscope/run.py --driver "$CARGO_TARGET_DIR/debug/examples/compare_profiles" > target/head-to-head/svmscope-result.json
```

The driver calls upstream `Replay::profile` and `Replay::trace` using its locked Agave 4.2.1 dependencies. The adapter validates the signed wire and deployed ELF hashes, retains the bundled programs' loaders, and supplies the embedded reference clock as sysvar data. Upstream disables signature and blockhash checks, and its fixture schema loads every data account with rent epoch zero. This normalizes 32 account entries across the corpus. Both the default prefix debugger and the checkout's `single-run-trace` feature produced identical measured fields on these inputs. [Upstream replay](https://github.com/alizeeshan1234/svmScope/blob/0e3b941db4802756542bf249db0ed3bc8fadfe20/src/replay.rs)

To check the indirect call, capture Agave's ordered register PCs with the benchmark observer. This ELF's text section begins at byte 0x120 and each PC spans eight bytes. The two symbol addresses are 0x7760 and 0x84b8.

```sh
cargo run --quiet --locked --example camshaft-inputs -- target/protocol-reports/meteora-create-position-disabled.json target/meteora-audit-elf > target/meteora-audit.json
jq '.pcs["0"] | {targets: [range(length - 1) as $i | select(.[$i] == 160763) | .[$i+1]], write_str: map(select(. >= 4211 and . < 4235)) | length, hash_one: map(select(. >= 3784 and . < 4124)) | length}' target/meteora-audit.json
llvm-nm -nCS target/external-builds/damm/sbpf-solana-solana/release/cp_amm.so | grep -E '^0*(7760|84b8) '
jq '.frames[-1].functions[] | select(.pc == 4211 or .pc == 3784) | [.pc,.self_insns]' target/head-to-head/svmscope-raw/meteora-create-position-disabled.json
```

[Results](results.json) use stock frame IDs. A null ID marks an unexecuted trailing instruction. `failed_step` indexes the zero-based `steps` array. `instructions` counts interpreter trace rows, including the final out-of-budget observation. Full upstream log, step, syscall and function outputs are written under `target/head-to-head/svmscope-raw`. The [stock evidence](../../fixtures/protocols/agave-4.2.2.json) identifies each independently checkable meter value.

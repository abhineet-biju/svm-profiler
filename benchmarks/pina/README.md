# Pina benchmark

Runs all 13 signed corpus transactions in stock LiteSVM 0.16.0 (without our meter hooks, one trace dir per invocation to keep repeated CPIs separate) and passes the traces and verified symbol ELFs to [Pina 0.25.1](https://github.com/pina-rs/pina/tree/9e51835303344bec30759021466cee4ee95e68f1/crates/pina_profile).

- Host receipts matched stock Agave 4.2.2 on signature, total CU, and error in all 13 cases.
- Across 62 sBPF invocations, Pina recorded 299,847 instruction visits and 1,076 syscalls, matching SVM Profiler on every frame (native frames emit no register file).
- Pina recovered the leading discriminator bytes on all 62 guest frames (1 byte in 38 frames, 8 bytes in 24).
- Pina reports guest instructions only (no syscall or heap CU). On the budget-exhausted hook, the trace has 101 entries while Agave charged 100 CU.

## Reproduce

Requires the [protocol corpus](../../fixtures/protocols/README.md) ELFs, Rust, Python 3.10+, GNU `patch`, `llvm-readelf`, and `llvm-dwarfdump` (tested with LLVM 23.1.3):

```sh
cargo build --release --locked
python3 fixtures/protocols/replay.py --out target/pina-inputs
benchmarks/pina/run.sh target/pina-inputs > target/pina-results.json
diff -u benchmarks/pina/results.json target/pina-results.json
```

Builds an isolated adapter under `target/` using `lock.patch` and writes full per-frame reports to `target/head-to-head/pina` (override with a second arg). [Compact results](results.json)

## DWARF leaf-line check

Across the 4 fixture ELFs (15,880 distinct visited PCs, 181,279 visits; bundled token/ATA excluded), `lines.py` compares each tool's innermost file and line against LLVM's decoded DWARF line table at `text_start + 8 * pc` (excluding dead-function sequences below text and checking surviving sequences are disjoint and within text).

- SVM Profiler matched all 5,768 mapped PCs and all 10,112 unmapped PCs.
- Pina had 223 wrong file/line mappings, 40 lines on unmapped PCs, and 41 missed mapped PCs (e.g. Squads PC 7,324 is Borsh 0.10.4 `de/mod.rs:148`; Pina reported `sha512/soft.rs:53`).

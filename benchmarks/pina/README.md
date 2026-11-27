# Pina on the signed Agave corpus

The adapter ran all 13 signed transactions in LiteSVM 0.16.0 with its stock register recorder. It shared fixture loading with SVM Profiler and used an independent VM without our meter hooks. A separate recording directory for each invocation preserves repeated CPI paths. Pina 0.25.1 read the original register and instruction files, checked each loaded ELF against its symbol companion, and produced one dynamic profile per guest invocation. The host transaction receipts matched stock Agave 4.2.2 on signature, total CU and error in all 13 cases. [Pina profiler source](https://github.com/pina-rs/pina/tree/9e51835303344bec30759021466cee4ee95e68f1/crates/pina_profile)

Pina reported 299,847 instruction visits and 1,076 syscalls across the 62 SBF invocations. Our visit count and named syscall counts matched on each frame. Native frames produce no register file. Pina recovered the correct leading instruction bytes on every guest frame, reading one byte in 38 frames and eight in 24. Its instruction count excludes runtime syscall and heap charges. The budget-exhausted hook provides a separate example of how visited instructions and CU differ. Its trace had 101 entries, and Agave confirmed 100 CU consumed.

## Check the numbers

Build the pinned programs and materialize the signed fixtures as described in the [Agave corpus notes](../../fixtures/protocols/README.md). Run these commands from the repository root with Rust, Python 3.10+, GNU patch, llvm-readelf and llvm-dwarfdump on PATH. The recorded run used LLVM 23.1.3.

```sh
cargo build --release --locked
python3 fixtures/protocols/replay.py --out target/pina-inputs
benchmarks/pina/run.sh target/pina-inputs > target/pina-results.json
diff -u benchmarks/pina/results.json target/pina-results.json
```

The script applies the adapter's lockfile delta to the repository lock and builds a separate Cargo project under target. The full per-frame reports go into target/head-to-head/pina by default. Pass a second directory to choose another destination. [Compact results](results.json)

## Check the leaf lines

For each visited PC in the four fixture ELFs, the verifier reads LLVM's decoded DWARF line rows at the ELF text address plus eight times the PC. These ELFs place their text above zero. Discarded functions left line sequences starting at zero whose subsequent rows overlap live addresses. The verifier excludes sequences starting below text and checks that all surviving sequences are disjoint and end within text. It compares the source file and line of the innermost frame. A crate-relative file path can match the suffix of an absolute path. This check covers 15,880 distinct PCs and 181,279 visits. Bundled token and ATA programs are outside this source audit.

SVM Profiler matched all 5,768 PCs with a source line and all 10,112 without one. Pina assigned a different file or line to 223 PCs, supplied a line for 40 PCs with no linked line, and missed 41 PCs with a linked line. For example, Squads PC 7,324 resolves to Borsh 0.10.4, de/mod.rs line 148. Pina reported sha512/soft.rs line 53. These counts test the line table in the linked binary. Optimizations can still associate multiple source operations with a single instruction.

"""Run svmScope's public profiler against the signed protocol corpus."""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess

ROOT = Path(__file__).resolve().parents[2]
REVISION = "0e3b941db4802756542bf249db0ed3bc8fadfe20"
LITESVM = "e6ed574a1f6811d83e8127272085bbba81404634"
BUILTINS = {
    "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL": "spl_associated_token_account-1.1.1.so",
    "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb": "spl_token_2022-11.0.0.so",
    "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA": "pinocchio_token_program.so",
}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def adapt(path, oracle, elf_dir):
    fixture = json.loads(path.read_text())
    wire = fixture["transaction"]
    if wire != oracle["signed_wire_base64"] or sha256(base64.b64decode(wire)) != oracle["signed_wire_sha256"]:
        raise ValueError(f"Different wire bytes for {path}")

    entries = []
    for account in fixture["accounts"]:
        if account.get("executable"):
            raise ValueError(f"Unrepresentable executable account {account['address']}")
        entries.append({
            "kind": "data", "address": account["address"], "lamports": account["lamports"],
            "owner": account["owner"], "data_b64": account.get("data", ""),
        })

    # Loading the sysvar directly preserves the epoch fields svmScope derives from captured_slot.
    clock = oracle["reference_clock"]
    data = struct.pack("<QqQQq", clock["slot"], clock["epoch_start_timestamp"], clock["epoch"],
                       clock["leader_schedule_epoch"], clock["unix_timestamp"])
    entries.append({
        "kind": "data", "address": "SysvarC1ock11111111111111111111111111111111",
        "owner": "Sysvar1111111111111111111111111111111111111", "lamports": 1,
        "data_b64": base64.b64encode(data).decode(),
    })

    overrides = {program["id"]: program for program in fixture.get("programs", [])}
    for address, digest in oracle["program_sha256"].items():
        if address in overrides:
            program = overrides[address]
            if program.get("loader") not in (None, "BPFLoaderUpgradeab1e11111111111111111111111"):
                raise ValueError(f"svmScope's fixture loader cannot load {address} with its requested loader")
            elf = (path.parent / program["elf"]).read_bytes()
            entries.append({"kind": "program", "address": address,
                            "elf_b64": base64.b64encode(elf).decode()})
        else:
            elf = (elf_dir / BUILTINS[address]).read_bytes()
        if sha256(elf) != digest:
            raise ValueError(f"ELF mismatch for {address}")
    return {"version": 2, "signature": oracle["signature"], "tx_b64": wire, "entries": entries}


def guest_exit_order(oracle):
    frames = oracle["frame_oracle"]["frames"]
    ordered = []

    def visit(frame):
        for child in frames:
            if child["parent"] == frame["index"]:
                visit(child)
        if frame["program"] in oracle["program_sha256"]:
            ordered.append(frame)

    for frame in frames:
        if frame["parent"] is None:
            visit(frame)
    return ordered


def error_text(error):
    if error is None:
        return None
    index, reason = error["InstructionError"]
    if isinstance(reason, dict):
        reason = f"Custom({reason['Custom']})"
    return f"InstructionError({index}, {reason})"


def score(measured, oracle, local):
    receipt = measured["receipt"]
    expected = guest_exit_order(oracle)
    actual = measured["frames"]
    if [f["program"] for f in actual] != [f["program"] for f in expected]:
        raise ValueError(f"Guest completion order differs for {oracle['name']}")
    steps = measured["steps"]
    executed = oracle["frame_oracle"]["frames"]
    if [(s["program"], s["depth"]) for s in steps[:len(executed)]] != [
        (f["program"], f["depth"]) for f in executed
    ]:
        raise ValueError(f"Invocation order differs for {oracle['name']}")
    if local["input_sha256"] != oracle["input_sha256"] or oracle["checks"]["logs"] != "match":
        raise ValueError(f"Missing matching reference logs for {oracle['name']}")
    failed = measured["failed_step"]
    return {
        "wire_sha256": oracle["signed_wire_sha256"],
        "svmscope_cu": receipt["compute_units"],
        "delta_cu": receipt["compute_units"] - oracle["validator_cu"],
        "success": receipt["success"],
        "error": receipt["error"],
        "stock_error_match": receipt["error"] == error_text(oracle["validator_error"]),
        "verified_logs_match": receipt["logs"] == local["logs"],
        "log_sha256": sha256("\n".join(receipt["logs"]).encode()),
        "failed_step": failed,
        "steps": [[i, s["inclusive_cu"], s["success"]] for i, s in zip(
            [f["index"] for f in executed] + [None] * (len(steps) - len(executed)), steps, strict=True)],
        "frames": [[ref["index"], obs["exclusive_cu"], obs["instructions"]]
                   for ref, obs in zip(expected, actual, strict=True)],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--reference-cli", type=Path, default=ROOT / "target/release/svm-profiler")
    parser.add_argument("--inputs", type=Path, default=ROOT / "target/protocol-reports")
    parser.add_argument("--raw", type=Path, default=ROOT / "target/head-to-head/svmscope-raw")
    args = parser.parse_args()
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    checkout, = cargo_home.glob(f"git/checkouts/litesvm-*/{LITESVM[:7]}")
    if subprocess.check_output(["git", "-C", checkout, "rev-parse", "HEAD"], text=True).strip() != LITESVM:
        raise ValueError("Unexpected svmScope LiteSVM revision")
    elf_dir = checkout / "crates/litesvm/src/programs/elf"
    oracle = json.loads((ROOT / "fixtures/protocols/agave-4.2.2.json").read_text())
    by_name = {r["name"]: r for r in oracle["reports"]}
    args.raw.mkdir(parents=True, exist_ok=True)
    results = {}
    examples = {}
    for path in sorted(args.inputs.glob("*.json")):
        reference = by_name.pop(json.loads(path.read_text())["name"])
        fixture = adapt(path, reference, elf_dir)
        data = subprocess.check_output([args.driver], input=json.dumps(fixture).encode())
        (args.raw / path.name).write_bytes(data)
        measured = json.loads(data)
        local = json.loads(subprocess.check_output([args.reference_cli, "profile", path, "--format", "json"]))
        results[path.stem] = score(measured, reference, local)
        if path.stem == "p-token-account-size":
            examples["p_token_functions"] = measured["frames"][0]["functions"]
        if path.stem == "squads-transfer-hook-success":
            token = next(f for f in measured["frames"] if f["program"].startswith("Tokenz"))
            examples["token_2022_syscall_estimates"] = token["syscall_estimates"]
            examples["token_2022_pda_labels"] = [[f["pc"], f["name"], f["label"]] for f in token["functions"]
                                                if f["label"] == "PDA derivation"]
    if by_name:
        raise ValueError(f"Missing corpus fixtures: {sorted(by_name)}")
    metadata = {
        "revision": REVISION,
        "frame_columns": ["oracle_index", "exclusive_cu", "instructions"],
        "step_columns": ["oracle_index", "inclusive_cu", "success"],
        "examples": examples,
    }
    print("{")
    for key, value in metadata.items():
        print(f"  {json.dumps(key)}: {json.dumps(value)},")
    print('  "cases": {')
    print(",\n".join(f"    {json.dumps(name)}: {json.dumps(row)}" for name, row in results.items()))
    print("  }\n}")


if __name__ == "__main__":
    main()

"""Compare frozen mainnet replays with finalized transaction receipts."""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

CORPUS = Path(__file__).resolve().parent
ROOT = CORPUS.parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from validator_frames import frame_oracle


def replay(case, witness, archive, work, binary, output):
    receipt_path = case / "receipt.json"
    receipt = json.loads(receipt_path.read_bytes())["result"]
    raw = archive.extractfile(case.name + ".json").read()
    if hashlib.sha256(raw).hexdigest() != witness["fixture_sha256"]:
        raise ValueError(f"{case.name}: captured account bundle differs")
    fixture = json.loads(raw)
    wire = base64.b64decode(fixture["transaction"], validate=True)
    if receipt["transaction"] != [fixture["transaction"], "base64"] or hashlib.sha256(wire).hexdigest() != witness["wire_sha256"]:
        raise ValueError(f"{case.name}: signed input differs")

    if prior := witness.get("predecessor"):
        source = prior["case"]
        accounts = json.loads(subprocess.check_output([
            binary, "export-post-accounts", work / (source + ".json"),
            CORPUS / source / "receipt.json", *prior["addresses"],
        ]))
        updates = {account["address"]: account for account in accounts}
        if updates.keys() != set(prior["addresses"]) or not updates.keys() <= {a["address"] for a in fixture["accounts"]}:
            raise ValueError(f"{case.name}: predecessor account list differs")
        fixture["accounts"] = [updates.get(a["address"], a) for a in fixture["accounts"]]

    path = work / (case.name + ".json")
    path.write_text(json.dumps(fixture))
    check = json.loads(subprocess.check_output([binary, "verify-receipt", path, receipt_path]))
    profile = json.loads(subprocess.check_output([binary, "profile", path, "--format", "json"]))
    if output is not None:
        page = work / f"{case.name}.html"
        subprocess.run([binary, "profile", path, "--html", page], check=True, stdout=subprocess.DEVNULL)
        shutil.copyfile(page, output / page.name)
    meta = receipt["meta"]
    if check["signature"] != witness["signature"] or check["slot"] != witness["slot"] or not check["matches"]:
        raise ValueError(f"{case.name}: receipt comparison differs: {check}")
    oracle = frame_oracle(profile["frames"], meta["logMessages"], witness["heap_bytes"], meta["computeUnitsConsumed"])
    if oracle["differences"]:
        raise ValueError(f"{case.name}: {oracle['differences']}")
    return {
        "signature": check["signature"], "slot": check["slot"], "error": meta["err"],
        "receipt_cu": meta["computeUnitsConsumed"], "replay_cu": profile["transaction_cu"],
        "fee": meta["fee"], "max_depth": max(f["depth"] for f in profile["frames"]),
        "frames": len(profile["frames"]), "inclusive_checked": oracle["inclusive_checked"],
        "exclusive_checked": oracle["exclusive_checked"], "receipt_fields": check["fields"],
        "program_sha256": profile["program_sha256"], "feature_set_sha256": profile["feature_set_sha256"],
    }


def text_report(results):
    case_width = max(map(len, ["Case", *results]))

    def row(case, outcome, depth, receipt, replay, delta):
        return (f"{case:<{case_width}}  {outcome:<9}  {depth:>5}  "
                f"{receipt:>10}  {replay:>9}  {delta:>8}")

    lines = [f"Verified {len(results)} finalized mainnet replays", "",
             row("Case", "On-chain", "Depth", "Receipt CU", "Replay CU", "Delta CU")]
    for case, result in results.items():
        receipt, replay = result["receipt_cu"], result["replay_cu"]
        outcome = "Succeeded" if result["error"] is None else "Failed"
        lines.append(row(case, outcome, result["max_depth"], f"{receipt:,}",
                         f"{replay:,}", f"{replay - receipt:+,}"))
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/svm-profiler")
    parser.add_argument("--out", type=Path, help="also write an interactive profile per transaction")
    parser.add_argument("--format", choices=("json", "text"), default="json",
                        help="print the full JSON results (default) or a terminal table")
    args = parser.parse_args()
    if args.out is not None:
        args.out.mkdir(parents=True, exist_ok=True)
    witnesses = [(p.parent, json.loads(p.read_bytes())) for p in CORPUS.glob("*/witness.json")]
    if not witnesses:
        parser.error("No mainnet witnesses found")
    witnesses.sort(key=lambda item: (item[1]["slot"], item[1]["index"]))
    with tarfile.open(CORPUS / "states.tar.xz") as archive, tempfile.TemporaryDirectory() as temp:
        results = {
            case.name: replay(case, witness, archive, Path(temp), args.binary.resolve(), args.out)
            for case, witness in witnesses
        }
    print(text_report(results) if args.format == "text" else json.dumps(results, indent=2))


if __name__ == "__main__":
    main()

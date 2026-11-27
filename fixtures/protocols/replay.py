"""Rebuild the external program reports offline from signed stock-validator evidence."""

import argparse
import base64
from hashlib import sha256
from html import escape
import json
from pathlib import Path
import subprocess
import sys
import tempfile

CORPUS = Path(__file__).resolve().parent
ROOT = CORPUS.parents[1]


def cases():
    for path in sorted(CORPUS.glob("*/*.json")):
        yield path.stem, json.loads(path.read_bytes())
    for mode, value in [("limit", 51450), ("limit", 64000), ("heap", 32768), ("heap", 65536)]:
        command = [sys.executable, CORPUS / "pinocchio/budget_case.py", "--" + mode, str(value)]
        yield f"squads-{mode}-{value}", json.loads(subprocess.check_output(command))


def replay(slug, fixture, record, args):
    if record["passed"] is not True:
        raise ValueError(f"{slug}: recorded stock comparison failed")
    wire = record["signed_wire_base64"]
    if sha256(base64.b64decode(wire, validate=True)).hexdigest() != record["signed_wire_sha256"]:
        raise ValueError(f"{slug}: signed wire digest differs")
    for program in fixture.get("programs", []):
        elfs = list(args.builds.glob("*/deploy/" + Path(program["elf"]).name))
        if len(elfs) != 1:
            raise ValueError(f"{slug}: expected one {program['elf']} under {args.builds}/*/deploy")
        elf = elfs[0].resolve()
        if sha256(elf.read_bytes()).hexdigest() != record["program_sha256"][program["id"]]:
            raise ValueError(f"{slug}: ELF differs from stock run: {elf}")
        program["elf"] = str(elf)
        symbols = elf.parents[1] / "sbpf-solana-solana/release" / elf.name
        if symbols.is_file():
            program["symbols"] = str(symbols)

    fixture.pop("payer")
    fixture.pop("instructions")
    fixture["transaction"] = wire
    frozen = args.out / (slug + ".json")
    frozen.write_text(json.dumps(fixture, indent=2) + "\n")
    command = [args.binary, "profile", frozen]
    profile = json.loads(subprocess.check_output([*command, "--format", "json"]))
    account_changes = {}
    for change in profile["outcome"]["accounts"]:
        before, after = change["before"] or {}, change["after"] or {}
        account_changes[change["address"]] = {
            "lamports_delta": after.get("lamports", 0) - before.get("lamports", 0),
            "data_changed": before.get("data_sha256") != after.get("data_sha256"),
            "created": not before, "closed": not after,
        }
    comparisons = {
        "input digest": (profile["input_sha256"], record["input_sha256"]),
        "program binaries": (profile["program_sha256"], record["program_sha256"]),
        "signature": (profile["outcome"]["signature"], record["signature"]),
        "result": (profile["outcome"]["transaction_error"], record["validator_error"]),
        "fee": (profile["outcome"]["fee"], record["fee"]),
        "transaction CU": (profile["transaction_cu"], record["validator_cu"]),
        "unattributed CU": (profile["unattributed_cu"], record["unattributed_cu"]),
        "committed changes": (account_changes, record["stock_account_changes"]),
    }
    if recorded := record["recorded_return_data"]:
        comparisons["return program"] = (profile["outcome"]["return_program"], recorded["programId"])
        comparisons["return bytes"] = ([profile["outcome"]["return_data_base64"], "base64"], recorded["data"])
    for label, (current, recorded) in comparisons.items():
        if current != recorded:
            raise ValueError(f"{slug}: {label} differs from the recorded run")
    frames = {f["index"]: f for f in profile["frames"]}
    oracle = record["frame_oracle"]
    if len(frames) != oracle["profile_frames"]:
        raise ValueError(f"{slug}: invocation count differs")
    for witness in oracle["frames"]:
        frame = frames[witness["index"]]
        for key in ("program", "parent", "depth", "succeeded", "entry_remaining_cu", "inclusive_cu", "exclusive_cu"):
            if frame[key] != witness[key]:
                raise ValueError(f"{slug}: {key} changed in invocation {frame['index']}")
        for key in ("inclusive_cu", "exclusive_cu"):
            observed = witness["stock_" + key]
            if observed is not None and observed != frame[key]:
                raise ValueError(f"{slug}: stock {key} differs in invocation {frame['index']}")
    subprocess.run([*command, "--html", args.out / (slug + ".html")], check=True)
    result = profile["outcome"]["error"] or "Success"
    print(f"{slug}: {profile['transaction_cu']:,} CU")
    return (f'<tr><th><a href="{escape(slug)}.html">{escape(fixture["name"])}</a></th>'
            f'<td>{max(f["depth"] for f in frames.values())}</td><td>{profile["transaction_cu"]:,}</td>'
            f'<td>{record["validator_cu"]:,}</td><td>{oracle["inclusive_checked"]}/{len(frames)}</td>'
            f'<td>{escape(result)}</td></tr>')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence", type=Path, default=CORPUS / "agave-4.2.2.json")
    parser.add_argument("--builds", type=Path, default=ROOT / "target/external-builds")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/svm-profiler")
    parser.add_argument("--out", type=Path, help="new output directory (default: a fresh directory under target)")
    args = parser.parse_args()
    args.binary = args.binary.resolve()
    evidence = json.loads(args.evidence.read_bytes())
    records = {r["name"]: r for r in evidence["reports"]}
    corpus = list(cases())
    if len(records) != len(evidence["reports"]) or records.keys() != {f["name"] for _, f in corpus}:
        parser.error("evidence does not cover exactly this corpus")
    if args.out is None:
        target = ROOT / "target"
        target.mkdir(exist_ok=True)
        args.out = Path(tempfile.mkdtemp(prefix="protocol-reports-", dir=target))
    else:
        args.out.mkdir(parents=True, exist_ok=False)
    rows = [replay(slug, f, records[f["name"]], args) for slug, f in corpus]
    table = ("<table><thead><tr><th>Transaction</th><th>Max depth</th><th>Profiler CU</th>"
             "<th>Agave CU</th><th>Frame totals checked</th><th>Result</th></tr></thead><tbody>"
             + "".join(rows) + "</tbody></table>")
    page = """<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Stock Agave comparison</title><style>
body{font:16px/1.55 system-ui,sans-serif;color:#192f34;background:#f5f8f6;max-width:82rem;margin:3rem auto;padding:0 1rem}
h1{line-height:1.15}p{max-width:65ch}section{overflow:auto}table{width:100%;border-collapse:collapse;background:white}
th,td{text-align:left;padding:.6rem;border-bottom:1px solid #cedad4;font-variant-numeric:tabular-nums}
thead th{font-size:.86rem}a{color:#006b53}code{overflow-wrap:anywhere}</style>
<h1>Stock Agave comparison</h1><p>Each profile replays the signed transaction used by the private validator.
Frame coverage counts invocations with a stock log that independently establishes inclusive compute.
Native invocations can consume CU without emitting that line.</p>"""
    page += f'<p><code>{escape(evidence["validator"])}</code></p><section>{table}</section></html>'
    (args.out / "index.html").write_text(page)
    print(args.out.resolve() / "index.html")


if __name__ == "__main__":
    main()

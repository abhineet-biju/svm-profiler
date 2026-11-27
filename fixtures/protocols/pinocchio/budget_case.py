"""Derive a compute limit or heap size case from the approved Squads transaction."""

import argparse
import base64
import json
from pathlib import Path
import struct

parser = argparse.ArgumentParser(description=__doc__)
mode = parser.add_mutually_exclusive_group()
mode.add_argument("--limit", type=int, default=51_450, help="transaction compute-unit limit")
mode.add_argument("--heap", type=int, choices=(32_768, 65_536), help="guest heap size in bytes")
args = parser.parse_args()
if not 0 <= args.limit <= 1_400_000:
    parser.error("limit must be between 0 and 1,400,000")

source = Path(__file__).resolve().parents[1] / "anchor/squads-transfer-hook-success.json"
fixture = json.loads(source.read_text())
budget = "ComputeBudget111111111111111111111111111111"
if args.heap is not None:
    fixture["name"] = f"Squads transfer hook success with {args.heap} byte heap"
    data = struct.pack("<BI", 1, args.heap)
else:
    fixture["name"] = f"Squads transfer hook with {args.limit:,} CU"
    data = struct.pack("<BI", 2, args.limit)
    witness = "Aw5T3GTVvqfJWJmc7ux4mgT8tLvb1LvY8yyTZsb4pyQv"
    system = "11111111111111111111111111111111"
    fixture["accounts"].append({"address": witness, "owner": system, "lamports": 2_000_000})
    fixture["instructions"].insert(0, {
        "program_id": system,
        "accounts": [
            {"address": fixture["payer"], "signer": True, "writable": True},
            {"address": witness, "writable": True},
        ],
        "data": base64.b64encode(struct.pack("<IQ", 2, 7_000)).decode(),
    })

fixture["instructions"].insert(0, {"program_id": budget, "data": base64.b64encode(data).decode()})
print(json.dumps(fixture, indent=2))

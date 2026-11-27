"""Compare Pina's profiles with linked DWARF, recorded Agave receipts, and SVM Profiler."""

import argparse
import json
import re
from collections import Counter, defaultdict
from pathlib import Path

from lines import classify, read_locations


def load(path):
    return json.loads(path.read_text())


def leaf(frame):
    return (frame["file"], frame["line"]) if frame and frame.get("file") and frame.get("line") else None


def verify(inputs, raw, oracle):
    references = {r["name"]: r for r in load(oracle)["reports"]}
    cases, sidecars, locations = {}, {}, {}
    visits = defaultdict(Counter)
    for path in sorted(raw.glob("*.json")):
        measured = load(path)
        fixture = load(inputs / path.name)
        ref = references.pop(measured["case"])
        assert fixture["transaction"] == ref["signed_wire_base64"]
        assert measured["wire_sha256"] == ref["signed_wire_sha256"] and measured["signature"] == ref["signature"]
        assert measured["host"] == {"compute_units": ref["validator_cu"], "error": ref["validator_error"]}
        sidecars.update({p["id"]: inputs / (p.get("symbols") or p["elf"]) for p in fixture.get("programs", [])})
        html = (inputs / path.with_suffix(".html").name).read_text()
        profile = json.loads(re.search(r'<script id="data" type="application/json">(.*?)</script>', html, re.S)[1])
        frames = {f["index"]: f for f in profile["frames"]}
        expected = [f["index"] for f in ref["frame_oracle"]["frames"] if f["program"] in ref["program_sha256"]]
        assert [f["index"] for f in measured["frames"]] == sorted(expected)
        evidence = []
        for frame in measured["frames"]:
            index, program, report = frame["index"], frame["program_id"], frame["report"]
            ours = frames[index]
            assert program == ours["program"] and report["executableSha256"] == ref["program_sha256"][program]
            instruction, = report["instructions"]
            syscalls = {s["name"]: s["invocations"] for s in instruction["syscalls"]}
            assert syscalls == Counter(s["name"] for s in ours["syscalls"])
            discriminator = instruction["discriminator"]
            width = discriminator["width"]
            assert discriminator["value"].to_bytes(width, "little") == bytes.fromhex(ours["instruction_hex"])[:width]
            pcs = Counter()
            for site in ours["sites"]:
                for key, count in site["pc_hits"].items():
                    pc = int(key)
                    pair = leaf(next(iter(site["source"]), None)), leaf(frame["leaf_by_pc"][key])
                    assert locations.setdefault((program, pc), pair) == pair
                    pcs[pc] += count
            assert pcs.total() == instruction["executedInstructions"] and len(pcs) == len(frame["leaf_by_pc"])
            visits[program].update(pcs)
            evidence.append([index, pcs.total(), sum(syscalls.values()), width,
                             pcs.total() - instruction["unattributedInstructions"]])
        cases[path.stem] = {"wire_sha256": measured["wire_sha256"], "host": measured["host"], "frames": evidence}
    assert not references, f"Missing cases {sorted(references)}"

    scores, unique = defaultdict(Counter), defaultdict(Counter)
    for program, counts in visits.items():
        if program not in sidecars:
            continue
        linked = read_locations(sidecars[program], counts)
        for pc, count in counts.items():
            for tool, observed in zip(("svm_profiler", "pina"), locations[program, pc], strict=True):
                verdict = classify(observed, linked[pc])
                scores[tool][verdict] += count
                unique[tool][verdict] += 1
    return {
        "pina_profile": "0.25.1",
        "upstream_revision": "9e51835303344bec30759021466cee4ee95e68f1",
        "trace_host": "LiteSVM 0.16.0 / Agave 4.2.2, independent stock register trace",
        "frame_columns": ["oracle_index", "executed_instructions", "syscall_invocations",
                          "observed_discriminator_bytes", "instructions_with_leaf_line"],
        "cases": cases,
        "line_comparison": {"external_elfs": len(sidecars), "visits": scores, "unique_pcs": unique},
    }


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run the verifier with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inputs", type=Path, default=Path("target/protocol-reports"))
    parser.add_argument("--raw", type=Path, default=Path("target/head-to-head/pina"))
    parser.add_argument("--oracle", type=Path, default=Path("fixtures/protocols/agave-4.2.2.json"))
    args = parser.parse_args()
    print(json.dumps(verify(args.inputs, args.raw, args.oracle), indent=2))

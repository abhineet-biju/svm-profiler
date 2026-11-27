"""Profile each guest invocation in the signed corpus with upstream Camshaft."""

import argparse
import base64
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
REVISION = "e5395233d04d5aa28317e913d22e65f0f684c52c"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def guest_logs(lines, programs):
    stack, guests = [], []
    for line in lines:
        if match := re.fullmatch(r"Program (\w+) invoke \[(\d+)\]", line):
            program, depth = match.groups()
            require(int(depth) == len(stack) + 1, line)
            logs = []
            stack.append((program, logs))
            if program in programs:
                guests.append(logs)
            continue
        program, logs = stack[-1]
        logs.append(line)
        if line == f"Program {program} success" or line.startswith(f"Program {program} failed: "):
            stack.pop()
    require(not stack, "truncated runtime logs")
    return guests


def invoke(tool, mode, elf, input_path, *args):
    proc = subprocess.run([tool, mode, elf, "--input", input_path, *args], capture_output=True, text=True)
    return proc.stdout, proc.stderr.strip(), proc.returncode


def check_changes(output, before, after):
    expected = []
    seen = set()
    for old, new in zip(before, after, strict=True):
        key = old["pubkey"]
        if key in seen:
            continue
        seen.add(key)
        changes = [f"  {field}: {old[field]} -> {new[field]}"
                   for field in ("lamports", "owner", "data") if old[field] != new[field]]
        require(old["executable"] == new["executable"], "CLI cannot encode executable flag changes")
        if changes:
            expected.extend([f"Changed {key}:", *changes])
    actual = [line for line in output.splitlines()
              if line.startswith(("Changed ", "  lamports:", "  data:", "  owner:"))]
    require(expected == actual, "frame-local account changes differ")
    return sum(line.startswith("Changed ") for line in actual)


def check_functions(ours, rows, stacks):
    # Camshaft prints syscalls as child frames. Our physical function includes their debits.
    host_calls = Counter()
    for line in stacks.splitlines():
        stack, cu = line.rsplit(" ", 1)
        names = stack.split(";")
        if names[-1].startswith("sol_"):
            host_calls[names[-2]] += int(cu)
    actual = {name: (own + host_calls[name], inclusive, calls) for name, own, inclusive, calls in rows
              if not name.startswith("sol_")}
    expected = {}
    for function in ours["functions"]:
        pc = function["entry_pc"]
        name = "entrypoint" if pc == ours["entry_pc"] else f"function_{pc}"
        expected[name] = (function["guest_cu"] + function["syscall_cu"], function["inclusive_cu"], function["calls"])
    require(actual == expected, f"function (self CU, inclusive CU, calls) differ: {actual.items() ^ expected.items()}")
    return len(expected)


def profile_frame(tool, elf, directory, frame, witness, logs, pcs, ours):
    index, args = frame["index"], frame["input"]
    fixture = directory / f"{index}.json"
    fixture.write_text(json.dumps(args))
    folded = directory / f"{index}.folded"
    profile, error, status = invoke(tool, "profile", elf, fixture, "--folded", folded)
    run, run_error, run_status = invoke(tool, "run", elf, fixture)
    require((run.strip(), run_error, run_status) == (profile.split("  self CU")[0].strip(), error, status),
            f"Camshaft run and profile disagree on {fixture}")
    (directory / f"{index}.profile.txt").write_text(profile + error + "\n")
    program = args["program_id"]
    meter = re.search(rf"^Program {program} consumed (\d+) of (\d+) compute units$", run, re.M)
    charge = int(re.search(r"^Compute units: (\d+)$", run, re.M)[1])
    instructions = int(re.search(r"^Instructions: (\d+)$", run, re.M)[1])
    require(meter and int(meter[2]) == args["compute_unit_limit"], f"{fixture}: CLI meter missing")
    result = {
        "index": index, "depth": frame["depth"], "program": program,
        "stock_vm_cu": witness["stock_vm_cu"], "stock_inclusive_cu": witness["stock_inclusive_cu"],
        "entry_cu": args["compute_unit_limit"], "logged_cu": int(meter[1]), "charged_cu": charge,
        "instructions": instructions, "terminal": run.split("\n\n")[0].splitlines()[-1],
    }
    if "unknown syscall" in error:
        result.update(scope="unsupported-syscall", diagnostic=error)
        return result
    require(status in (0, 1) and (status == 0) == witness["succeeded"], f"{fixture}: result differs")
    captured_logs = run.split("\n\n")[0].splitlines()[1:]
    require(captured_logs == logs, f"{fixture}: VM logs or terminal reason differ")
    for line in captured_logs:
        if line.startswith("Program return: "):
            result["return_base64"] = line.split()[-1]
    trace, trace_error, trace_status = invoke(tool, "trace", elf, fixture)
    require((trace_error, trace_status) == (error, status), f"{fixture}: trace result differs")
    executed = [int(pc) for pc in re.findall(r"^ *\d+ +(\d+) +\S+", trace.partition("\n\n")[0], re.M)]
    require(len(executed) == instructions and pcs[:instructions] == executed,
            f"{fixture}: dynamic instruction sequence differs")
    require(charge == witness["stock_vm_cu"], f"{fixture}: guest CU differ")
    result["scope"] = "vm-only-fixed-heap" if frame["heap_bytes"] != 32768 else "isolated-frame"
    result["matching_pcs"] = len(executed)
    result["changed_accounts_checked"] = check_changes(run, args["accounts"], frame["after"])
    if trailing := pcs[instructions:]:
        require(result["terminal"].endswith("exceeded CUs meter at BPF instruction"),
                f"{fixture}: additional register observations on a completed instruction")
        result["additional_agave_observations"] = trailing
    rows = [[name, int(own), int(total), int(calls)] for own, total, calls, name in
            re.findall(r"^ *(\d+) +(\d+) +(\d+)  (.+)$", profile.partition("  self CU")[2], re.M)]
    result["matching_functions"] = check_functions(ours, rows, folded.read_text())
    if witness["succeeded"] is False or "Program return:" in run:
        result["profile_rows"] = rows
    return result


def benchmark(path, oracle, tool, capture, profiler, work):
    fixture = json.loads(path.read_bytes())
    wire_hash = sha256(base64.b64decode(fixture["transaction"], validate=True)).hexdigest()
    require(wire_hash == oracle["signed_wire_sha256"] and oracle["passed"], f"{path}: stock wire differs")
    directory = work / path.stem
    directory.mkdir()
    elf_dir = work / "elf"
    run = json.loads(subprocess.check_output([capture, path, elf_dir]))
    ours = json.loads(subprocess.check_output([profiler, "profile", path, "--format", "json"]))
    require(ours["input_sha256"] == oracle["input_sha256"], f"{path}: different input state")
    ours_by_index = {f["index"]: f for f in ours["frames"]}
    require((run["transaction_cu"], run["error"], run["signature"]) ==
            (oracle["validator_cu"], oracle["validator_error"], oracle["signature"]), f"{path}: wrong replay")
    if recorded := oracle["recorded_return_data"]:
        require(f"Program return: {recorded['programId']} {recorded['data'][0]}" in run["logs"],
                f"{path}: stock return data differs")
    digests = oracle["program_sha256"]
    guests = [f for f in oracle["frame_oracle"]["frames"] if f["program"] in digests]
    reports = []
    for frame, witness, logs in zip(run["frames"], guests, guest_logs(run["logs"], digests), strict=True):
        program = witness["program"]
        args = frame["input"]
        elf = elf_dir / (program + ".so")
        require(sha256(elf.read_bytes()).hexdigest() == digests[program], f"{path}: ELF differs")
        require((args["program_id"], frame["index"], frame["depth"], args["compute_unit_limit"],
                 args["clock"], frame["heap_bytes"]) ==
                (program, witness["index"], witness["depth"], witness["stock_entry_cu"],
                 oracle["reference_clock"], oracle["frame_oracle"]["requested_heap_bytes"]),
                f"{path}: stock frame does not match captured input")
        index = frame["index"]
        reports.append(profile_frame(tool, elf, directory, frame, witness, logs, run["pcs"][str(index)], ours_by_index[index]))
    return reports


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path, help="pinned upstream Camshaft checkout")
    parser.add_argument("--fixtures", type=Path, default=ROOT / "target/protocol-reports")
    parser.add_argument("--profiler", type=Path, default=ROOT / "target/release/svm-profiler")
    args = parser.parse_args()
    checkout = args.checkout.resolve()
    revision = subprocess.check_output(["git", "-C", checkout, "rev-parse", "HEAD"], text=True).strip()
    require(revision == REVISION, "wrong Camshaft revision")
    subprocess.run(["git", "-C", checkout, "diff", "--quiet", "HEAD", "--", "src", "Cargo.toml", "Cargo.lock"], check=True)
    build = ROOT / "target/competitor-builds/camshaft"
    subprocess.run(["cargo", "build", "--locked", "--release", "--manifest-path", checkout / "Cargo.toml",
                    "--target-dir", build], check=True, cwd=ROOT)
    subprocess.run(["cargo", "build", "--locked", "--example", "camshaft-inputs",
                    "--target-dir", ROOT / "target"], check=True, cwd=ROOT)
    tool, capture = build / "release/camshaft", ROOT / "target/debug/examples/camshaft-inputs"
    work = Path(tempfile.mkdtemp(prefix="camshaft-", dir=ROOT / "target"))
    oracle = json.loads((ROOT / "fixtures/protocols/agave-4.2.2.json").read_bytes())
    by_name = {r["name"]: r for r in oracle["reports"]}
    results = {}
    wire_hashes = {}
    for path in sorted(args.fixtures.glob("*.json")):
        record = by_name.pop(json.loads(path.read_bytes())["name"])
        results[path.stem] = benchmark(path, record, tool, capture, args.profiler, work)
        wire_hashes[path.stem] = record["signed_wire_sha256"]
    require(not by_name, "some signed cases were absent")
    cases = []
    for name, frames in results.items():
        rows = ",\n".join("      " + json.dumps(frame) for frame in frames)
        cases.append(f'    {json.dumps(name)}: [\n{rows}\n    ]')
    print('{\n  "revision": ' + json.dumps(revision) + ',\n  "capture_wire_sha256": '
          + json.dumps(wire_hashes, indent=2) + ',\n  "cases": {\n' + ",\n".join(cases) + '\n  }\n}')
    print(f"Raw fixtures and Camshaft CLI reports: {work}", file=sys.stderr)


if __name__ == "__main__":
    main()

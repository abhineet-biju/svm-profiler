#!/usr/bin/env python3
"""Compare a genesis fixture with an independent loopback Agave 4.2.2 validator."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import sys
import struct
import subprocess
import tempfile
import time
from urllib.error import URLError
from urllib.request import ProxyHandler, Request, build_opener

ROOT = Path(__file__).resolve().parents[1]
HTTP = build_opener(ProxyHandler({}))


def rpc(url, method, params):
    request = Request(url, json.dumps({"jsonrpc": "2.0", "id": 1, "method": method,
                                       "params": params}).encode(), {"Content-Type": "application/json"})
    with HTTP.open(request, timeout=10) as response:
        item = json.load(response)
    if "error" in item:
        raise RuntimeError(f"{method}: {item['error']}")
    return item["result"]


def fingerprint(account):
    if account is None:
        return None
    data = base64.b64decode(account["data"][0], validate=True)
    return {**{key: account[key] for key in ("owner", "executable", "lamports", "rentEpoch")},
            "sha256": hashlib.sha256(data).hexdigest()}


def fetch_accounts(url, addresses):
    result = {}
    for offset in range(0, len(addresses), 100):
        keys = addresses[offset:offset + 100]
        values = rpc(url, "getMultipleAccounts", [keys, {"encoding": "base64", "commitment": "confirmed"}])
        result.update(zip(keys, values["value"], strict=True))
    return result


def compare(url, expected):
    keys = list(expected["inputs"])
    actual = fetch_accounts(url, keys)
    input_diffs = {key: dict(expected=expected["inputs"][key], actual=fingerprint(actual[key]))
                   for key in keys if fingerprint(actual[key]) != expected["inputs"][key]}
    # An active feature account starts with a bincode Option::Some tag.
    features = expected["active"] + expected["inactive"]
    onchain = fetch_accounts(url, features)
    active = {key for key, account in onchain.items() if account and
              base64.b64decode(account["data"][0], validate=True)[:1] == b"\x01"}
    feature_diff = sorted(active.symmetric_difference(expected["active"]))
    sysvars = fetch_accounts(url, list(expected["sysvars"]))
    differing_sysvars = sorted(key for key, account in sysvars.items() if account is None or
                    fingerprint(account)["sha256"] != expected["sysvars"][key])
    watched = expected["observed"]
    sim = rpc(url, "simulateTransaction", [expected["wire"], {"encoding": "base64",
              "sigVerify": False, "replaceRecentBlockhash": True, "commitment": "confirmed",
              "accounts": {"encoding": "base64", "addresses": watched + ["SysvarC1ock11111111111111111111111111111111"]}}])
    receipt = sim["value"]
    before, local = expected["inputs"], expected["outcome"]
    post_diffs = {}
    simulated_accounts = receipt["accounts"] or [None] * (len(watched) + 1)
    validator_clock = None
    if simulated_accounts[-1] is not None:
        values = struct.unpack("<QqQQq", base64.b64decode(simulated_accounts[-1]["data"][0], validate=True))
        names = ("slot", "epoch_start_timestamp", "epoch", "leader_schedule_epoch", "unix_timestamp")
        validator_clock = dict(zip(names, values, strict=True))
    for key, account in zip(watched, simulated_accounts[:-1], strict=True):
        after = before[key]
        if key in local["changes"]:
            change = local["changes"][key]
            after = None if change is None else {
                "sha256": change["data_sha256"], "owner": change["owner"], "lamports": change["lamports"],
                "rentEpoch": change["rent_epoch"], "executable": change["executable"]}
        actual = fingerprint(account)
        if after != actual:
            post_diffs[key] = {"expected": after, "actual": actual}
    return {"name": expected["name"], "slot": sim["context"]["slot"],
            "reference_error": local["error"], "validator_error": receipt["err"],
            "reference_cu": local["cu"], "validator_cu": receipt["unitsConsumed"],
            "logs_equal": receipt["logs"] == local["logs"], "accounts_checked": len(watched),
            "genesis_differences": input_diffs, "post_state_differences": post_diffs,
            "feature_differences": feature_diff, "reference_clock": expected["clock"],
            "validator_clock": validator_clock, "different_sysvar_data_before_simulation": differing_sysvars}


def run(args, fixture, port):
    with tempfile.TemporaryDirectory(prefix="svm-validator-parity-") as scratch:
        root = Path(scratch)
        genesis = root / "accounts"
        genesis.mkdir()
        f = json.loads(fixture.read_text())
        for program in f.get("programs", []):
            program["elf"] = str(args.overrides.get(program["id"], fixture.parent / program["elf"]))
        if not f.get("accounts"):
            raise ValueError("parity fixtures need explicit accounts to compare")
        local_fixture = root / "fixture.json"
        local_fixture.write_text(json.dumps(f))
        prepared = subprocess.check_output([str(args.helper), str(local_fixture), str(genesis)])
        expected = json.loads(prepared)
        url = f"http://127.0.0.1:{port}"
        ledger = root / "ledger"
        command = [args.validator, "--quiet", "--ledger", str(ledger), "--bind-address", "127.0.0.1",
                   "--url", url, "--rpc-port", str(port), "--faucet-port", str(port + 2),
                   "--gossip-port", str(port + 3), "--dynamic-port-range", f"{port + 4}-{port + 54}",
                   "--mint", expected["mint"], "--account-dir", str(genesis)]
        # Raw ProgramData preserves the original deployment slot. Agave permits
        # invocation on its next slot; a fresh validator starts at genesis slot zero.
        warp_slot = max(expected["slot"], 1)
        command += ["--warp-slot", str(warp_slot), "--slots-per-epoch", "432000"]
        for key in expected["inactive"]:
            command += ["--deactivate-feature", key]
        with (root / "startup.log").open("wb") as stream:
            node = subprocess.Popen(command, cwd=root, stdout=stream, stderr=stream, start_new_session=True)
        try:
            for _ in range(120):
                if node.poll() is not None:
                    break
                try:
                    if rpc(url, "getHealth", []) == "ok" and rpc(url, "getSlot", [{"commitment":"confirmed"}]) >= warp_slot + 2:
                        result = compare(url, expected)
                        if result["validator_error"] == "ProgramCacheHitMaxLimit":
                            lines = (ledger / "validator.log").read_text(errors="replace").splitlines()
                            for line in lines:
                                if "assign_program()" in line or "Failed to load program" in line:
                                    print(line[:1200], file=sys.stderr)
                        return result
                except (URLError, RuntimeError, TimeoutError):
                    pass
                time.sleep(.5)
            logs = [root / "startup.log", ledger / "validator.log"]
            raise RuntimeError("\n".join(p.read_text(errors="replace")[-4000:] for p in logs if p.exists()))
        finally:
            if node.poll() is None:
                os.killpg(node.pid, signal.SIGTERM)
                try:
                    node.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    os.killpg(node.pid, signal.SIGKILL)
                    node.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", nargs="+", type=Path)
    parser.add_argument("--validator", default="solana-test-validator")
    parser.add_argument("--program", action="append", default=[], metavar="ID=ELF")
    parser.add_argument("--port", type=int, default=28389, help="first of 55 loopback ports")
    args = parser.parse_args()
    command = shutil.which(args.validator)
    if command is None:
        parser.error(f"validator executable not found: {args.validator}")
    args.validator = str(Path(command).resolve())
    args.overrides = {key: Path(path).resolve() for key, path in (arg.split("=", 1) for arg in args.program)}
    version = subprocess.check_output([args.validator, "--version"], text=True).strip()
    if not version.startswith("solana-test-validator 4.2.2 "):
        parser.error(f"expected Agave 4.2.2, found {version}")
    cached = os.environ.get("SVM_VALIDATOR_PARITY_HELPER")
    if cached:
        args.helper = Path(cached)
    else:
        subprocess.run(["cargo", "build", "--locked", "--example", "validator-parity"], cwd=ROOT, check=True)
        target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
        args.helper = (ROOT / target / "debug/examples/validator-parity").resolve()
    # Agave 4.2.2 binds its faucet on all interfaces even with --bind-address.
    # A private Linux network namespace keeps every validator socket off the LAN.
    if any(name != "lo" for _, name in socket.if_nameindex()):
        if not sys.platform.startswith("linux"):
            parser.error("this conformance harness requires Linux network namespaces")
        os.environ["SVM_VALIDATOR_PARITY_HELPER"] = str(args.helper)
        os.execvp("unshare", ["unshare", "--user", "--map-root-user", "--net", "sh", "-c",
                  'ip link set lo up && exec "$@"', "sh", sys.executable, str(Path(__file__).resolve()), *sys.argv[1:]])
    reports = [run(args, f.resolve(), args.port) for f in args.fixtures]
    print(json.dumps({"validator": version, "reports": reports}, indent=2))
    return any(r["reference_error"] != r["validator_error"] or r["reference_cu"] != r["validator_cu"]
               or not r["logs_equal"] or r["genesis_differences"] or r["post_state_differences"]
               or r["feature_differences"] for r in reports)


if __name__ == "__main__":
    raise SystemExit(main())

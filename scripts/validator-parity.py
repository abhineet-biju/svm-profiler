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

sys.dont_write_bytecode = True
from validator_frames import frame_oracle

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


def fetch_accounts(url, addresses, min_slot=None):
    config = {"encoding": "base64", "commitment": "confirmed"}
    if min_slot is not None:
        config["minContextSlot"] = min_slot
    result = {}
    for offset in range(0, len(addresses), 100):
        keys = addresses[offset:offset + 100]
        values = rpc(url, "getMultipleAccounts", [keys, config])
        result.update(zip(keys, values["value"], strict=True))
    return result


def signed_reference(args, url, root, fixture, initial):
    blockhash = rpc(url, "getLatestBlockhash", [{"commitment": "confirmed"}])["value"]["blockhash"]
    wire = subprocess.check_output([args.helper, "sign", initial["wire"], blockhash], text=True).strip()
    signed = {k: v for k, v in fixture.items() if k not in ("payer", "instructions")}
    signed["transaction"] = wire
    path = root / "signed.json"
    path.write_text(json.dumps(signed))
    scratch = root / "signed-inputs"
    scratch.mkdir()
    result = json.loads(subprocess.check_output([args.helper, path, scratch]))
    if result["wire"] != wire or result["inputs"] != initial["inputs"]:
        raise ValueError("signed reference changed the fixture accounts or wire bytes")
    return result


def commit_transaction(url, expected):
    wire = expected["wire"]
    signature = rpc(url, "sendTransaction", [wire, {"encoding": "base64", "skipPreflight": True}])
    if signature != expected["signature"]:
        raise ValueError("submitted signature differs from the verified embedded receipt")
    params = [signature, {"encoding": "base64", "commitment": "confirmed", "maxSupportedTransactionVersion": 1}]
    for _ in range(90):
        landed = rpc(url, "getTransaction", params)
        if landed:
            if landed["transaction"] != [wire, "base64"]:
                raise ValueError("validator returned different signed transaction bytes")
            return landed["meta"], landed["slot"], signature
        time.sleep(.25)
    raise RuntimeError(f"private validator did not confirm {signature}")


def checked(expected, actual, field):
    if field not in actual or actual[field] is None:
        return "unavailable"
    return "match" if expected == actual[field] else "different"


def compare_inner(expected, actual, addresses):
    if actual is None:
        return "unavailable", "unavailable"
    if len(expected) != len(actual):
        return "different", "different"
    payloads, tree = "match", "match"
    for local, stock in zip(expected, actual, strict=True):
        calls = stock["instructions"]
        if local["index"] != stock["index"] or len(local["instructions"]) != len(calls):
            return "different", "different"
        for want, got in zip(local["instructions"], calls, strict=True):
            program = got.get("programId")
            if program is None:
                program = addresses[got["programIdIndex"]]
            if program != addresses[want["programIdIndex"]] or got.get("stackHeight") != want["stackHeight"]:
                tree = "different"
            if "parsed" in got:
                # simulateTransaction decodes some programs to named fields and drops raw data.
                if payloads == "match":
                    payloads = "unavailable"
            else:
                keys = got["accounts"]
                if "programIdIndex" in got:
                    keys = [addresses[key] for key in keys]
                if keys != [addresses[key] for key in want["accounts"]] or got["data"] != want["data"]:
                    payloads = "different"
    return payloads, tree


def compare(args, url, expected):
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
    before, local = expected["inputs"], expected["outcome"]
    signature = None
    if args.commit:
        receipt, slot, signature = commit_transaction(url, expected)
        post = fetch_accounts(url, watched, min_slot=slot)
        post_source = "confirmed account reads after signed transaction"
        logs_field, cu_field = "logMessages", "computeUnitsConsumed"
    else:
        sim = rpc(url, "simulateTransaction", [expected["wire"], {"encoding": "base64",
                  "sigVerify": False, "replaceRecentBlockhash": True, "commitment": "confirmed",
                  "innerInstructions": True, "accounts": {"encoding": "base64", "addresses": watched}}])
        receipt, slot = sim["value"], sim["context"]["slot"]
        # Agave fills the requested array with nulls on failure, including accounts
        # which existed before the instruction. Only a landed read proves rollback.
        values = receipt.get("accounts") if receipt["err"] is None else None
        post = dict(zip(watched, values, strict=True)) if values is not None else {}
        post_source = "simulated account data" if values is not None else "unavailable"
        logs_field, cu_field = "logs", "unitsConsumed"

    checks = {
        "error": "match" if receipt["err"] == local["error"] else "different",
        "compute_units": checked(local["cu"], receipt, cu_field),
        "logs": checked(local["logs"], receipt, logs_field),
        "fee": checked(local["fee"], receipt, "fee"),
        "pre_balances": checked(local["pre_balances"], receipt, "preBalances"),
        "post_balances": checked(local["post_balances"], receipt, "postBalances"),
        "return_data": ("match" if receipt.get("returnData") == local["return_data"] else "different")
                       if "returnData" in receipt or local["return_data"] else "unavailable",
    }
    checks["signed_wire"] = "match" if args.commit else "unavailable"
    checks["inner_instructions"], checks["inner_programs_and_depths"] = compare_inner(
        local["inner"], receipt.get("innerInstructions"), expected["addresses"])
    post_diffs = {}
    state_changes = {}
    for key, account in post.items():
        after = before[key]
        if key in local["changes"]:
            change = local["changes"][key]
            after = None if change is None else {
                "sha256": change["data_sha256"], "owner": change["owner"], "lamports": change["lamports"],
                "rentEpoch": change["rent_epoch"], "executable": change["executable"]}
        actual = fingerprint(account)
        if before[key] != actual:
            prior = before[key]
            state_changes[key] = {
                "lamports_delta": (actual or {}).get("lamports", 0) - (prior or {}).get("lamports", 0),
                "data_changed": (actual or {}).get("sha256") != (prior or {}).get("sha256"),
                "created": prior is None, "closed": actual is None,
            }
        if after != actual:
            post_diffs[key] = {"expected": after, "actual": actual}
    logs = receipt.get(logs_field)
    frames = frame_oracle(expected["frames"], logs or [], expected["heap_bytes"], receipt.get(cu_field))
    if logs is None:
        checks["invocations"] = "unavailable"
    elif frames["differences"]:
        checks["invocations"] = "different"
    elif frames["log_truncated"] or frames["unverified_tree_frames"]:
        checks["invocations"] = "partial"
    else:
        checks["invocations"] = "match"
    checks["post_accounts"] = ("different" if post_diffs else "match") if post else "unavailable"
    clock_id = "SysvarC1ock11111111111111111111111111111111"
    clock = fetch_accounts(url, [clock_id], min_slot=slot)[clock_id]
    names = ("slot", "epoch_start_timestamp", "epoch", "leader_schedule_epoch", "unix_timestamp")
    clock_values = struct.unpack("<QqQQq", base64.b64decode(clock["data"][0], validate=True))
    required = {"error", "compute_units", "logs", "inner_programs_and_depths"}
    if args.commit:
        required.update(("fee", "pre_balances", "post_balances", "inner_instructions", "post_accounts"))
    passed = (not input_diffs and not feature_diff and "different" not in checks.values()
              and all(checks[field] == "match" for field in required))
    return {"name": expected["name"], "slot": slot, "signature": signature,
            "input_sha256": expected["input_sha256"], "program_sha256": expected["program_sha256"],
            "signed_wire_base64": expected["wire"] if args.commit else None,
            "signed_wire_sha256": hashlib.sha256(base64.b64decode(expected["wire"], validate=True)).hexdigest()
                                  if args.commit else None,
            "reference_error": local["error"], "validator_error": receipt["err"],
            "reference_cu": local["cu"], "validator_cu": receipt.get(cu_field), "fee": receipt.get("fee"),
            "unattributed_cu": local["unattributed_cu"], "checks": checks, "passed": passed,
            "recorded_return_data": receipt.get("returnData"),
            "accounts_checked": len(post), "post_state_source": post_source,
            "stock_account_changes": state_changes,
            "genesis_differences": input_diffs, "post_state_differences": post_diffs,
            "frame_oracle": frames, "feature_differences": feature_diff, "reference_clock": expected["clock"],
            "validator_clock_after_execution": dict(zip(names, clock_values, strict=True)),
            "different_sysvar_data_before_execution": differing_sysvars}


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
                    ready = (rpc(url, "getHealth", []) == "ok" and
                             rpc(url, "getSlot", [{"commitment": "confirmed"}]) >= warp_slot + 2)
                except (URLError, RuntimeError, TimeoutError):
                    ready = False
                if ready:
                    if args.commit:
                        keygen = Path(args.validator).with_name("solana-keygen")
                        identity = subprocess.check_output(
                            [keygen, "pubkey", ledger / "validator-keypair.json"], text=True).strip()
                        if rpc(url, "getIdentity", [])["identity"] != identity:
                            raise ValueError("RPC identity differs from the temporary validator")
                        expected = signed_reference(args, url, root, f, expected)
                    return compare(args, url, expected)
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
    parser.add_argument("--commit", action="store_true",
                        help="sign with public fixture seeds [0;32] through [15;32] and verify committed state")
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
    return any(not report["passed"] for report in reports)


if __name__ == "__main__":
    raise SystemExit(main())

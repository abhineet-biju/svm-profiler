"""Cross-check profiler invocation meters against stock Agave's execution logs."""
import re

PROGRAM = r"Program ([1-9A-HJ-NP-Za-km-z]+) "
INVOKE = re.compile(PROGRAM + r"invoke \[(\d+)\]")
CONSUMED = re.compile(PROGRAM + r"consumed (\d+) of (\d+) compute units")
FINISH = re.compile(PROGRAM + r"(success|failed: .+)")


def frame_oracle(frames, logs, heap_bytes, total_cu):
    children = {}
    for frame in frames:
        children.setdefault(frame["parent"], []).append(frame)

    def preorder(parent):
        for child in children.get(parent, []):
            yield child
            yield from preorder(child["index"])

    # Agave reserves all top-level indices before assigning indices to CPIs.
    order = [f for f in preorder(None) if f["inclusive_cu"] is not None]
    truncated = "Log truncated" in logs
    if truncated:
        # Later short messages can still fit. Their invocation context may be missing.
        logs = logs[:logs.index("Log truncated")]
    # A VM fault may drain the entire transaction budget after its CU log. Any
    # observed entry budget above the final charge rules out such a drain.
    entry_budget = max((int(m.group(3)) for line in logs if (m := CONSUMED.fullmatch(line))), default=0)
    budget_left = total_cu is not None and entry_budget > total_cu
    # Agave 4.2.2 charges eight CU per additional started 32 KiB page. Its
    # consumed line starts after provisioning this VM, so child heaps are already included.
    heap_cu = ((heap_bytes - 1) // 32768) * 8 if heap_bytes is not None else None
    rows, stack, differences = [], [], []
    completed = set()
    for line in logs:
        if m := INVOKE.fullmatch(line):
            program, depth = m.group(1), int(m.group(2))
            if depth != len(stack) + 1:
                differences.append("stock invocation depth disagrees with its log stack")
                break
            frame = order[len(rows)] if len(rows) < len(order) else None
            if frame is None or (frame["program"], frame["depth"]) != (program, depth):
                differences.append(f"unexpected stock invocation {program} at depth {depth}")
                break
            row = {"index": frame["index"], "parent": frame["parent"], "program": program,
                   "depth": depth, "entry_remaining_cu": frame["entry_remaining_cu"],
                   "inclusive_cu": frame["inclusive_cu"],
                   "exclusive_cu": frame["exclusive_cu"], "succeeded": frame["succeeded"],
                   "stock_vm_cu": None, "stock_entry_cu": None,
                   "stock_inclusive_cu": None, "stock_exclusive_cu": None}
            rows.append(row)
            stack.append(row)
        elif m := CONSUMED.fullmatch(line):
            if not stack or stack[-1]["program"] != m.group(1) or stack[-1]["stock_vm_cu"] is not None:
                differences.append("stock CU line has no matching active invocation")
                break
            stack[-1]["stock_vm_cu"] = int(m.group(2))
            row = stack[-1]
            row["stock_entry_cu"] = int(m.group(3))

        elif m := FINISH.fullmatch(line):
            if not stack or stack[-1]["program"] != m.group(1):
                differences.append("stock program exit has no matching active invocation")
                break
            row = stack.pop()
            completed.add(row["index"])
            if row["stock_entry_cu"] is not None and row["entry_remaining_cu"] != row["stock_entry_cu"]:
                differences.append(f"frame {row['index']} entry meter differs")
            status = m.group(2)
            success = status == "success"
            if row["succeeded"] != success:
                differences.append(f"frame {row['index']} has a different result")
            if row["stock_vm_cu"] is None:
                row["coverage"] = "no stock meter line"
            elif heap_cu is None:
                row["coverage"] = "unknown heap charge"
            elif (success or budget_left or row["stock_vm_cu"] + heap_cu == row["stock_entry_cu"]
                  or status.startswith("failed: custom program error:")):
                row["stock_inclusive_cu"] = row["stock_vm_cu"] + heap_cu
                row["coverage"] = "VM log plus heap charge" if heap_cu else "VM log"
                if row["inclusive_cu"] != row["stock_inclusive_cu"]:
                    differences.append(f"frame {row['index']} inclusive CU differs")
            else:
                row["coverage"] = "VM line precedes terminal error handling"
    for row in stack:
        row["coverage"] = "incomplete stock log"
    if not truncated and (len(rows) != len(order) or stack):
        differences.append("stock log did not complete the profiler invocation tree")
    by_index = {r["index"]: r for r in rows}
    for row in rows:
        if row["stock_inclusive_cu"] is None:
            continue
        child_cu = [by_index.get(c["index"], {}).get("stock_inclusive_cu")
                    for c in children.get(row["index"], [])]
        if all(cu is not None for cu in child_cu):
            row["stock_exclusive_cu"] = row["stock_inclusive_cu"] - sum(child_cu)
            if row["exclusive_cu"] != row["stock_exclusive_cu"]:
                differences.append(f"frame {row['index']} exclusive CU differs")
    return {"frames": rows, "log_truncated": truncated, "differences": differences,
            "unverified_tree_frames": [f["index"] for f in frames if f["index"] not in completed],
            "entry_checked": sum(r["stock_entry_cu"] is not None and r["index"] in completed for r in rows),
            "inclusive_checked": sum(r["stock_inclusive_cu"] is not None for r in rows),
            "exclusive_checked": sum(r["stock_exclusive_cu"] is not None for r in rows),
            "profile_frames": len(frames), "largest_stock_entry_budget": entry_budget,
            "requested_heap_bytes": heap_bytes, "own_heap_cu_per_vm": heap_cu}

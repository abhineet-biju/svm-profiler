function createInspector({profile, frames, programName, num, selectFrame, notify}) {
    const tree = document.getElementById("invocation-tree");
    const panel = document.getElementById("frame-inspector");
    const status = document.getElementById("report-status");
    const {outcome} = profile;
    const children = new Map();
    const rows = new Map();
    const expanded = new Set();
    const failed = outcome.error != null;
    const failurePath = (outcome.failure_path || []).filter(id => frames.has(id));
    const signature = profile.archive?.signature || outcome.signature;
    let selection = null;
    let cursor = null;

    for (const frame of profile.frames) {
        if (!children.has(frame.parent)) children.set(frame.parent, []);
        children.get(frame.parent).push(frame.index);
    }
    for (const id of children.keys()) expanded.add(id);

    const label = id => id == null ? "Transaction" : "[" + id + "] " + programName(frames.get(id).program);
    const cu = value => value == null ? "Unmetered" : num(value) + " CU";
    const percent = value => value == null || !profile.transaction_cu
        ? "—" : (100 * Number(value) / Number(profile.transaction_cu)).toFixed(1) + "%";
    const customError = outcome.transaction_error?.InstructionError?.[1]?.Custom;
    status.textContent = failed ? "Failed" + (customError == null ? "" : " · " + customError) : "Succeeded";
    status.classList.toggle("failed", failed);
    status.title = failed ? outcome.error : "Inspect transaction";
    status.setAttribute("aria-label", status.textContent + (failurePath.length
        ? " · Inspect failed invocation " + failurePath.at(-1) : " · Inspect transaction"));
    status.addEventListener("click", () => selectFrame(failurePath.at(-1) ?? null));

    function move(id) {
        rows.get(cursor).tabIndex = -1;
        cursor = id;
        const row = rows.get(cursor);
        row.tabIndex = 0;
        row.focus();
    }

    function updateRows() {
        for (const [id, row] of rows) {
            const parent = frames.get(id)?.parent ?? null;
            row.hidden = id !== null && (rows.get(parent).hidden || !expanded.has(parent));
            if (children.has(id)) {
                row.setAttribute("aria-expanded", String(expanded.has(id)));
                row.firstElementChild.textContent = expanded.has(id) ? "▾" : "▸";
            }
            row.tabIndex = id === cursor ? 0 : -1;
            row.setAttribute("aria-selected", String(id === selection));
        }
    }

    function toggle(id) {
        if (expanded.has(id)) expanded.delete(id);
        else expanded.add(id);
        updateRows();
    }

    function addRow(id, depth, position, siblings) {
        const frame = frames.get(id);
        const amount = frame ? frame.inclusive_cu : profile.transaction_cu;
        const row = make("div", "", "tree-row");
        row.setAttribute("role", "treeitem");
        row.setAttribute("aria-level", depth + 1);
        row.setAttribute("aria-posinset", position);
        row.setAttribute("aria-setsize", siblings);
        row.style.setProperty("--depth", depth);
        row.dataset.frame = id ?? "transaction";
        const rowFailed = frame ? frame.succeeded === false : failed;
        row.setAttribute("aria-label", label(id) + ", " + cu(amount) + (rowFailed ? ", failed" : ""));
        if (rowFailed) row.classList.add("failed");
        row.title = frame ? label(id) + "\n" + frame.program : "Transaction";
        const toggleArea = make("span", "", "tree-toggle");
        toggleArea.setAttribute("aria-hidden", "true");
        const meter = make("span", null, "tree-meter");
        cuMeter(meter, amount, profile.transaction_cu);
        row.append(toggleArea, make("span", label(id), "tree-name"), make("span", cu(amount), "tree-cu"), meter);
        row.addEventListener("click", event => {
            move(id);
            if (event.target === toggleArea && children.has(id)) toggle(id);
            else selectFrame(id);
        });
        rows.set(id, row);
        tree.append(row);
        const nested = children.get(id) || [];
        nested.forEach((child, index) => addRow(child, depth + 1, index + 1, nested.length));
    }
    tree.setAttribute("role", "tree");
    tree.setAttribute("aria-label", "Invocation tree");
    addRow(null, 0, 1, 1);

    function navigate(key) {
        const visible = Array.from(rows.keys()).filter(id => !rows.get(id).hidden);
        const at = visible.indexOf(cursor);
        switch (key) {
            case "ArrowDown": move(visible[Math.min(at + 1, visible.length - 1)]); break;
            case "ArrowUp": move(visible[Math.max(at - 1, 0)]); break;
            case "Home": move(null); break;
            case "End": move(visible.at(-1)); break;
            case "ArrowRight": {
                const nested = children.get(cursor);
                if (nested && !expanded.has(cursor)) { toggle(cursor); move(cursor); }
                else move(nested?.[0] ?? cursor);
                break;
            }
            case "ArrowLeft":
                if (children.has(cursor) && expanded.has(cursor)) { toggle(cursor); move(cursor); }
                else move(frames.get(cursor)?.parent ?? null);
                break;
            case "Enter":
            case " ": selectFrame(cursor); move(cursor); break;
            default: return false;
        }
        return true;
    }

    function ledger(title, disclosure = false) {
        const section = make(disclosure ? "details" : "section", "", "inspector-section");
        section.append(make(disclosure ? "summary" : "h2", title, "inspector-heading"));
        const list = make("dl", "", "ledger");
        section.append(list);
        panel.append(section);
        return list;
    }

    function fact(list, key, value, cls) {
        const row = make("div", "", "ledger-row");
        const body = make("dd", "", cls);
        body.append(value);
        row.append(make("dt", key), body);
        list.append(row);
    }

    function frameLink(id) {
        return button(label(id), () => { selectFrame(id); move(id); }, "ledger-link");
    }

    async function copy() {
        const address = selection == null ? signature : frames.get(selection).program;
        const name = selection == null ? "Transaction signature" : "Program address";
        if (!address) return notify(name + " unavailable");
        try {
            await navigator.clipboard.writeText(address);
        } catch {
            const previous = document.activeElement;
            const input = make("textarea");
            input.value = address;
            input.style.cssText = "position:fixed;top:0;left:0;opacity:0";
            document.body.append(input);
            input.select();
            let copied = false;
            try {
                copied = document.execCommand?.("copy");
            } catch {
                return notify("Clipboard unavailable");
            } finally {
                input.remove();
                previous?.focus({preventScroll:true});
            }
            if (!copied) return notify("Clipboard unavailable");
        }
        notify(name + " copied");
    }

    function frameLedger(frame) {
        const list = ledger("Frame [" + frame.index + "]");
        const program = button(programName(frame.program), copy, "ledger-link");
        program.title = "Copy program address · " + frame.program;
        fact(list, "Program", program);
        fact(list, "Total CU", frame.inclusive_cu == null ? "Unmetered" : num(frame.inclusive_cu));
        fact(list, "Self CU", frame.exclusive_cu == null ? "Unmetered" : num(frame.exclusive_cu));
        fact(list, "% of tx", percent(frame.inclusive_cu));
        const result = frame.succeeded == null ? "Unknown" : frame.succeeded ? "Success" : "Failed";
        fact(list, "Status", result, frame.succeeded === false ? "failure-text" : "");
        if (frame.failure) {
            const f = frame.failure;
            fact(list, "Error", f.error);
            const call = f.terminal_syscall == null ? null : frame.syscalls[f.terminal_syscall];
            if (call) fact(list, "Last syscall", call.name + (call.pc == null ? "" : " · PC " + call.pc));
            if (f.guest_return_status != null) fact(list, "Guest return", "0x" + f.guest_return_status.toString(16));
            if (f.exhausted_budget_steps != null) fact(list, "Funded steps", num(f.exhausted_budget_steps) + " after last meter checkpoint");
            if (f.required_heap_cu != null) fact(list, "Heap setup", cu(f.required_heap_cu) + " required · " + cu(frame.heap_cu) + " charged");
        }
        fact(ledger("Parent"), frame.parent == null ? "Root" : "Frame", frameLink(frame.parent));
    }

    function transactionLedger() {
        const list = ledger("Transaction");
        fact(list, "Status", failed ? "Failed" : "Success", failed ? "failure-text" : "");
        if (customError != null) {
            const error = make("details", null, "receipt-error");
            error.append(make("summary", "Custom error " + customError), make("p", outcome.error));
            fact(list, "Error", error);
        } else if (failed) fact(list, "Error", outcome.error);
        if (failurePath.length) {
            const path = make("span", "", "failure-path");
            for (const id of failurePath) {
                if (path.childElementCount) path.append(" › ");
                path.append(frameLink(id));
            }
            fact(list, failurePath.length === 1 ? "Failed frame" : "Failure path", path);
        }
        fact(list, "Total CU", num(profile.transaction_cu));
        fact(list, "Slot", String(profile.slot));
        fact(list, "Fee", num(outcome.fee) + " lamports");
        if (selection == null && signature) {
            const value = button(signature, copy, "ledger-link");
            value.title = "Copy transaction signature";
            fact(list, "Signature", value);
        }
    }

    function meterLedger(frame, open) {
        const list = ledger("Meter details", true);
        list.parentElement.open = open;
        fact(list, "Guest CU", num(frame.guest_cu));
        fact(list, "Syscall CU", num(frame.syscall_cu));
        fact(list, "Runtime CU", num(frame.runtime_cu));
        if (frame.heap_cu != null) fact(list, "Of which heap", cu(frame.heap_cu));
        if (frame.entry_remaining_cu != null) {
            fact(list, "Entry budget", cu(frame.entry_remaining_cu));
            if (frame.inclusive_cu != null) fact(list, "Exit budget", cu(frame.entry_remaining_cu - frame.inclusive_cu));
        }
        if (frame.entry_pc != null) fact(list, "Entry PC", String(frame.entry_pc));
        if (frame.last_pc != null) fact(list, "Last PC", String(frame.last_pc));
        fact(list, "Program ID", frame.program);
    }

    function render(id) {
        const changed = selection !== id;
        selection = id;
        cursor = id;
        for (let parent = id; parent != null;) {
            parent = frames.get(parent).parent;
            expanded.add(parent);
        }
        updateRows();
        if (changed) {
            if (tree.offsetWidth) rows.get(id).scrollIntoView({block: "nearest", inline: "nearest"});
            panel.parentElement.scrollTop = 0;
        }
        const open = panel.querySelector("details.inspector-section[open]") != null;
        panel.replaceChildren();
        const frame = frames.get(id);
        if (frame) frameLedger(frame);
        transactionLedger();
        if (frame) meterLedger(frame, open);
    }
    return {render, navigate, copy};
}

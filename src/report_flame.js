function createFlameGraph(onSelect) {
    const host = byId("flame-graph");
    const detail = byId("flame-detail");
    const layout = byId("flame-layout");
    const zoomButton = byId("flame-zoom");
    const resetButton = byId("flame-reset");
    const records = JSON.parse(byId("flame-data").textContent);
    const invocation = new Map();
    const owner = [];
    for (const [id, record] of records.entries()) {
        owner.push(record.frame ?? owner[record.parent] ?? null);
        if (record.frame != null) invocation.set(record.frame, id);
    }

    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("role", "group");
    svg.setAttribute("aria-label", "Compute unit flame graph");
    host.append(svg);
    let stacks, selected = null, cursor = 0, zoom = 0;
    let blocks = new Map();

    function buildLayout() {
        stacks = records.map((r, id) => {
            const parentFrame = owner[r.parent];
            const parent = layout.value === "cpi" && r.kind === "invocation"
                ? (invocation.get(parentFrame) ?? 0) : r.parent;
            const frame = frames.get(r.frame);
            const label = frame ? programName(frame.program) + " [" + r.frame + "]"
                : id === 0 ? "Transaction" : r.label.replace(/^(guest|syscall) /, "");
            const direct = BigInt(r.direct);
            return {parent, label, direct, cu: direct, children: []};
        });
        for (let id = stacks.length - 1; id > 0; id--) {
            const item = stacks[id];
            if (item.cu === 0n) continue;
            const parent = stacks[item.parent];
            parent.children.push(id);
            parent.cu += item.cu;
        }
        stacks[0].start = 0n;
        for (const item of stacks) {
            if (!item.children.length) continue;
            item.children.sort((a, b) => {
                const difference = stacks[b].cu - stacks[a].cu;
                return difference === 0n ? a - b : difference > 0n ? 1 : -1;
            });
            item.heaviest = item.children[0];
            let start = item.start + item.direct / 2n;
            // Pack smaller siblings around the hot branch, keeping its midpoint near the graph center.
            const target = stacks[0].cu - stacks[item.heaviest].cu;
            const left = [], right = [];
            let leftWidth = 0n;
            for (const child of item.children.slice(1)) {
                const width = stacks[child].cu;
                if (2n * (start + leftWidth) + width < target) {
                    left.push(child);
                    leftWidth += width;
                } else {
                    right.push(child);
                }
            }
            item.children = [...left.reverse(), item.heaviest, ...right];
            for (const child of item.children) {
                stacks[child].start = start;
                start += stacks[child].cu;
            }
        }
    }

    function share(cu) {
        return (100 * Number(cu) / Number(stacks[0].cu)).toFixed(1) + "%";
    }

    function costLabel(id) {
        const frame = frames.get(records[id].frame);
        return num(stacks[id].cu) + (frame && frame.inclusive_cu == null ? " observed CU" : " CU");
    }

    function description(id) {
        const item = stacks[id], record = records[id];
        const frame = frames.get(record.frame);
        const fields = [item.label, costLabel(id) + " (" + share(item.cu) + " of transaction)"];
        if (frame) {
            fields.push(frame.exclusive_cu == null ? "self CU unavailable" : num(frame.exclusive_cu) + " self CU");
            if (frame.succeeded != null) fields.push(frame.succeeded ? "succeeded" : "failed");
        } else if (id !== 0) {
            fields.push(num(item.direct) + " direct CU");
            if (owner[id] != null) fields.push(stacks[invocation.get(owner[id])].label);
        }
        return fields.join(" · ");
    }

    function showDetail(id) {
        let message;
        if (id != null) message = description(id);
        else if (selected != null && !invocation.has(selected)) {
            message = frames.get(selected)?.inclusive_cu === 0
                ? "This invocation consumed 0 CU." : "No measured CU for this invocation.";
        } else if (selected != null && blocks.size && !blocks.has(invocation.get(selected)) && zoom === 0) {
            message = "This frame is narrower than a pixel. Zoom to inspect its stack.";
        } else {
            message = layout.value === "cpi"
                ? "CPI first · Guest and syscall widths exclude child invocations."
                : "Call stacks · Child invocations sit at their observed call sites when available.";
        }
        detail.textContent = message;
        detail.title = message;
    }

    function element(tag, attrs) {
        const el = document.createElementNS(svg.namespaceURI, tag);
        for (const [key, value] of Object.entries(attrs)) el.setAttribute(key, value);
        return el;
    }

    function markCursor(moveFocus = false) {
        const tabStop = blocks.has(cursor) ? cursor : zoom;
        for (const [id, g] of blocks) {
            const current = id === tabStop;
            const isSelected = records[id].kind === "invocation" ? records[id].frame === selected : id === 0 && selected == null;
            g.classList.toggle("selected", isSelected);
            g.classList.toggle("cursor", current);
            g.setAttribute("tabindex", current ? "0" : "-1");
            g.setAttribute("aria-pressed", String(isSelected));
        }
        zoomButton.disabled = cursor === zoom || stacks[cursor].cu === 0n;
        if (moveFocus) (blocks.get(cursor) ?? blocks.get(zoom))?.focus({preventScroll: true});
    }

    const metrics = document.createElement("canvas").getContext("2d");
    const textWidths = new Map();
    function widthOf(text) {
        if (!textWidths.has(text)) textWidths.set(text, metrics.measureText(text).width);
        return textWidths.get(text);
    }

    function fitLabel(label, cost, percent, width) {
        const withCost = label + "  " + cost;
        for (const text of [withCost + " (" + percent + ")", withCost, label]) {
            if (widthOf(text) <= width) return text;
        }
        if (label.length <= 11 || width < widthOf("00000000")) return "";
        const chars = Array.from(label);
        let lo = 0, hi = chars.length;
        while (lo < hi) {
            const mid = Math.ceil((lo + hi) / 2);
            if (widthOf(chars.slice(0, mid).join("") + "…") <= width) lo = mid;
            else hi = mid - 1;
        }
        return chars.slice(0, lo).join("") + "…";
    }

    function draw() {
        const width = host.clientWidth;
        if (!width || !stacks[zoom].cu) return;
        const placements = [];
        let depthCount = 0;
        const scale = width / Number(stacks[zoom].cu);
        function place(id, depth) {
            const item = stacks[id];
            const size = Number(item.cu) * scale;
            if (size < 0.6) return;
            depthCount = Math.max(depthCount, depth + 1);
            placements.push({id, x: Number(item.start - stacks[zoom].start) * scale, size, depth});
            for (const child of item.children) place(child, depth + 1);
        }
        place(zoom, 0);
        const row = Math.max(19, Math.min(42, Math.floor((host.clientHeight - 2) / depthCount)));
        const height = row * depthCount;
        const hadFocus = svg.contains(document.activeElement);
        const probe = element("g", {class: "flame-block"});
        const sample = element("text", {});
        probe.append(sample);
        svg.append(probe);
        const style = getComputedStyle(sample);
        const font = style.fontWeight + " " + style.fontSize + " " + style.fontFamily;
        if (font !== metrics.font) {
            metrics.font = font;
            textWidths.clear();
        }
        probe.remove();
        const fragment = document.createDocumentFragment();
        blocks = new Map();
        for (const {id, x, size, depth} of placements) {
            const item = stacks[id], record = records[id];
            const g = element("g", {class: "flame-block", role: "button", "data-id": id, "data-kind": record.kind});
            if (record.frame != null) g.dataset.frame = record.frame;
            g.classList.toggle("alternate", depth % 2 === 1);
            const title = element("title", {});
            title.textContent = description(id);
            g.setAttribute("aria-label", title.textContent);
            const rect = element("rect", {x, y: row * depth, width: size, height: row - 1, rx: Math.min(4, size / 4)});
            g.append(title, rect);
            if (size > 48) {
                const label = fitLabel(item.label, costLabel(id), share(item.cu), size - 14);
                if (label) {
                    const text = element("text", {x: x + 7, y: row * (depth + 0.5), "dominant-baseline": "central", "aria-hidden": "true"});
                    text.textContent = label;
                    g.append(text);
                }
            }
            blocks.set(id, g);
            fragment.append(g);
        }
        svg.setAttribute("width", "100%");
        svg.setAttribute("height", height);
        svg.replaceChildren(fragment);
        markCursor(hadFocus);
    }

    function setZoom(id, keyboard = false) {
        if (id == null || !stacks[id].cu) return;
        zoom = cursor = id;
        host.scrollTop = 0;
        resetButton.hidden = id === 0;
        draw();
        if (keyboard) markCursor(true);
        showDetail(id);
    }

    function selectFrame(index, graphNode) {
        selected = index;
        const node = index == null ? 0 : invocation.get(index);
        if (graphNode == null && zoom !== 0 && !blocks.has(node)) setZoom(0);
        cursor = graphNode ?? node ?? zoom;
        markCursor();
        showDetail(graphNode);
    }

    function choose(id) {
        onSelect(owner[id], id);
    }

    function targetId(event) {
        const group = event.target.closest(".flame-block");
        return group ? Number(group.dataset.id) : null;
    }

    svg.addEventListener("click", event => {
        const id = targetId(event);
        if (id != null) choose(id);
    });
    svg.addEventListener("dblclick", event => {
        const id = targetId(event);
        if (id != null) setZoom(id);
    });
    svg.addEventListener("pointerover", event => showDetail(targetId(event)));
    svg.addEventListener("pointerleave", () => showDetail(null));
    svg.addEventListener("focusin", event => showDetail(targetId(event)));
    svg.addEventListener("focusout", () => showDetail(null));
    svg.addEventListener("keydown", event => {
        if (event.altKey || event.ctrlKey || event.metaKey) return;
        const id = targetId(event);
        if (id == null) return;
        const item = stacks[id];
        let next;
        switch (event.key.toLowerCase()) {
            case "arrowup": next = id === zoom ? id : item.parent; break;
            case "arrowdown": if (blocks.has(item.heaviest)) next = item.heaviest; break;
            case "arrowleft":
            case "arrowright": {
                const siblings = id === zoom ? [id] : stacks[item.parent].children.filter(child => blocks.has(child));
                next = siblings[siblings.indexOf(id) + (event.key === "ArrowLeft" ? -1 : 1)];
                break;
            }
            case "enter":
            case " ": choose(id); break;
            case "f": choose(id); setZoom(id, true); break;
            case "escape": setZoom(0, true); break;
            default: return;
        }
        if (next != null) {
            cursor = next;
            markCursor(true);
            blocks.get(next)?.scrollIntoView({block: "nearest", inline: "nearest"});
        }
        event.preventDefault();
        event.stopPropagation();
    });
    zoomButton.addEventListener("click", () => { choose(cursor); setZoom(cursor); });
    resetButton.addEventListener("click", () => setZoom(0));
    layout.addEventListener("change", () => {
        buildLayout();
        zoom = 0;
        cursor = invocation.get(selected) ?? 0;
        resetButton.hidden = true;
        host.scrollTop = 0;
        draw();
        showDetail(null);
    });
    buildLayout();
    if (stacks[0].cu === 0n) {
        const empty = document.createElement("p");
        empty.className = "flame-empty";
        empty.textContent = "No compute units were consumed.";
        host.replaceChildren(empty);
        layout.disabled = zoomButton.disabled = true;
    } else {
        draw();
        new ResizeObserver(draw).observe(host);
        showDetail(null);
    }
    return {
        selectFrame,
        focusFrame(index) { setZoom(index == null ? 0 : invocation.get(index)); },
        resetZoom() { setZoom(0); }
    };
}

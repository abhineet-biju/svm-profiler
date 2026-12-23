function createReportTables({profile, container, onSelectFrame}) {
    const location = item => item?.file ? item.file + (item.line == null ? "" : ":" + item.line) : "";
    const sourceName = item => item?.function || location(item);
    const views = {
        functions: ["Functions", "Filter by function, syscall or PC"],
        sites: ["Source sites", "Filter by function, phase, file or PC"],
        syscalls: ["Syscalls", "Filter by syscall or PC"],
        phases: ["Phases", "Filter by phase"],
        logs: ["Program logs", "Filter logs"],
        accounts: ["Account changes", "Filter by address or owner"],
        coverage: ["CU coverage", "Filter coverage"],
        provenance: ["Replay provenance", "Filter provenance"],
    };
    const frameViews = new Set(["functions", "sites", "syscalls", "phases"]);
    const pageSize = 30;
    let view = "functions", lastFrameView = view, page = 0, frame, siteScope;
    let syscallNames = new Map();

    const header = make("header", null, "detail-head");
    const picker = make("select", null, "detail-view");
    picker.setAttribute("aria-label", "Detail view");
    for (const [name, keys] of [["Invocation", [...frameViews]], ["Transaction", ["logs", "accounts", "coverage", "provenance"]]]) {
        const group = make("optgroup");
        group.label = name;
        for (const key of keys) {
            const option = make("option", views[key][0]);
            option.value = key;
            group.append(option);
        }
        picker.append(group);
    }
    picker.addEventListener("change", () => selectView(picker.value));
    const search = make("input", null, "detail-search");
    search.type = "search";
    search.addEventListener("input", () => { page = 0; render(); });
    const context = make("span", null, "detail-context");
    header.append(picker, context, search);
    const scroll = make("div", null, "detail-scroll");
    const pager = make("div", null, "detail-pager");
    container.replaceChildren(header, scroll, pager);

    function selectView(name, scope = null) {
        if (!Object.hasOwn(views, name) || (!frame && frameViews.has(name))) return;
        view = name;
        if (frameViews.has(name)) lastFrameView = name;
        picker.value = name;
        context.hidden = !frameViews.has(view);
        if (!context.hidden) {
            context.textContent = "Frame [" + frame.index + "]";
            context.title = context.textContent + " · " + programName(frame.program);
        }
        search.value = "";
        search.hidden = !views[name][1];
        search.placeholder = "Filter " + views[name][0].toLowerCase();
        search.setAttribute("aria-label", views[name][1] || search.placeholder);
        search.title = search.getAttribute("aria-label");
        siteScope = scope;
        page = 0;
        render();
    }

    function entryPc(stack) { return frame.stacks[stack - 1]?.target_pc ?? frame.entry_pc; }

    function selectFrame(next) {
        if (frame === next) return;
        const wasRoot = !frame;
        frame = next;
        syscallNames = new Map();
        for (const call of frame?.syscalls || []) {
            if (call.stack == null) continue;
            const pc = entryPc(call.stack);
            if (!syscallNames.has(pc)) syscallNames.set(pc, new Set());
            syscallNames.get(pc).add(call.name);
        }
        picker.firstElementChild.disabled = !frame;
        selectView(frame ? (wasRoot ? lastFrameView : view) : (frameViews.has(view) ? "logs" : view));
    }

    function showSites(scope) {
        selectView("sites", scope);
        search.focus({preventScroll:true});
    }

    const note = text => make("p", text, "detail-note");
    const numeric = value => make("td", num(value), "numeric");

    function cost(value, kind = "guest") {
        const cell = numeric(value);
        cell.classList.add(kind);
        cuMeter(cell, value, frame.inclusive_cu ?? profile.transaction_cu);
        return cell;
    }

    function facts(cell, entries) {
        const dl = make("dl", null, "detail-facts");
        for (const [name, value] of entries) {
            if (cell === scroll && !(name + " " + value).toLowerCase().includes(search.value.trim().toLowerCase())) continue;
            dl.append(make("dt", name), make("dd", value));
        }
        if (!dl.childElementCount) { cell.append(note("No matches.")); return; }
        cell.append(dl);
    }

    function disclose(row, label, build) {
        let detail;
        const toggle = button(label, () => {
            if (detail) { detail.remove(); detail = null; }
            else {
                detail = make("tr", null, "detail-expanded");
                const box = detail.insertCell();
                box.colSpan = row.cells.length;
                build(box);
                row.after(detail);
            }
            toggle.setAttribute("aria-expanded", String(Boolean(detail)));
        }, "detail-disclosure");
        toggle.setAttribute("aria-expanded", "false");
        const cell = row.insertCell();
        cell.append(toggle);
        return cell;
    }

    function excerpt(cell, loc, seen) {
        const file = profile.sources?.files?.[loc?.file], line = loc?.line;
        if (!file?.lines || !Object.hasOwn(file.lines, line)) return;
        const key = JSON.stringify([loc.file, line]);
        if (seen.has(key)) return;
        seen.add(key);
        const block = make("details", null, "detail-excerpt"), code = make("pre");
        block.append(make("summary", "Working-tree excerpt · " + file.relative_path + ":" + line));
        for (let i = Math.max(1, line - 2); i <= line + 2; i++) {
            if (Object.hasOwn(file.lines, i)) code.append(make("span", i + "  " + file.lines[i] + "\n", i === line ? "target-line" : ""));
        }
        block.append(code);
        cell.append(block);
    }

    function callerStack(cell, id, seen) {
        const entries = [];
        while (id) {
            const entry = frame.stacks[id - 1];
            if (!entry || entry.parent >= id) break;
            entries.push(entry);
            id = entry.parent;
        }
        if (entries.length) cell.append(make("h3", "Caller stack"));
        for (const entry of entries.reverse()) {
            const physical = entry.source.slice().reverse();
            cell.append(note([physical.map(item => item.function).find(Boolean), physical.map(location).find(Boolean),
                "PC " + entry.call_pc + " → " + entry.target_pc].filter(Boolean).join(" · ")));
            excerpt(cell, physical.find(item => item.file && item.line), seen);
        }
    }

    function pcHits(cell, site) {
        const entries = Object.entries(site.pc_hits);
        const list = note("");
        const more = button("Show more PCs", append, "detail-disclosure");
        let count = 0;
        function append() {
            const block = entries.slice(count, count + 40).map(([pc, hits]) => {
                const missing = site.pc_hits_without_guest_cu?.[pc];
                return pc + " × " + num(hits) + (missing ? " (" + num(hits - missing) + " guest CU)" : "");
            });
            list.append((count ? " · " : "") + block.join(" · "));
            count += block.length;
            more.hidden = count >= entries.length;
        }
        cell.append(make("h3", "PC × trace hits"), list, more);
        append();
    }

    function siteName(site) {
        const pcs = Object.keys(site.pc_hits);
        return site.source.map(sourceName).find(Boolean) || "PC " + pcs[0] + (pcs.length > 1 ? " +" + num(pcs.length - 1) : "");
    }

    function siteRow(site, row) {
        const cell = disclose(row, siteName(site), box => {
            const seen = new Set();
            if (site.phase) {
                const {name, caller, source_index} = site.phase;
                const evidence = (caller == null ? site.source : frame.stacks[caller - 1]?.source)?.[source_index];
                box.append(make("h3", name), note([caller == null ? "Source match" : "Caller match", evidence?.function, location(evidence)].filter(Boolean).join(" · ")));
            }
            if (site.source.length) box.append(make("h3", "Source and inline frames"));
            for (const item of site.source) {
                box.append(note([item.function, location(item), item.phase].filter(Boolean).join(" · ")));
                excerpt(box, item, seen);
            }
            callerStack(box, site.stack, seen);
            pcHits(box, site);
        });
        const caption = [site.source.map(location).find(Boolean), site.phase?.name].filter(Boolean).join(" · ");
        if (caption) cell.append(note(caption));
        row.append(cost(site.guest_cu), cost(site.syscall_cu, "syscall"));
    }

    function functionRow({fn, rank}, row) {
        row.append(numeric(rank));
        disclose(row, fn.name || String(fn.entry_pc), box => {
            facts(box, [["Entry PC", fn.entry_pc], ["Calls", num(fn.calls)], ["Observed steps", num(fn.observed_instructions)],
                ["Guest CU", num(fn.guest_cu)], ["Syscall CU", num(fn.syscall_cu)], ["Inclusive CU", num(fn.inclusive_cu)]]);
            box.append(note("Self CU includes this function’s guest and syscall charges. Inclusive CU adds its guest callees within this invocation."));
            const names = syscallNames.get(fn.entry_pc);
            if (names) box.append(note([...names].join(", ")));
            box.append(button("Source sites for PC " + fn.entry_pc, () => showSites({pc:fn.entry_pc}), "detail-disclosure"));
        });
        row.append(cost(fn.guest_cu + fn.syscall_cu));
    }

    function syscallRow(call, row) {
        const cell = disclose(row, call.name, box => {
            const seen = new Set();
            facts(box, [["Trace index", num(call.trace_index)], ["Guest CU settled at entry", num(call.guest_batch_cu)]]);
            if (call.error) box.append(note(call.error));
            for (const id of call.child_frames) box.append(button("Go to frame [" + id + "]", () => onSelectFrame(id), "detail-disclosure"));
            const site = frame.sites.find(item => item.stack === call.stack && Object.hasOwn(item.pc_hits, call.pc));
            for (const loc of site?.source || []) excerpt(box, loc, seen);
            callerStack(box, call.stack, seen);
        });
        if (call.error) cell.append(note("Failed"));
        if (call.pda_attempts != null) cell.append(note(num(call.pda_attempts) + (call.pda_attempts === 1 ? " PDA bump attempt" : " PDA bump attempts")));
        row.append(make("td", call.pc ?? "—", "numeric"), cost(call.exclusive_cu, "syscall"), cost(call.inclusive_cu, "syscall"));
    }

    function paginate(rows, headers, draw, empty) {
        if (!rows.length) { scroll.append(note(search.value.trim() ? "No matches." : empty)); return; }
        const node = make("table", null, "detail-table");
        node.setAttribute("aria-label", views[view][0] + (frameViews.has(view) ? " for frame " + frame.index : ""));
        const head = node.createTHead().insertRow(), body = node.createTBody(), start = page * pageSize;
        rows.slice(start, start + pageSize).forEach(item => draw(item, body.insertRow()));
        headers.forEach((label, i) => {
            const th = make("th", label, body.rows[0].cells[i].classList.contains("numeric") ? "numeric" : "");
            th.scope = "col";
            head.append(th);
        });
        scroll.append(node);
        if (rows.length <= pageSize) return;
        pager.append(make("span", (start + 1) + "–" + Math.min(start + pageSize, rows.length) + " of " + num(rows.length)));
        for (const [name, step] of [["Previous", -1], ["Next", 1]]) {
            const control = button(name, () => {
                page += step;
                render();
                const next = pager.querySelector('[data-step="' + step + '"]:enabled') || pager.querySelector("button:enabled");
                next?.focus({preventScroll:true});
            });
            control.dataset.step = step;
            control.disabled = step < 0 ? page === 0 : start + pageSize >= rows.length;
            pager.append(control);
        }
    }

    function phaseTable(matches) {
        const {classified_cu, runtime_cu, rows} = frame.phases;
        scroll.append(note(num(classified_cu) + " CU matched a phase in this invocation."));
        const phases = rows.filter(item => matches(item.name));
        if (runtime_cu !== 0 && matches("Runtime / unresolved")) phases.push({name:"Runtime / unresolved", runtime:true});
        paginate(phases, ["Phase", "Guest CU", "Syscall CU", "Runtime CU"], (phase, row) => {
            const cell = row.insertCell();
            if (phase.runtime) cell.textContent = phase.name;
            else cell.append(button(phase.name, () => showSites({phase:phase.name}), "detail-disclosure"));
            row.append(cost(phase.guest_cu), cost(phase.syscall_cu, "syscall"), cost(phase.runtime ? runtime_cu : null, "runtime"));
        }, "No measured phase costs.");
    }

    function accountRow(change, row) {
        disclose(row, change.address, box => {
            for (const [label, state] of [["Before", change.before], ["After", change.after]]) {
                box.append(make("h3", label));
                if (!state) { box.append(note("Absent")); continue; }
                facts(box, [["Owner", state.owner], ["Lamports", num(state.lamports)], ["Data length", num(state.data_len) + " B"],
                    ["Data SHA-256", state.data_sha256], ["Executable", state.executable ? "Yes" : "No"], ["Rent epoch", num(state.rent_epoch)]]);
            }
        });
        for (const state of [change.before, change.after]) row.append(make("td", state ? num(state.lamports) : "Absent", "numeric"));
    }

    function provenance() {
        const entries = [["Runtime", profile.runtime], ["Input SHA-256", profile.input_sha256], ["Feature set SHA-256", profile.feature_set_sha256]];
        for (const [id, digest] of Object.entries(profile.program_sha256)) entries.push(["Program ELF", id + "\n" + digest]);
        if (profile.sources) {
            const count = Object.keys(profile.sources.files).length;
            entries.push(["Working-tree excerpts", num(count) + (count === 1 ? " Rust file" : " Rust files") + ". Local files may differ from the build."
                + (profile.sources.truncated ? " Source capture reached its size limit." : "")]);
        }
        const node = profile.node_observation;
        if (node) {
            entries.push(["Node observation SDK", node.sdk], ["Node comparison", node.differences.join("\n") || "Recorded fields match"]);
            if (node.post_accounts_recorded === false) entries.push(["Source post-accounts", "Unavailable in the failed Node simulation"]);
            if (node.limitations.length) entries.push(["Node capture limitations", node.limitations.join("\n")]);
        }
        const a = profile.archive;
        if (a) {
            entries.push(["Historical transaction", "Slot " + a.slot + " · index " + a.transaction_index], ["Signature", a.signature], ["Blockhash", a.blockhash],
                ["Captured state", "Slot " + a.boundary_slot + (a.after_transaction_index == null ? " close" : " after transaction " + a.after_transaction_index)],
                ["Account reads", num(a.captured_accounts)], ["Clock source", a.clock_source]);
            for (const [name, values] of [["Absent accounts", a.absent_accounts], ["Missing sysvars", a.missing_sysvars], ["Runtime limitations", a.runtime_limitations]]) {
                if (values.length) entries.push([name, values.join("\n")]);
            }
        }
        facts(scroll, entries);
    }

    function render() {
        scroll.replaceChildren(); pager.replaceChildren(); scroll.scrollTop = 0;
        const query = search.value.trim().toLowerCase();
        const matches = value => !query || String(value ?? "").toLowerCase().includes(query);
        if (view === "provenance") { provenance(); return; }
        if (view === "coverage") {
            const mapped = profile.source_line_cu;
            const share = profile.transaction_cu ? " (" + (100 * mapped / profile.transaction_cu).toFixed(1) + "%)" : "";
            facts(scroll, [["Transaction CU", num(profile.transaction_cu)], ["CU mapped to source lines", num(mapped) + share], ["Unattributed CU", num(profile.unattributed_cu)]]);
            return;
        }
        if (view === "logs") {
            const logs = profile.logs.map((text, index) => ({text, index})).filter(item => matches(item.text));
            paginate(logs, ["#", "Log message"], (log, row) => row.append(numeric(log.index + 1), make("td", log.text)), "No program logs recorded.");
        } else if (view === "accounts") {
            const changes = profile.outcome.accounts.filter(item => [item.address, item.before?.owner, item.after?.owner].some(matches));
            paginate(changes, ["Account", "Before (lamports)", "After (lamports)"], accountRow, "No committed account changes.");
        } else if (view === "functions") {
            const functions = [];
            frame.functions.forEach((fn, index) => {
                if (matches(fn.name) || matches(fn.entry_pc) || [...(syscallNames.get(fn.entry_pc) || [])].some(matches)) {
                    functions.push({fn, rank:index + 1});
                }
            });
            const hasNames = frame.functions.some(fn => fn.name);
            paginate(functions, ["#", hasNames ? "Function / PC" : "Entry PC", "Self CU"], functionRow, "No guest functions executed in this invocation.");
        } else if (view === "sites") {
            if (siteScope) {
                const scope = make("div", siteScope.phase ?? ("Entry PC " + siteScope.pc), "detail-scope");
                scope.append(button("Clear", () => { siteScope = null; page = 0; render(); }));
                scroll.append(scope);
            }
            const sites = frame.sites.filter(site => {
                if (siteScope?.pc != null && entryPc(site.stack) !== siteScope.pc) return false;
                if (siteScope?.phase && (site.phase?.name || "Unclassified") !== siteScope.phase) return false;
                return !query || matches(siteName(site)) || matches(site.phase?.name || "Unclassified") || Object.hasOwn(site.pc_hits, query)
                    || site.source.some(loc => [loc.function, location(loc), loc.phase].some(matches));
            }).sort((a, b) => (b.guest_cu + b.syscall_cu) - (a.guest_cu + a.syscall_cu));
            paginate(sites, ["Source or PC group", "Guest CU", "Syscall CU"], siteRow, "No guest source sites in this invocation.");
        } else if (view === "syscalls") {
            const calls = frame.syscalls.filter(call => matches(call.name) || matches(call.pc));
            paginate(calls, ["Syscall", "PC", "Self CU", "Inclusive CU"], syscallRow, "No syscalls recorded in this invocation.");
        } else if (view === "phases") phaseTable(matches);
    }

    return {selectFrame, selectView};
}

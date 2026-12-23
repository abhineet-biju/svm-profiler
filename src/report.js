const byId = id => document.getElementById(id);
const profile = JSON.parse(byId("data").textContent, (_key, value, context) => {
    if (typeof value === "number" && Number.isInteger(value) && !Number.isSafeInteger(value)) {
        return context?.source ? BigInt(context.source) : null;
    }
    return value;
});
const frames = new Map(profile.frames.map(frame => [frame.index, frame]));
const formatter = new Intl.NumberFormat("en-US");
const num = value => value == null ? "—" : formatter.format(value);

function programName(address) {
    return programNames.get(address) || (address.length > 19 ? address.slice(0, 9) + "…" + address.slice(-5) : address);
}

function make(tag, text, cls) {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (cls) node.className = cls;
    return node;
}

function button(label, fn, cls) {
    const element = make("button", label, cls);
    element.type = "button";
    element.addEventListener("click", fn);
    return element;
}

function cuMeter(node, value, total) {
    if (value == null || !total) return;
    const share = 100 * Number(value) / Number(total);
    node.style.setProperty("--share", Math.min(100, share) + "%");
    node.classList.add("cu-meter");
    node.title = num(value) + " CU · " + share.toFixed(2) + "% of " + num(total) + " CU";
}

function renderSummary() {
    byId("total-cu").textContent = num(profile.transaction_cu);
    byId("fee").textContent = num(profile.outcome.fee);
    byId("slot").textContent = String(profile.slot);
    byId("frame-count").textContent = num(profile.frames.length);
    const totals = {Guest: 0, Syscall: 0, Runtime: 0};
    for (const frame of profile.frames) {
        totals.Guest += frame.guest_cu;
        totals.Syscall += frame.syscall_cu;
        totals.Runtime += frame.runtime_cu ?? 0;
    }
    if (profile.unattributed_cu) totals.Unattributed = profile.unattributed_cu;
    for (const [label, value] of Object.entries(totals)) {
        const kind = label.toLowerCase();
        const segment = make("span", null, kind);
        segment.style.flexGrow = value;
        byId("cu-bar").append(segment);
        const key = make("span", null, kind);
        key.append(make("i", null, "swatch"), label, make("b", num(value)));
        key.title = profile.transaction_cu ? (100 * value / profile.transaction_cu).toFixed(2) + "% of transaction CU" : "0 CU";
        byId("cu-key").append(key);
    }
}
renderSummary();

let noticeTimer;
function notify(message) {
    const notice = byId("notice");
    clearTimeout(noticeTimer);
    notice.textContent = message;
    noticeTimer = setTimeout(() => { notice.textContent = ""; }, 3500);
}

function showPane(pane) {
    document.body.dataset.pane = pane;
    for (const tab of document.querySelectorAll(".pane-switch button")) {
        tab.setAttribute("aria-pressed", String(tab.dataset.pane === pane));
    }
}

let selection = null;
function selectFrame(id, graphNode) {
    if (id != null && !frames.has(id)) return;
    selection = id;
    inspector.render(id);
    chart.selectFrame(id, graphNode);
    tables.selectFrame(frames.get(id) ?? null);
}

function focusFrame(id) {
    showPane("stack");
    chart.focusFrame(id);
}

const chart = createFlameGraph(selectFrame);
const tables = createReportTables({profile, container: byId("details"), onSelectFrame: selectFrame});
const inspector = createInspector({profile, frames, programName, num, selectFrame, notify});
byId("report-status").addEventListener("click", () => showPane("frame"));
document.title = profile.name + " · SVM Profiler";
byId("report-name").textContent = profile.name;
byId("report-name").title = profile.name;

let hottest = null;
for (const frame of profile.frames) {
    if (frame.exclusive_cu > 0 && (!hottest || frame.exclusive_cu > hottest.exclusive_cu)) hottest = frame;
}
selectFrame(hottest?.index ?? profile.outcome.failure_path?.at(-1) ?? profile.frames[0]?.index ?? null);

for (const tab of document.querySelectorAll(".pane-switch button")) {
    tab.addEventListener("click", () => showPane(tab.dataset.pane));
}
const mismatch = byId("mismatch");
if (profile.node_observation?.differences.length) {
    mismatch.hidden = false;
    mismatch.addEventListener("click", () => {
        showPane("stack");
        tables.selectView("provenance");
    });
}
const help = byId("help");
byId("help-button").addEventListener("click", () => help.showModal());
byId("copy-button").addEventListener("click", () => inspector.copy());
byId("focus-button").addEventListener("click", () => focusFrame(selection));
help.addEventListener("click", event => {
    if (event.target !== help) return;
    const rect = help.getBoundingClientRect();
    if (event.clientX < rect.left || event.clientX > rect.right ||
        event.clientY < rect.top || event.clientY > rect.bottom) help.close();
});

document.addEventListener("keydown", event => {
    if (event.defaultPrevented || event.ctrlKey || event.altKey || event.metaKey || help.open ||
        event.target.closest("input, textarea, select, [contenteditable=true]")) return;
    const key = event.key;
    const inTree = event.target === document.body || event.target.closest("#invocation-tree");
    if (key === "?") help.showModal();
    else if (key.toLowerCase() === "f") focusFrame(selection);
    else if (key.toLowerCase() === "c") inspector.copy();
    else if (key === "Escape") chart.resetZoom();
    else if (!inTree || !byId("tree-pane").offsetWidth || !inspector.navigate(key)) return;
    event.preventDefault();
});

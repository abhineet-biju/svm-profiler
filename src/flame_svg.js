(() => {
  const chart = document.currentScript?.ownerSVGElement || document.documentElement;
  const plot = chart.querySelector("#frames");
  const axis = chart.querySelector("#axis");
  const detail = chart.querySelector("#detail");
  const reset = chart.querySelector("#reset");
  const width = Number(plot.dataset.width);
  const margin = Number(plot.dataset.margin);
  const row = Number(plot.dataset.row);
  const top = Number(plot.dataset.top);
  const footer = Number(plot.dataset.footer);
  const frames = Array.from(plot.children, el => {
    const box = el.querySelector("svg");
    const text = box.querySelector("text");
    return {
      el, box, text, label: el.querySelector("title").textContent.split("\n")[0], children: [],
      start: BigInt(el.dataset.start), cu: BigInt(el.dataset.cu), own: BigInt(el.dataset.own), ownKind: el.dataset.ownKind,
      depth: Number(el.dataset.depth), parent: Number(el.dataset.parent)
    };
  });
  frames.forEach((f, i) => {
    f.el.dataset.index = i;
    if (f.parent >= 0) frames[f.parent].children.push(i);
  });
  let zoom = 0, current = 0;
  const units = v => v.toLocaleString("en-US");
  function inspect(i) {
    const f = frames[i];
    const pct = (100 * Number(f.cu) / Number(frames[0].cu)).toFixed(2);
    detail.textContent = f.label + "   ·   " + units(f.cu) + " CU inclusive   ·   " +
      units(f.own) + " CU " + f.ownKind + "   ·   " + pct + "% of transaction";
  }
  function select(i) {
    frames[current].el.setAttribute("tabindex", "-1");
    current = i;
    frames[i].el.setAttribute("tabindex", "0");
    frames[i].el.focus({preventScroll:true});
    inspect(i);
  }
  function focusBranch(i) {
    zoom = i;
    const parent = frames[i];
    let end = i + 1, depth = parent.depth;
    while (end < frames.length && frames[end].depth > parent.depth) {
      depth = Math.max(depth, frames[end++].depth);
    }
    frames.forEach((f, j) => {
      const show = j >= i && j < end;
      f.el.style.display = show ? "" : "none";
      if (!show) return;
      const extent = width * Number(f.cu) / Number(parent.cu);
      f.box.setAttribute("x", margin + width * Number(f.start - parent.start) / Number(parent.cu));
      f.box.setAttribute("y", top + (depth - f.depth) * row);
      f.box.setAttribute("width", extent);
      const label = Array.from(f.label.replace(/^(guest |syscall )/, ""));
      const columns = Math.max(0, Math.floor((extent - 10) / 6.7));
      f.text.textContent = label.length <= columns ? label.join("") :
        columns >= 7 ? label.slice(0, columns - 1).join("") + "…" : "";
    });
    const bottom = top + (depth - parent.depth + 1) * row;
    chart.setAttribute("height", bottom + footer);
    chart.viewBox.baseVal.height = bottom + footer;
    axis.setAttribute("transform", "translate(0 " + bottom + ")");
    axis.querySelectorAll(".tick").forEach((tick, q) => {
      tick.textContent = units(parent.cu * BigInt(q) / 4n) + " CU";
    });
    reset.setAttribute("aria-disabled", String(i === 0));
    reset.setAttribute("tabindex", i === 0 ? "-1" : "0");
    select(i);
  }
  function frameId(event) {
    const el = event.target.closest(".frame");
    return el ? Number(el.dataset.index) : null;
  }
  plot.addEventListener("pointerover", event => {
    const i = frameId(event);
    if (i !== null) inspect(i);
  });
  plot.addEventListener("pointerleave", () => inspect(current));
  plot.addEventListener("focusin", event => {
    const i = frameId(event);
    if (i !== null) inspect(i);
  });
  plot.addEventListener("click", event => {
    const i = frameId(event);
    if (i !== null) focusBranch(i);
  });
  reset.addEventListener("click", () => focusBranch(0));
  chart.addEventListener("keydown", event => {
    if (event.key === "Escape") {
      focusBranch(Math.max(0, frames[zoom].parent));
    } else if (event.target.closest("#reset") && (event.key === "Enter" || event.key === " ")) {
      focusBranch(0);
    } else {
      const i = frameId(event);
      if (i === null) return;
      const f = frames[i];
      if (event.key === "Enter" || event.key === " ") focusBranch(i);
      else if (event.key === "Home") focusBranch(0);
      else if (event.key === "ArrowUp") select(f.children[0] ?? i);
      else if (event.key === "ArrowDown") select(i === zoom ? i : f.parent);
      else if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        const siblings = i === zoom ? [i] : frames[f.parent].children;
        const next = siblings.indexOf(i) + (event.key === "ArrowLeft" ? -1 : 1);
        select(siblings[next] ?? i);
      } else return;
    }
    event.preventDefault();
  });
})();

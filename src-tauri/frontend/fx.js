// Boostora FX layer: particles, spotlight, tilt, ripple, CPU reactor. Pure JS, no deps.
const root = document.documentElement;
const reduced = () => root.dataset.motion === "reduced" || matchMedia("(prefers-reduced-motion: reduce)").matches;
const eco = () => document.getElementById("btn-toggle-eco")?.getAttribute("aria-pressed") === "true";
const boosting = () => document.getElementById("hero-banner")?.classList.contains("boosting");

// Splash intro
window.addEventListener("load", () => {
  const s = document.getElementById("splash");
  if (!s) return;
  setTimeout(() => s.classList.add("done"), reduced() ? 0 : 1300);
  setTimeout(() => s.remove(), 2100);
});

// Particle field (pauses when hidden / eco / reduced motion)
(function particles() {
  const c = document.getElementById("fx-canvas");
  if (!c) return;
  const ctx = c.getContext("2d");
  let w = 0, h = 0, mx = -999, my = -999, last = 0;
  const N = 55;
  const ps = Array.from({ length: N }, () => ({ x: Math.random(), y: Math.random(), vx: (Math.random() - .5) * .00018, vy: (Math.random() - .5) * .00018 }));
  const resize = () => { const d = devicePixelRatio || 1; w = c.width = innerWidth * d; h = c.height = innerHeight * d; };
  resize(); addEventListener("resize", resize);
  addEventListener("pointermove", (e) => { const d = devicePixelRatio || 1; mx = e.clientX * d; my = e.clientY * d; });
  function frame(t) {
    requestAnimationFrame(frame);
    if (document.hidden || reduced() || eco() || t - last < 33) return;
    last = t;
    ctx.clearRect(0, 0, w, h);
    const col = boosting() ? "52,211,153" : "34,211,238";
    for (const p of ps) {
      p.x = (p.x + p.vx * 33 + 1) % 1; p.y = (p.y + p.vy * 33 + 1) % 1;
      const x = p.x * w, y = p.y * h;
      ctx.fillStyle = `rgba(${col},.55)`; ctx.beginPath(); ctx.arc(x, y, 1.6, 0, 6.3); ctx.fill();
      const dm = Math.hypot(x - mx, y - my);
      if (dm < 220) { ctx.strokeStyle = `rgba(${col},${.35 * (1 - dm / 220)})`; ctx.beginPath(); ctx.moveTo(x, y); ctx.lineTo(mx, my); ctx.stroke(); }
      for (const q of ps) { const d = Math.hypot(x - q.x * w, y - q.y * h); if (d < 130) { ctx.strokeStyle = `rgba(${col},${.12 * (1 - d / 130)})`; ctx.beginPath(); ctx.moveTo(x, y); ctx.lineTo(q.x * w, q.y * h); ctx.stroke(); } }
    }
  }
  requestAnimationFrame(frame);
})();

// Spotlight + 3D tilt + ripple (event delegation)
addEventListener("pointermove", (e) => {
  const g = e.target.closest?.(".glass, .profile-item");
  if (g) { const r = g.getBoundingClientRect(); g.style.setProperty("--mx", `${e.clientX - r.left}px`); g.style.setProperty("--my", `${e.clientY - r.top}px`); }
  const k = e.target.closest?.(".kpi");
  if (k && !reduced()) { const r = k.getBoundingClientRect(); const px = (e.clientX - r.left) / r.width - .5, py = (e.clientY - r.top) / r.height - .5; k.style.transform = `perspective(700px) rotateX(${-py * 8}deg) rotateY(${px * 10}deg) translateY(-2px)`; }
});
addEventListener("pointerout", (e) => { const k = e.target.closest?.(".kpi"); if (k) k.style.transform = ""; });
addEventListener("pointerdown", (e) => {
  const b = e.target.closest?.("button"); if (!b || reduced()) return;
  const r = b.getBoundingClientRect(), s = Math.max(r.width, r.height), el = document.createElement("span");
  el.className = "ripple"; el.style.cssText = `width:${s}px;height:${s}px;left:${e.clientX - r.left - s / 2}px;top:${e.clientY - r.top - s / 2}px`;
  b.appendChild(el); setTimeout(() => el.remove(), 650);
});

// Flash metric values on change
const mo = new MutationObserver((ms) => ms.forEach((m) => { const t = m.target.parentElement?.closest(".metric-value"); if (t) { t.classList.remove("flash"); void t.offsetWidth; t.classList.add("flash"); } }));
document.querySelectorAll(".metric-value").forEach((el) => mo.observe(el, { childList: true, characterData: true, subtree: true }));

// CPU Reactor: radial live map built from #core-grid tiles
(function reactor() {
  const grid = document.getElementById("core-grid"), svg = document.getElementById("reactor");
  if (!grid || !svg) return;
  const NS = "http://www.w3.org/2000/svg";
  let sig = "";
  const el = (n, a = {}, t) => { const e = document.createElementNS(NS, n); for (const k in a) e.setAttribute(k, a[k]); if (t != null) e.textContent = t; return e; };
  function build() {
    const tiles = [...grid.querySelectorAll(".core-tile")].map((t) => ({
      id: t.querySelector(".core-top span")?.textContent.replace("CPU ", "") ?? "?",
      role: [...t.classList].find((c) => c.startsWith("role-")) ?? "role-idle",
      e: !!t.querySelector(".core-tag.ecore"), title: t.title,
    }));
    const live = boosting();
    const s = tiles.map((t) => t.role + t.e).join("|") + live;
    if (s === sig) return; sig = s;
    svg.replaceChildren();
    const defs = el("defs"); const g = el("radialGradient", { id: "orbGrad" });
    g.append(el("stop", { offset: "0%", "stop-color": live ? "#34d399" : "#22d3ee", "stop-opacity": ".55" }), el("stop", { offset: "100%", "stop-color": "#0b1220", "stop-opacity": ".9" }));
    defs.append(g); svg.append(defs);
    let outer = tiles.filter((t) => !t.e), inner = tiles.filter((t) => t.e);
    if (!inner.length && outer.length > 12) { inner = outer.slice(Math.ceil(outer.length / 2)); outer = outer.slice(0, Math.ceil(outer.length / 2)); }
    const rings = [[outer, 150], [inner, 98]];
    rings.forEach(([, r]) => svg.append(el("circle", { cx: 200, cy: 200, r, class: "reactor-ring" })));
    const spin = el("g", { class: "reactor-spin" + (live ? " fast" : "") });
    spin.append(el("circle", { cx: 200, cy: 200, r: 58, fill: "none", stroke: live ? "#34d399" : "#22d3ee", "stroke-width": 1.5, "stroke-dasharray": "10 8", opacity: .7 }));
    svg.append(spin);
    const nodes = el("g");
    rings.forEach(([list, r]) => list.forEach((t, i) => {
      const a = (i / list.length) * Math.PI * 2 - Math.PI / 2, x = 200 + r * Math.cos(a), y = 200 + r * Math.sin(a);
      if (t.role !== "role-idle") svg.append(el("line", { x1: 200, y1: 200, x2: x, y2: y, class: "rlink" + (t.role === "role-background" ? " bg" : "") }));
      const n = el("g", { class: `rnode ${t.role}${t.e ? " ecore" : ""}`, transform: `translate(${x.toFixed(1)} ${y.toFixed(1)})` });
      n.append(el("title", {}, t.title), el("circle", { r: 12 }), el("text", {}, t.id));
      nodes.append(n);
    }));
    svg.append(nodes, el("circle", { cx: 200, cy: 200, r: 50, class: "rcore-orb" }),
      el("text", { x: 200, y: 198, class: "rcore-label" }, live ? "BOOST" : "STANDBY"),
      el("text", { x: 200, y: 214, class: "rcore-sub" }, `${tiles.length} THREADS`));
    const game = tiles.filter((t) => t.role === "role-game").length, bg = tiles.filter((t) => t.role === "role-background").length;
    const side = document.getElementById("reactor-stats");
    if (side) side.innerHTML = `<div class="stat-chip"><b>${game}</b><span>threads reservadas ao jogo</span></div><div class="stat-chip"><b>${bg}</b><span>threads para background</span></div><div class="stat-chip"><b>${tiles.filter((t) => t.e).length}</b><span>E-Cores detetados</span></div>`;
  }
  new MutationObserver(build).observe(grid, { childList: true });
  new MutationObserver(() => { sig = ""; build(); }).observe(document.getElementById("hero-banner"), { attributes: true, attributeFilter: ["class"] });
  build();
})();

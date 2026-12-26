"use strict";
// ---------- the library: what needs you on top, then everything, as posters or as strips ----------
const F = {kind: "all", view: store.get("view", "posters"), sort: store.get("sort", "need"), f: "all", q: "", limit: 0};
const PAGE = 200;
const FILTERS = [["all", "Everything"], ["missing", "Missing subtitles"], ["has", "Has subtitles"], ["picture", "Only a picture subtitle"], ["look", "Needs a look"], ["failed", "Failed last time"],
  ["notsynced", "Timing never checked"], ["synced", "Timing checked"], ["builtin", "Has built-in subtitles"], ["languages", "Multi Language Videos"], ["active", "In the queue now"], ["unmapped", "Can't be reached"]];
const NONE = new Set(), AZ = new Intl.Collator("en", {numeric: true, sensitivity: "base"});
let matchNo = 0;
// the server says which videos match (for a show, that includes episodes the page hasn't loaded)
async function loadMatch() {
  const f = F.f, no = ++matchNo;
  if (f === "all") { S.match = null; return; }
  const r = await api("/api/filter?f=" + enc(f));
  if (no !== matchNo) return;   // another filter was picked meanwhile
  S.match = {movies: new Set(r.movies), eps: new Map(Object.entries(r.episodes).map(([k, v]) => [k, new Set(v)]))};
  for (const [sid, ids] of S.match.eps) for (const id of ids) S.epShow.set(id, sid);
}
const matchOf = sid => F.f === "all" ? null : (S.match && S.match.eps.get(sid)) || NONE;

/// One title as the wall and the strips show it: a letter, a few words, and how urgent it is.
function entryOfMovie(m) {
  const a = S.active.items[m.id], s = letter(m);
  const cap = a === "running" ? isPhone() ? "Working" : "Working now" : a === "queued" ? "In the queue" : a === "held" ? "On hold" : {o: "Done", n: "Not checked", p: "Picture only", w: "Needs a look", f: "Failed", m: "Missing", x: m.has_file ? "Not reachable" : "No video file"}[s];
  return {id: m.id, lg: tagsOf(m.sound || []), movie: true, title: m.title, year: m.year, s, cap, rank: a === "running" ? 0 : "wf".includes(s) ? 1 : s === "m" ? 2 : 3, show: s !== "o"};
}
function entryOfShow(s) {
  const st = S.strips[s.id], a = S.active.shows[s.id] || [0, 0, 0], n = c => count(st, c), w = n("w"), m = n("m"), f = n("f"), x = n("x"), nn = n("n"), p = n("p"), k = matchOf(s.id);
  let g = "o", cap = s.episodes === 1 ? "Done" : `All ${num(s.episodes)} done`;
  if (k) { g = {missing: "m", look: "w", failed: "f", unmapped: "x", notsynced: "n", picture: "p"}[F.f] || "o"; cap = `${num(k.size)} of ${num(s.episodes)}`; }
  else if (a[0]) { g = "r"; cap = isPhone() ? "Working" : "Working now"; }
  else if (!s.mapped) { g = "x"; cap = "Not reachable"; }
  else if (m) { g = "m"; cap = `${num(m)} missing`; }
  else if (w) { g = "w"; cap = `${num(w)} to ${isPhone() ? "check" : "look at"}`; }
  else if (f) { g = "f"; cap = `${num(f)} failed`; }
  else if (a[1]) { g = "o"; cap = `${num(a[1])} waiting`; }
  else if (p) { g = "p"; cap = `${num(p)} ${isPhone() ? "pictures" : "picture only"}`; }
  else if (nn) { g = "n"; cap = `${num(nn)} ${isPhone() ? "unchecked" : "not checked"}`; }
  else if (x) { g = "x"; cap = `${num(x)} not reachable`; }
  return {id: s.id, lg: tagsOf((s.sound || []).map(x => x[0])), title: s.title, year: s.year, s: g, cap, rank: a[0] ? 0 : w || f ? 1 : m ? 2 : 3, show: g !== "o" || !!a[1], w, m, f, nn, p, total: s.episodes, mapped: s.mapped};
}
const hits = t => !F.q || t.toLowerCase().includes(F.q);
const movieHit = m => hits(m.title) && (F.f === "all" || !!(S.match && S.match.movies.has(m.id)));
const showHit = s => hits(s.title) && (F.f === "all" || matchOf(s.id).size > 0);
function entries() {
  const v = [];
  if (F.kind !== "shows") for (const m of S.movies) if (movieHit(m)) v.push(entryOfMovie(m));
  if (F.kind !== "movies") for (const s of S.series) if (showHit(s)) v.push(entryOfShow(s));
  const az = (a, b) => AZ.compare(a.title, b.title);
  return v.sort(F.sort === "az" ? az : (a, b) => a.rank - b.rank || (a.rank < 3 ? !!a.movie - !!b.movie : 0) || az(a, b));
}
/// How many of the picked videos aren't on the page that is open: hidden by a search or filter, or of another show.
function libHidden(ids) {
  if (!cur) return 0;
  if (cur.name === "title") return ids.reduce((n, id) => n + (id === args[0] || S.epShow.get(id) === args[0] ? 0 : sizeOf([id])), 0);
  if (cur.name === "list") { const v = new Set(S.audit.filter(a => !L.q || `${a.series} ${a.title}`.toLowerCase().includes(L.q)).map(a => a.item_id)); return ids.filter(i => !v.has(i)).length; }
  if (cur.name !== "home" || (!F.q && F.f === "all" && F.kind === "all")) return 0;
  const m = new Set(F.kind === "shows" ? [] : S.movies.filter(movieHit).map(x => x.id)); let n = 0;
  for (const id of ids) {
    const s = S.by.get(id), sid = s ? id : S.epShow.get(id);
    if (s) n += F.kind === "movies" || !showHit(s) ? s.mapped : F.f !== "all" ? Math.max(0, s.mapped - matchOf(id).size) : 0;
    else if (sid) n += F.kind === "movies" || !showHit(S.by.get(sid) || {title: ""}) || (F.f !== "all" && !matchOf(sid).has(id)) ? 1 : 0;
    else n += m.has(id) ? 0 : 1;
  }
  return n;
}
/// "Pick this show" right now: under a filter, only the episodes that match it.
function pickTitle(id, on) {
  const s = S.by.get(id), k = s && matchOf(id);
  if (s) for (const [e, sid] of S.epShow) if (sid === id) S.sel.delete(e);
  S.sel.delete(id);
  if (on) k ? k.forEach(x => S.sel.add(x)) : S.sel.add(id);
}
const isPicked = id => { if (S.sel.has(id)) return true; const k = S.by.has(id) && matchOf(id); return !!k && k.size > 0 && [...k].every(x => S.sel.has(x)); };

function heroWords() {
  const n = looks(), lib = S.status && S.status.library, miss = S.movies.filter(m => letter(m) === "m").length + S.series.reduce((a, s) => a + count(S.strips[s.id], "m"), 0);
  if (S.status && S.status.needs_key) return [["Welcome.", "Connect your Jellyfin to begin."], `<a class="b main big" href="#/settings/jellyfin" style="text-decoration:none">Connect Jellyfin</a><a class="b dark big" href="#/settings/subtitles" style="text-decoration:none">Subtitles in ${esc(lang())}: change</a>`];
  if (!S.loaded) return [lib && lib.status === "error" ? ["The library couldn’t be read.", "Is Jellyfin running?"] : ["One moment.", "Reading your library."], ""];
  if (n) {
    const q = askable().length, k = Math.min(5, q);
    return [n === 1 ? ["1 video needs a look.", "Got a minute for it?"] : [`${num(n)} videos need a look.`, isPhone() ? `Got two minutes for ${k || "them"}?` : k && k < n ? `Got two minutes for ${k} of them?` : "Got two minutes?"],
      (k ? `<a class="b main big" href="#/ask" style="text-decoration:none">${isPhone() ? `Answer ${k}` : `Answer ${plural(k, "question")}`}</a>` : "") + `<a class="b dark big" href="#/list" style="text-decoration:none">See ${n === 1 ? "it" : `all ${num(n)}`}</a>`];
  }
  if (miss) return [["Nothing needs you.", `${plural(miss, "video")} ${miss === 1 ? "has" : "have"} no subtitle yet.`], `<button class="b dark big" data-f="missing">See ${miss === 1 ? "it" : "them"}</button>`];
  if (S.status && S.status.away) return [["Some videos are away.", `${plural(S.status.away, "file")} can’t be found right now.`], ""];
  return [["All done.", S.movies.length + S.series.length ? "Every video has its subtitle." : "Your library is empty."], ""];
}
/// The picture of a show: one little block per episode, a yellow line under the ones with a subtitle.
function stripSvg(seasons, width, h, label) {
  const total = seasons.reduce((n, s) => n + s[1].length, 0), pitch = total > 420 ? 4 : 5, bw = pitch - 1, sg = 5, d = {o: "", n: "", p: "", w: "", f: "", m: "", x: "", r: "", line: "", top: "", dim: ""};
  let x = 0, y = 6, run = -1; const at = [];
  const box = (a, b, w, hh) => `M${a} ${b}h${w}v${hh}h${-w}z`, end = () => { if (run >= 0) d.line += box(run, y + h - 7, x - run - 1, 3.4); run = -1; };
  seasons.forEach(([, eps], si) => {
    if (si && x) { end(); x += sg; }
    for (const c of eps) {
      if (x + bw > width) { end(); x = 0; y += h + 10; }
      at.push([x, y]);
      const k = c === "n" || c === "p" ? "o" : c;
      if (k === "o" || k === "x") d[k] += box(x, y, bw, h); else if (k === "m") d.m += box(x + .5, y + .5, bw - 1, h - 1);
      else if (k === "w") { d.w += box(x - .25, y - 2, bw + .5, h + 4); d.top += box(x, y - 6, bw, 3); } else if (k === "f") { d.f += box(x + .5, y + .5, bw - 1, h - 1); } else d.r += box(x - .5, y - 2, bw + 1, h + 4);
      if (c === "o") { if (run < 0) run = x; } else { end(); if (c === "n") d.dim += box(x, y + h - 7, bw, 3.4); }
      x += pitch;
      if (c === "o" && run >= 0) { /* the line goes on */ }
    }
  });
  end();
  const H = y + h + 4, one = y === 6 ? x : width, p = (k, a) => d[k] ? `<path d="${d[k]}" ${a}/>` : "";
  return {at, pitch, h, html: `<svg width="${Math.ceil(one)}" height="${H}" viewBox="0 0 ${Math.ceil(one)} ${H}" role="img" aria-label="${esc(label)}">${p("o", 'fill="var(--cell)"')}${p("x", 'fill="var(--raise)" opacity=".5"')}${p("m", 'fill="none" stroke="var(--edge)" stroke-dasharray="2.5 2"')}${p("f", 'fill="none" stroke="var(--red)" stroke-width="1.4"')}${p("w", 'fill="var(--wbg)" stroke="var(--wln)"')}${p("top", 'fill="var(--wln)"')}${p("r", 'fill="#000" stroke="#ffd34d" stroke-width="1.4"')}${p("dim", 'fill="#f5ecdd" opacity=".7"')}${p("line", 'fill="#ffd34d"')}</svg>`};
}
const STRIPS = new Map();   // what was drawn, to find the episode under the pointer
const poster = (e, small) => `<img ${small ? 'data-small="1"' : ""} loading="lazy" decoding="async" src="/api/poster/${enc(e.id)}" alt="" data-t="${esc(e.title)}">`;
const TICK = `<span class="tk">${ic("check", 18, 3.4)}</span>`;
function posterHtml(e) {
  const on = isPicked(e.id);
  return `<button class="po ${on ? "on" : ""}" data-id="${esc(e.id)}" title="${esc(e.title)}${e.year ? ` (${e.year})` : ""}" aria-label="${esc(e.title)}, ${esc(e.cap)}" ${S.picking || S.sel.size ? `aria-pressed="${on}"` : ""}><span class="pic">${poster(e)}${e.lg ? `<span class="lg">${esc(e.lg)}</span>` : ""}${TICK}</span><span class="cap ${e.show ? "" : "dim"}">${glyph(e.s)}<span>${esc(e.cap)}</span></span></button>`;
}
function stripHtml(e, width) {
  let art, act = "";
  if (e.movie) art = glyph(e.s);
  else {
    let seasons = S.strips[e.id] || [];
    const label = `${e.title}: ${plural(e.total, "episode")}, ${e.cap}`, d = stripSvg(seasons, width, isPhone() ? 16 : 26, label), all = S.sel.has(e.id), ids = S.order[e.id];
    // what is picked, marked in blue
    const on = !S.sel.size ? "" : d.at.map(([x, y], i) => all || (ids && S.sel.has(ids[i])) ? `M${x - .5} ${y - 4}h${d.pitch}v${d.h + 8}h${-d.pitch}z` : "").join("");
    STRIPS.set(e.id, d); art = on ? d.html.replace("</svg>", `<path d="${on}" fill="rgba(91,140,255,.5)"/></svg>`) : d.html;
  }
  const b = (t, k, main) => `<button title="${k === "fix" ? "Finds what is missing and checks the timing of the rest" : ""}" class="b sm ${main ? "main" : ""}" data-do="${k}">${t}</button>`;
  if (e.movie) act = e.s === "w" ? b("Check", "ask") : "mfnp".includes(e.s) ? b("Fix", "fix", e.s === "m") : "";
  else if (e.m || e.f) act = b(`Fix ${num(e.m + e.f + e.p + e.nn)}`, "fix", true); else if (e.w) act = b(`Check ${num(e.w)}`, "ask"); else if (e.nn + e.p) act = b(`Fix ${num(e.nn + e.p)}`, "fix");
  // the button counts all of these, so all of them are named
  const all = e.movie || F.f !== "all" || e.s === "r" ? "" : [e.m && `${num(e.m)} missing`, e.f && `${num(e.f)} failed`, e.p && `${num(e.p)} picture only`, e.nn && `${num(e.nn)} unchecked`, !e.m && !e.f && e.w && `${num(e.w)} to look at`].filter(Boolean).join(", ");
  const on = isPicked(e.id);
  return `<div class="sr1 ${on ? "on" : ""}" data-id="${esc(e.id)}"><label class="tick"><input type="checkbox" ${on ? "checked" : ""} aria-label="Pick ${esc(e.title)}"></label><button class="who" data-open>${poster(e, true)}<span style="min-width:0"><strong class="cut">${esc(e.title)}</strong>${e.lg ? `<span class="lgs">${esc(e.lg)}</span>` : ""}<span class="cut" style="display:block" title="${esc(all || e.cap)}">${esc(all || e.cap)}</span></span></button><div class="st" ${e.movie ? "data-open" : "data-strip"}>${art}</div><span class="act">${act}</span></div>`;
}
PAGES.home = {
  html: () => `<div class="phonebar"><span class="brand di row">${LOGO(32)}<span>Captionarr</span></span><span data-switch></span><button class="ib" id="pFind" aria-label="Search titles">${ic("search", 22, 2.4)}</button></div>
    <section class="hero" aria-label="What needs you"><div class="mid"><h1 class="sub" id="hWords"></h1><div class="go" id="hGo"></div></div><button class="now screen" id="hNow" hidden aria-label="What is being worked on now"></button></section>
    <section class="lib" aria-label="Library"><div class="libbar"><div class="kinds" id="kinds"></div><div class="seg" id="views" role="group" aria-label="How to show the library"></div>
      <button class="chip" id="fMiss"></button><button class="chip" id="fMore" aria-haspopup="menu"></button>
      <label class="find" id="findBox">${ic("search", 18)}<input type="search" id="q" placeholder="Search titles" aria-label="Search titles"></label><button class="chip" id="fPick"></button></div>
      <div class="legend" id="legend"></div><div id="wall"></div></section>`,
  enter(fresh) {
    if (fresh) { $("#q").value = F.q; F.limit = Math.max(F.limit, PAGE); if (isPhone()) $("#findBox").hidden = !F.q; }
    F.w = 0;
  },
  render() {
    const [w, go] = heroWords(); put($("#hWords"), w.map(esc).join("<br>")); put($("#hGo"), go); this.now();
    const kind = (k, t, n) => `<button data-kind="${k}" aria-pressed="${F.kind === k}">${t}${n ? `<span>${num(n)}</span>` : ""}</button>`;
    put($("#kinds"), kind("all", isPhone() ? "All" : "Everything") + kind("shows", "Shows", S.series.length) + kind("movies", "Movies", S.movies.length));
    put($("#views"), [["posters", "Posters", "grid"], ["strips", "Strips", "strips"]].map(([k, t, i]) => `<button data-view="${k}" aria-pressed="${F.view === k}" aria-label="Show as ${k}">${ic(i, 18)}<span>${t}</span></button>`).join(""));
    const miss = $("#fMiss"), more = $("#fMore"); miss.setAttribute("aria-pressed", F.f === "missing"); put(miss, glyph("m") + "Missing");
    more.setAttribute("aria-pressed", !["all", "missing"].includes(F.f)); put(more, `${["all", "missing"].includes(F.f) ? "Filters" : esc(FILTERS.find(x => x[0] === F.f)[1])}${ic("down", 16)}`);
    put($("#fPick"), S.picking || S.sel.size ? "Pick all" : "Select");
    const list = S.loaded ? entries() : [], strips = F.view === "strips", wall = $("#wall"), lg = (g, t) => `<span>${glyph(g)}${t}</span>`;
    F.total = list.length;
    const has = c => S.series.some(s => count(S.strips[s.id], c)) || S.movies.some(m => letter(m) === c);
    put($("#legend"), strips && list.length ? lg("o", "Has subtitles") + lg("m", "Missing") + lg("w", "Needs a look") + (has("n") ? lg("n", "Timing not checked") : "") + (has("f") ? lg("f", "Failed") : "") + (S.jobs && S.jobs.running ? lg("r", "Working now") : "") + `<span class="hintx" style="margin-left:auto">Drag across the episodes to pick some</span>` : "");
    $("#legend").hidden = !strips;
    wall.className = strips ? "" : "wall";
    if (!list.length) {
      wall.className = ""; const lib = S.status && S.status.library;
      return void put(wall, `<div class="empty">${!S.loaded ? S.status && S.status.needs_key ? "Your movies and shows appear here." : (lib && lib.status === "error" ? "The library couldn't be read. See the message at the top." : "Reading your library…") : F.f !== "all" && !S.match ? "Looking…"
        : F.q || F.f !== "all" ? `Nothing matches${F.q ? ` “${esc($("#q").value.trim())}”` : ""}${F.f !== "all" ? ` under “${esc(FILTERS.find(x => x[0] === F.f)[1])}”` : ""}. <button class="link" data-reset>Show everything</button>` : "Jellyfin has nothing here that Captionarr can see."}</div>`);
    }
    if (wall._h !== undefined) { wall._h = undefined; wall.innerHTML = ""; }
    const width = Math.max(200, wall.clientWidth - (isPhone() ? 0 : 246 + 96 + 32));
    patch(wall, list.slice(0, F.limit).map(e => [e.id + (strips ? "|s" : ""), strips ? stripHtml(e, width) : posterHtml(e)]));
  },
  now() {
    const s = nowState(), n = $("#hNow"); if (!n) return;
    n.hidden = !s; if (s) put(n, `<span class="scr">${nowScreen(s)}</span><span class="cap"><strong>${esc(s.title)}</strong><br>${esc(s.line)}</span>`);
  },
  jobs() { this.now(); },
  picture() { this.now(); },
};
function setFilter(f) { F.f = f; F.limit = PAGE; S.match = null; render(); loadMatch().then(render); }
addEventListener("scroll", () => {
  if (cur && cur.name === "home" && F.limit < (F.total || 0) && innerHeight + scrollY > document.documentElement.scrollHeight - 1600) { F.limit += PAGE; render(); }
}, {passive: true});
let sizeT; addEventListener("resize", () => { clearTimeout(sizeT); sizeT = setTimeout(render, 150); });
$("#page").addEventListener("input", e => { if (e.target.id === "q") { F.q = e.target.value.trim().toLowerCase(); F.limit = PAGE; render(); } });
function openTitle(id) { go("title/" + enc(id)); }
$("#page").addEventListener("click", e => {
  if (!cur || cur.name !== "home") return;
  const b = e.target.closest("button,label.tick,[data-open]"); if (!b) return;
  const d = b.dataset, row = b.closest("[data-id]"), id = row && row.dataset.id;
  if (d.kind) { F.kind = d.kind; F.limit = PAGE; return render(); }
  if (d.view) { F.view = d.view; store.set("view", F.view); return render(); }
  if (d.f) { setFilter(d.f); return $("#wall").scrollIntoView({block: "start"}); }
  if (d.reset !== undefined) { $("#q").value = F.q = ""; return setFilter("all"); }
  if (b.id === "hNow") return go("queue");
  if (b.id === "pFind") { const f = $("#findBox"); f.hidden = !f.hidden; if (!f.hidden) $("#q").focus(); else if (F.q) { F.q = $("#q").value = ""; render(); } return; }
  if (b.id === "fMiss") return setFilter(F.f === "missing" ? "all" : "missing");
  if (b.id === "fMore") {
    const it = (k, t, on, a) => `<button class="it" role="menuitemradio" aria-checked="${on}" style="min-height:40px;display:flex;align-items:center;gap:10px" data-${a}="${k}"><span style="width:20px">${on ? ic("check", 18, 3) : ""}</span>${t}</button>`;
    openMenu(b, `<div><h3>Show</h3>${FILTERS.map(([k, t]) => it(k, t, F.f === k, "ff")).join("")}</div><div style="border-top:1px solid var(--line);margin-top:8px;padding-top:10px"><h3>Order</h3>${it("need", "What needs work first", F.sort === "need", "ss")}${it("az", "A to Z", F.sort === "az", "ss")}</div>
      <div style="border-top:1px solid var(--line);margin-top:8px;padding-top:6px"><button class="it" data-lib>Read the library again<small>${esc(libLine())}</small></button></div>`, "Filters", true)
      .addEventListener("click", x => { const y = x.target.closest("button"); if (!y) return; if (y.dataset.ff) setFilter(y.dataset.ff); else if (y.dataset.ss) { F.sort = y.dataset.ss; store.set("sort", F.sort); render(); } else if (y.dataset.lib !== undefined) reloadLibrary(); else return; closeMenu(); });
    return;
  }
  if (b.id === "fPick") {
    if (S.picking || S.sel.size) for (const x of entries()) { if (x.movie ? x.s !== "x" : x.mapped) pickTitle(x.id, true); }
    S.picking = true; drawSel(); return render();
  }
  if (!id) return;
  if (b.matches("label.tick")) { if (e.target.matches("input")) { pickTitle(id, e.target.checked); drawSel(); render(); } return; }
  if (d.do === "fix") return fix([id]);
  if (d.do === "ask") return go("ask/" + enc(id));
  if (S.picking || S.sel.size || e.ctrlKey || e.metaKey) { pickTitle(id, !isPicked(id)); S.picking = true; drawSel(); return render(); }
  openTitle(id);
});

// ---------- strips: a click opens the episode, a drag picks a row of them ----------
function underPointer(id, svg, e) {
  const d = STRIPS.get(id); if (!d) return -1;
  const r = svg.getBoundingClientRect(), k = r.width ? svg.viewBox.baseVal.width / r.width : 1, x = (e.clientX - r.left) * k, y = (e.clientY - r.top) * k;
  let best = -1, far = 40;
  d.at.forEach(([a, b], i) => { if (y >= b - 7 && y <= b + d.h + 6) { const m = Math.abs(x - a - d.pitch / 2); if (m < far) { far = m; best = i; } } });
  return best;
}
let drag = null;
$("#page").addEventListener("pointerdown", e => {
  const st = e.target.closest("[data-strip]"); if (!st || e.button || e.pointerType === "touch") return;
  const id = st.closest("[data-id]").dataset.id, svg = $("svg", st), i = underPointer(id, svg, e);
  if (i >= 0) { e.preventDefault(); drag = {id, svg, from: i, to: i, eps: S.episodes[id] ? Promise.resolve(S.episodes[id]) : loadEpisodes(id)}; svg.setPointerCapture(e.pointerId); }
});
$("#page").addEventListener("pointermove", e => {
  const st = !drag && e.target.closest && e.target.closest("[data-strip]");
  if (st) { const id = st.closest("[data-id]").dataset.id, i = underPointer(id, $("svg", st), e); if (i !== st._i) { st._i = i; st.title = i < 0 ? "" : nameAt(id, i); } return; }
  if (!drag) return;
  const i = underPointer(drag.id, drag.svg, e); if (i < 0 || i === drag.to) return;
  drag.to = i; const d = STRIPS.get(drag.id), [a, b] = [Math.min(drag.from, i), Math.max(drag.from, i)];
  let m = $(".mark", drag.svg); if (!m) { m = document.createElementNS("http://www.w3.org/2000/svg", "path"); m.setAttribute("class", "mark"); m.setAttribute("fill", "rgba(91,140,255,.45)"); m.setAttribute("stroke", "#5b8cff"); drag.svg.append(m); }
  m.setAttribute("d", d.at.slice(a, b + 1).map(([x, y]) => `M${x - .5} ${y - 4}h${d.pitch}v${d.h + 8}h${-d.pitch}z`).join(""));
});
addEventListener("pointerup", async () => {
  if (!drag) return; const d = drag; drag = null;
  const eps = await d.eps, [a, b] = [Math.min(d.from, d.to), Math.max(d.from, d.to)];
  if (a === b) return go(`title/${enc(d.id)}/${enc(eps[a].id)}`);
  S.sel.delete(d.id); for (const x of eps.slice(a, b + 1)) if (x.mapped) S.sel.add(x.id);
  S.picking = true; drawSel(); const m = $(".mark", d.svg); if (m) m.remove(); render();
});
function nameAt(id, i) { for (const [s, eps] of S.strips[id] || []) { if (i < eps.length) return `${s ? `Season ${s}` : "Specials"}, episode ${i + 1}: ${WORD[eps[i]]}`; i -= eps.length; } return ""; }
$("#page").addEventListener("click", e => { const st = e.target.closest("[data-strip]"); if (st && cur.name === "home" && e.pointerType === "touch") openTitle(st.closest("[data-id]").dataset.id); });

// ---------- everything that needs a look, by show ----------
const L = {q: "", open: new Set()};
PAGES.list = {
  html: () => `<div class="phonebar"><a class="ib" href="#/" aria-label="Back to the library">${ic("left", 24, 2.4)}</a><h1 class="di" id="lTitle"></h1></div><div class="plain"><div class="phead"><h1 class="di" id="lTitle2"></h1><label class="find">${ic("search", 18)}<input type="search" id="lq" placeholder="Search this list" aria-label="Search this list"></label><span id="lGo"></span></div><p class="hint" style="margin-bottom:14px">Captionarr isn’t sure about these. Play a few seconds or compare a word, and they’re off the list.</p><div id="lList"></div></div>`,
  enter(fresh) { if (fresh) { L.q = ""; L.open.clear(); } },
  render() {
    const n = looks(), t = S.loaded ? n ? `${plural(n, "video")} to look at` : "Nothing to look at" : "One moment…"; put($("#lTitle"), t); put($("#lTitle2"), t);
    const q = Math.min(5, askable().length); put($("#lGo"), q ? `<a class="b main" href="#/ask" style="text-decoration:none">Answer ${plural(q, "question")}</a>` : "");
    const by = new Map();
    for (const a of S.audit) if (!L.q || `${a.series} ${a.title}`.toLowerCase().includes(L.q)) { const k = a.series || ""; by.has(k) ? by.get(k).push(a) : by.set(k, [a]); }
    const groups = [...by].sort((a, b) => (a[0] === "") - (b[0] === "") || a[0].localeCompare(b[0]));
    put($("#lList"), groups.map(([name, list]) => {
      const open = L.open.has(name), on = list.filter(a => S.sel.has(a.item_id)).length;
      return `<div class="grp"><div class="gh"><label class="tick"><input type="checkbox" data-g="${esc(name)}" ${on === list.length ? "checked" : ""} ${on && on < list.length ? 'data-half="1"' : ""} aria-label="Pick all of ${esc(name || "the movies")}"></label><button class="tt" data-fold="${esc(name)}" aria-expanded="${open}"><strong>${esc(name || "Movies")}</strong><small>${num(list.length)} to look at</small></button><button class="b sm" data-some="${esc(name)}">Check</button><button class="ib" data-fold="${esc(name)}" aria-expanded="${open}" aria-label="Show the videos of ${esc(name || "Movies")}"><span class="chev">${ic("right", 20)}</span></button></div>
        ${open ? `<div class="gb">${list.map(a => `<div class="li"><label class="tick"><input type="checkbox" data-i="${esc(a.item_id)}" ${S.sel.has(a.item_id) ? "checked" : ""} aria-label="Pick ${esc(a.title)}"></label><button class="tt" data-one="${esc(a.item_id)}"><strong>${esc(a.title.replace(/^S(\d+)E(\d+) · /, (m, s, e) => `S${+s} E${+e}: `))}</strong><small>${a.busy ? "In the queue now" : esc(plainWhy(a.reason))}</small></button><button class="b sm" data-ask="${esc(a.item_id)}" ${a.busy || !a.has_sub ? "disabled" : ""}>Check</button><button class="ib" data-menu="${esc(a.item_id)}" aria-label="More for ${esc(a.title)}" aria-haspopup="menu">${ic("more", 22)}</button></div>`).join("")}</div>` : ""}</div>`;
    }).join("") || (S.loaded ? `<div class="empty">${L.q ? "Nothing here matches that." : "Everything Captionarr did looks right. Doubtful results turn up here."}</div>` : ""));
    $$("[data-half]").forEach(x => x.indeterminate = true);
  },
};
$("#page").addEventListener("input", e => { if (e.target.id === "lq") { L.q = e.target.value.trim().toLowerCase(); render(); } });
$("#page").addEventListener("click", e => {
  if (!cur || cur.name !== "list") return;
  const b = e.target.closest("[data-fold],[data-some],[data-one],[data-ask],[data-menu],input[data-g],input[data-i]"); if (!b) return; const d = b.dataset, of = g => S.audit.filter(a => (a.series || "") === g && (!L.q || `${a.series} ${a.title}`.toLowerCase().includes(L.q)));
  if (d.fold !== undefined) { L.open.has(d.fold) ? L.open.delete(d.fold) : L.open.add(d.fold); return render(); }
  if (d.g !== undefined) of(d.g).forEach(a => b.checked ? S.sel.add(a.item_id) : S.sel.delete(a.item_id)); else if (d.i) b.checked ? S.sel.add(d.i) : S.sel.delete(d.i);
  else if (d.some !== undefined) { const a = of(d.some)[0]; return a && go("ask/" + enc(d.some ? a.series_id : "movies")); }
  else if (d.ask) return go("ask/" + enc(d.ask));
  else if (d.one) { const a = S.audit.find(x => x.item_id === d.one); return go(a.series_id ? `title/${enc(a.series_id)}/${enc(d.one)}` : `title/${enc(d.one)}`); }
  else if (d.menu) return actionMenu(b, [d.menu], S.audit.find(x => x.item_id === d.menu)?.title);
  drawSel(); render();
});

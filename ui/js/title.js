"use strict";
// ---------- one show or movie ----------
const T = {ep: null, f: "all", how: "", files: null, filesFor: null, filesT: 0, anchor: null, slide: false, more: false};
const HOWS = [["", "Any source"], ["picture", "Read from the disc"], ["deep", "Deep synced"], ["synced", "Synced"], ["checked", "Checked, not changed"], ["marked", "Marked OK by you"], ["converted", "Converted to SRT"], ["none", "Never synced"], ["builtin", "Has built-in subs"]];
const HOW = {picture: "Read from the disc, with the disc’s own times", deep: "Deep synced: every line timed by what is said", synced: "Synced: the whole subtitle was moved to fit", downloaded: "Downloaded", marked: "Marked as fine by you", checked: "Checked, not changed", imported: "Synced", converted: "Converted to .srt"};
const howOf = e => e.synced ? e.synced.how : "none";
const inHow = e => !T.how || T.how.startsWith("s:") ? inSound(e) : (T.how === "builtin" ? e.builtin && e.builtin.length : T.how === "synced" ? ["synced", "imported"].includes(howOf(e)) : howOf(e) === T.how);
const inSound = e => !T.how.startsWith("s:") || (e.sound || []).includes(T.how.slice(2));
const inPick = e => (T.f === "all" || letter(e) === T.f || (T.f === "q" && S.active.items[e.id])) && inHow(e);
const show = () => S.by.get(args[0]), eps = () => S.episodes[args[0]] || [];
const seasonsOf = list => { const by = new Map(); for (const e of list) by.has(e.season) ? by.get(e.season).push(e) : by.set(e.season, [e]); return [...by].sort((a, b) => (a[0] || 999) - (b[0] || 999)); };   // specials last
/// The episodes in the order they are on the page (specials last).
const shown = () => seasonsOf(eps()).flatMap(x => x[1]);
const picksHere = () => [...S.sel].filter(id => id === args[0] || S.epShow.get(id) === args[0]);
const current = () => show() ? eps().find(e => e.id === T.ep) : S.movies.find(m => m.id === args[0]);
const wordsLeft = id => S.words.find(w => w.item_id === id)?.count || 0;

function titleWords() {
  const s = show();
  if (!s) { const m = current(), k = m && letter(m); return m ? [`${m.year ? m.year + ". " : ""}${S.active.items[m.id] ? "In the queue." : {o: "Has its subtitle.", n: "Has a subtitle.", w: "Has a subtitle, but it needs a look.", f: "Something went wrong last time.", m: "No subtitle yet.", p: "Only a picture subtitle.", x: "Can’t be reached.", r: ""}[k]}`] : []; }
  const l = eps(), n = c => l.length ? l.filter(e => letter(e) === c).length : count(S.strips[s.id], c), m = n("m"), w = n("w"), f = n("f"), x = n("x"), t = s.episodes;
  const a = x === t ? "Its folder can’t be reached." : m ? `${num(m)} of ${num(t)} episodes ${m === 1 ? "has" : "have"} no subtitle.` : t === 1 ? "The episode has a subtitle." : `All ${num(t - x)} episodes have subtitles.`;
  return [a, w ? `${num(w)} ${w === 1 ? "needs" : "need"} a look.` : f ? `${num(f)} failed last time.` : ""].filter(Boolean);
}
/// How a video stands, in a sentence.
function describe(e) {
  const a = S.active.items[e.id], o = e.outcome, r = S.jobs && S.jobs.running;
  if (a === "running") return `Being worked on now${r && r.item_id === e.id ? `: ${(r.stage || "").toLowerCase()}, ${r.progress || 0}%` : ""}.`;
  if (a) return a === "held" ? "On hold in the queue." : "Waiting in the queue.";
  const s = letter(e), end = t => t.replace(/[.\s]*$/, "."), n = wordsLeft(e.id);
  if (s === "x") return e.has_file ? "Its folder can’t be reached." : "Jellyfin has no video file for it.";
  if (n) return `${end(HOW.picture)} ${plural(n, "word")} ${n === 1 ? "was" : "were"} hard to read.`;
  if (o && (o.state === "look" || o.state === "failed")) return [o.label.replace(/ — /g, ": "), o.why !== o.label && plainWhy(o.why)].filter(Boolean).map(end).join(" ");
  if (s === "m") return "No subtitle yet.";
  if (s === "p") return "Only a picture subtitle, which many TVs can’t show.";
  if (s === "n") return e.synced && e.synced.changed ? "The subtitle was replaced since its timing was checked." : "Its timing was never checked.";
  return end(HOW[howOf(e)] || (o && o.label) || "Has a subtitle");
}
function mainButton(e) {
  const s = letter(e), n = wordsLeft(e.id), b = (t, k, c) => `<button class="b ${c}" data-ep="${k}">${t}</button>`;
  if (S.active.items[e.id]) return `<button class="b solid" data-ep="queue">See the queue</button>`;
  if (n) return b(`Check ${plural(n, "word")}`, "ask", "solid"); if (s === "w" && e.subs.length) return b("Check the timing", "time", "solid");
  if (s === "f" || (s === "w" && !e.subs.length)) return b("Try again", "again", "main"); if ("mpn".includes(s)) return b("Fix subtitles", "fix", "main");
  return s === "x" ? "" : b("Check the timing", "time", "solid");
}
/// The files next to a video, the tracks inside it, and the last result in full.
function filesHtml(e) {
  const r = T.filesFor === e.id ? T.files : null, y = e.synced, built = r && r.builtin ? r.builtin : null;
  return !r ? (T.filesErr && T.filesFor === e.id ? `<p class="bad">${esc(T.filesErr)}</p>` : `<p class="mu" style="padding:6px 0">Looking…</p>`) : `<h3>Subtitle files</h3>${r.files.length ? r.files.map(f => `<div class="fi"><div>${esc(f.name)}<small>${{subtitle: `${lang()} subtitle`, backup: "Backup from before a sync", forced: "Only for foreign parts", other: "Another language"}[f.kind] || esc(f.kind)}${f.lang ? `, ${esc(f.lang)}` : ""}, ${num(Math.max(1, Math.round(f.size / 1024)))} KB</small></div><button class="b sm danger" data-del="${esc(f.name)}" aria-label="Delete ${esc(f.name)}" ${r.busy ? "disabled" : ""}>Delete</button></div>`).join("") : `<p class="mu">None next to this video.</p>`}
      <h3>Inside the video file</h3>${built === null ? `<p class="mu">Couldn't read the tracks.</p>` : built.length ? built.map(b => `<div class="fi"><div>Track ${b.index}, ${esc(b.lang)}${b.forced ? ", forced" : ""}${b.sdh ? ", hearing-impaired" : ""}<small>${{text: "Text", image: "Pictures"}[b.kind] || "Other"} (${esc(b.codec)})${b.title ? `, ${esc(b.title)}` : ""}</small></div></div>`).join("") + `<button class="b sm" style="margin-top:10px" data-ep="strip" ${r.busy ? "disabled" : ""}>Export built-in subs</button>` : `<p class="mu">None.</p>`}
      <h3>Last result</h3><p class="pre">${esc([r.last && r.last.message, y && y.info && (!r.last || !String(r.last.message).includes(y.info)) && y.info].filter(Boolean).join("\n\n") || "Nothing on record.")}</p>
      <h3>Video file</h3><p class="pre">${esc(r.video)}</p>${y ? `<button class="b sm" style="margin-top:10px" data-ep="forget">Forget the last sync</button>` : e.subs.length ? `<button class="b sm" style="margin-top:10px" data-ep="mark">Mark as synced</button>` : ""}`;
}
const tail = (f, video) => { const v = video ? video.replace(/\.[^.]*$/, "") : ""; return v && f.startsWith(v) ? f.slice(v.length) : f; };
function card(e, dialog) {
  const s = show(), r = T.filesFor === e.id ? T.files : null, y = e.synced, n = wordsLeft(e.id), fact = (a, b) => b ? `<div><dt>${a}</dt><dd>${b}</dd></div>` : "";
  const subs = e.subs.concat(e.pics || []).map(f => esc(tail(f, e.file))).join("<br>"), built = r && r.builtin ? r.builtin : null;
  const kinds = b => { const t = b.filter(x => (x.kind) !== "image").length, p = b.length - t; return [t && plural(t, "text track"), p && plural(p, "picture track")].filter(Boolean).join(", ") || "None"; };
  const w = T.word && T.word.id === e.id ? T.word : null;
  return `${w ? `<div class="scr screen"><img src="data:image/png;base64,${w.png}" alt="The subtitle as it is on the disc"><span class="said">${esc(w.text)}</span></div>` : ""}<div class="in">
    ${s ? `<h2 class="di">${e.episode}${e.episode_end ? "–" + e.episode_end : ""}. ${esc(e.title)}</h2><p class="mu" style="margin-top:4px">${e.season ? `Season ${e.season}` : "Specials"}${e.episode_end ? `, episodes ${e.episode} to ${e.episode_end} in one file` : ""}</p>` : ""}<p class="why" ${s ? "" : 'style="margin-top:0;font-size:18px"'}>${esc(describe(e))}</p>
    <dl class="facts">${fact("Subtitle", subs || "None")}${fact("Last checked", y && y.time ? esc(y.time) : "Never")}${e.sound && e.sound.length ? `<div><dt>Sound</dt><dd>${e.sound.map(k => esc(langName(k))).join(", ")}</dd><button class="link" data-ep="langs">Choose</button></div>` : ""}${fact("Built in", e.builtin ? kinds(e.builtin) : built ? kinds(built) : "Not looked at yet")}</dl>
    <div class="acts">${mainButton(e)}<button class="b ic" data-ep="menu" aria-label="More for ${esc(e.title)}" aria-haspopup="menu" ${letter(e) === "x" ? "disabled" : ""}>${ic("more", 22)}</button></div>
    ${show() ? `<details class="more" ${T.more || dialog ? "open" : ""}><summary>Files and details</summary>${filesHtml(e)}</details>` : ""}</div>`;
}
function loadFiles(id) {
  clearTimeout(T.filesT); T.files = null; T.filesFor = id; T.filesErr = "";
  T.filesT = setTimeout(async () => {
    try { const r = await api(`/api/items/${enc(id)}/files`); if (T.filesFor === id) T.files = r; } catch (x) { if (T.filesFor === id) T.filesErr = x.message; }
    if (T.word?.id !== id) T.word = null;
    if (wordsLeft(id) && !T.word) try { const w = await api(`/api/items/${enc(id)}/words`); if (T.filesFor === id && w.items[0]) T.word = {id, ...w.items[0]}; } catch (x) {}
    if (cur && cur.name === "title") render();
  }, 140);
}
function setEp(id, scroll) {
  if (!id || T.ep === id) return; T.ep = id; T.anchor = id; loadFiles(id);
  history.replaceState(null, "", `#/title/${enc(args[0])}/${enc(id)}`); cur.key = location.hash; args[1] = id; render();
  if (scroll) { const c = $(`.cells [data-e="${CSS.escape(id)}"]`); if (c) c.scrollIntoView({block: "nearest"}); }
}
const firstToShow = l => l.find(e => letter(e) === "r") || l.find(e => letter(e) === "w") || l.find(e => letter(e) === "f") || l.find(e => letter(e) === "m") || l.find(e => e.season) || l[0];
PAGES.title = {
  html: () => `<section class="thero" id="tHero"><button class="b dark ic back" data-back aria-label="Back">${ic("left", 24, 2.4)}</button><div class="words"><h1 class="di" id="tName"></h1><p class="sub" id="tWords"></p></div><span id="tFix"></span></section><div class="two" id="tBody"><div class="split" id="tFix2" hidden></div><div id="tLeft"></div><aside class="card ep" id="tCard" hidden></aside></div>`,
  keep: a => a[0] === args[0],
  async enter(fresh) {
    if (fresh) { Object.assign(T, {f: "all", how: "", ep: null, word: null, more: false, slide: false}); T.art = null; }
    if (S.loaded && show() && !S.episodes[args[0]]) await loadEpisodes(args[0]);
    this.start(); if (fresh) { S.sig = ""; pollJobs(); }
  },
  start() {
    const s = show();
    if (s && eps().length && (!T.ep || (args[1] && T.ep !== args[1]))) { const e = eps().find(x => x.id === args[1]) || firstToShow(eps()); T.ep = e.id; T.anchor = e.id; loadFiles(e.id); render(); if (args[1]) { const c = $(`.cells [data-e="${CSS.escape(e.id)}"]`); if (c) c.scrollIntoView({block: "center"}); } }
    else if (!s && current() && T.filesFor !== args[0]) { loadFiles(args[0]); render(); }
  },
  render() {
    const s = show(), m = !s && S.movies.find(x => x.id === args[0]), x = s || m;
    if (!x) return void put($("#tLeft"), `<div class="empty">${S.loaded ? `This isn’t in the library any more. <a href="#/">Back to the library</a>` : "One moment…"}</div>`);
    if (s && S.loaded && !S.episodes[s.id] && !T.wait) { T.wait = true; loadEpisodes(s.id).then(() => { T.wait = false; this.start(); render(); }, () => setTimeout(() => { T.wait = false; render(); }, 4000)); }
    if (T.art !== x.id) { T.art = x.id; const i = document.createElement("img"); i.alt = ""; i.dataset.wide = ""; i.src = `/api/backdrop/${enc(x.id)}`; $("#tHero").prepend(i); }
    put($("#tName"), esc(x.title)); put($("#tWords"), titleWords().map(esc).join("<br>"));
    const fixer = `<button class="b main" data-t="fix">Fix subtitles</button><button class="b main" data-t="menu" aria-label="More actions for all of ${esc(x.title)}" aria-haspopup="menu">${ic("down", 22, 2.6)}</button>`;
    put($("#tFix"), `<span class="split">${fixer}</span>`); const f2 = $("#tFix2"); f2.hidden = !isPhone(); put(f2, isPhone() ? fixer : "");
    const c = $("#tCard"), e = current(), phone = isPhone();
    // the files change when a job for this video is done
    if (e) { const st = [e.id, S.active.items[e.id] || "", e.synced?.time, e.subs, (e.builtin || []).length].join(); if (T.stamp && T.stamp !== st && T.stamp.split(",")[0] === e.id && T.filesFor === e.id) { const f = T.files; loadFiles(e.id); T.files = f; } T.stamp = st; }
    if (m) {
      $("#tLeft").style.order = phone ? 3 : ""; put($("#tLeft"), `<div class="card filesbox">${filesHtml(m)}</div>`);
      c.hidden = false; c.className = "card ep"; return void put(c, card(m));
    }
    this.left(s, phone);
    c.hidden = !e; if (!e) return;
    if (phone) {
      const l = shown(), i = l.indexOf(e), side = (d, x) => `<button class="ib" data-step="${d}" aria-label="${d < 0 ? "Previous" : "Next"} episode" ${x ? "" : "disabled"}>${ic(d < 0 ? "left" : "right", 26, 2.4)}</button>`;
      c.className = "card ep dock"; c.hidden = S.sel.size > 0 || S.picking;
      put(c, `<div class="dockbar">${side(-1, l[i - 1])}<div class="m"><h2 class="di cut">${e.episode}. ${esc(e.title)}</h2><p class="cut">${esc(describe(e))}</p></div>${side(1, l[i + 1])}</div><div class="dockacts">${mainButton(e)}<button class="b" data-ep="details">Details</button></div>`);
      const d = $("#sheet"); if (d.open && d._ep === e.id) { put(d, `<div class="ep insheet">${card(e, true)}</div><div class="foot"><button class="b" data-shut>Close</button></div>`); }
    } else { c.className = "card ep"; const top = c.scrollTop; if (put(c, card(e))) c.scrollTop = top; }
  },
  left(s, phone) {
    const l = eps(); 
    if (!l.length) return void put($("#tLeft"), `<div class="empty">One moment…</div>`);
    const n = {}; for (const e of l) { const k = letter(e); n[k] = (n[k] || 0) + 1; } const q = l.filter(e => S.active.items[e.id]).length;
    const chip = (k, t, g, c, always) => c || always || T.f === k ? `<button class="chip s40" data-fl="${k}" aria-pressed="${T.f === k}">${g ? glyph(g) : ""}${t}<span class="mu">${num(c || 0)}</span></button>` : "";
    const some = T.f !== "all" || T.how, hit = some ? l.filter(inPick) : l, tight = phone && l.length > 72;
    let h = `<div class="chips">${chip("all", "All", "", l.length, true)}${chip("w", "To check", "w", n.w, true)}${chip("m", "Missing", "m", n.m, true)}${chip("f", "Failed", "f", n.f)}${chip("n", "Timing not checked", "n", n.n)}${chip("p", "Picture only", "p", n.p)}${chip("x", "Not reachable", "x", n.x)}${chip("q", "In the queue", "r", q)}<span class="sp"></span>${some && hit.length ? `<button class="link" data-these style="height:40px">Pick these ${num(hit.length)}</button>` : ""}
      <select class="s40" data-how aria-label="By source" style="height:40px;font-size:15px">${HOWS.map(([k, t]) => `<option value="${k}" ${T.how === k ? "selected" : ""}>${t}</option>`).join("")}${(s.sound || []).length ? `<optgroup label="Can be heard in">${s.sound.map(([k, n]) => `<option value="s:${esc(k)}" ${T.how === "s:" + k ? "selected" : ""}>${esc(langName(k))} (${num(n)})</option>`).join("")}</optgroup>` : ""}</select></div>${(s.sound || []).length ? `<button class="lgbar" data-langs><span>Sound: ${s.sound.slice(0, 5).map(([k, n]) => `<b>${esc(langName(k))}</b> ${num(n)}`).join(", ")}</span><span class="link">Keep or remove languages${picksHere().length ? ` (${num(sizeOf(picksHere()))} picked)` : ""}</span></button>` : ""}`;
    for (const [no, list] of seasonsOf(l)) {
      const picked = list.filter(e => S.sel.has(s.id) || S.sel.has(e.id)).length, all = picked === list.length;
      h += `<section class="season"><div class="row"><h2 class="di">${no ? `Season ${no}` : "Specials"}<span>${plural(list.length, "episode")}</span></h2><span class="sp"></span><button class="link" data-season="${no}" style="height:36px;font-size:15px">${all ? "Clear" : "Select season"}</button></div><div class="cells ${tight ? "tight" : ""}">`
        + list.map(e => { const k = letter(e), on = S.sel.has(s.id) || S.sel.has(e.id), t = `${e.episode}. ${e.title}: ${WORD[k]}${S.active.items[e.id] && k !== "r" ? ", in the queue" : ""}`; return `<button class="c ${T.ep === e.id ? "cur" : ""} ${on ? "on" : ""} ${some && !inPick(e) ? "dim" : ""}" data-s="${k}" data-e="${esc(e.id)}" title="${esc(t)}" aria-label="${no ? `Season ${no}` : "Special"} episode ${esc(t)}" ${on ? 'aria-pressed="true"' : ""}>${e.episode}</button>`; }).join("") + `</div></section>`;
    }
    put($("#tLeft"), h + `<p class="hint" style="margin-top:14px">${phone ? "Slide a finger over the episodes to look through them." : "Drag across episodes to pick several."}</p>`);
  },
};
function pickEp(id, on) { const s = args[0]; if (S.sel.has(s)) { S.sel.delete(s); eps().forEach(e => e.mapped && S.sel.add(e.id)); } on ? S.sel.add(id) : S.sel.delete(id); }
async function epAction(k, btn) {
  const e = current(); if (!e) return;
  const name = show() ? `episode ${e.episode}, ${e.title}` : e.title;
  if ($("#sheet").open) $("#sheet").close();   // the menu would be behind it
  if (k === "menu") return actionMenu(btn, [e.id], name);
  if (k === "queue") return go("queue"); if (k === "ask") return go("ask/" + enc(e.id)); if (k === "time") return go("time/" + enc(e.id));
  if (k === "fix") return fix([e.id]); if (k === "again") return act("again", [e.id], name); if (k === "strip") return act("strip", [e.id], name); if (k === "langs") return languageBox([e.id], name);
  if (k === "details") { loadFiles(e.id); const d = $("#sheet"); d._h = null; d._ep = e.id; put(d, `<div class="ep insheet">${card(e, true)}</div><div class="foot"><button class="b" data-shut>Close</button></div>`); d.showModal(); return; }
  if (k === "forget" || k === "mark") { await post(`/api/items/${enc(e.id)}/synced`, {synced: k === "mark"}); toast(k === "mark" ? "Marked as synced" : "Forgotten: its timing counts as not checked"); await loadLibrary(); loadFiles(e.id); }
}
function titleClick(e) {
  const b = e.target.closest("button"); if (!b) return; const d = b.dataset, s = show();
  if (d.langs !== undefined) { const p = picksHere(); return p.length ? languageBox(p, plural(sizeOf(p), "video")) : languageBox([args[0]], s.title); }
  if (d.shut !== undefined) return $("#sheet").close();
  if (d.back !== undefined) return ways.length > 1 ? history.back() : go("");
  if (d.t === "fix") return fix([args[0]]); if (d.t === "menu") return actionMenu(b, [args[0]], s ? `All of ${s.title}` : "Other actions");
  if (d.ep) return epAction(d.ep, b);
  if (d.fl) { T.f = T.f === d.fl ? "all" : d.fl; return render(); }
  if (d.these !== undefined) { eps().filter(x => inPick(x) && x.mapped).forEach(x => pickEp(x.id, true)); S.picking = true; drawSel(); return render(); }
  if (d.step) { const l = shown(), i = l.findIndex(x => x.id === T.ep); return setEp(l[i + +d.step]?.id, true); }
  if (d.season !== undefined) { const l = eps().filter(x => x.season === +d.season && x.mapped), all = l.every(x => S.sel.has(args[0]) || S.sel.has(x.id)); l.forEach(x => pickEp(x.id, !all)); drawSel(); return render(); }
  if (d.del) return (async () => {
    if (!await sure("Delete this file?", `${d.del}\n\nThis can't be undone.`, "Delete", {danger: true})) return;
    const id = T.filesFor; await api(`/api/items/${enc(id)}/files?name=${enc(d.del)}`, {method: "DELETE"}); toast("Deleted " + d.del); await loadLibrary(); loadFiles(id);
  })();
}
$("#page").addEventListener("click", e => { if (cur && cur.name === "title" && !e.target.closest(".cells")) titleClick(e); });
$("#sheet").addEventListener("click", titleClick);
$("#page").addEventListener("change", e => { if (e.target.dataset.how !== undefined) { T.how = e.target.value; render(); } });
$("#page").addEventListener("toggle", e => { if (e.target.matches && e.target.matches("details.more") && current() && show()) T.more = e.target.open; }, true);
// ---- the episode grid: click to look, drag to pick; on a phone, slide to look through them ----
let grab = null;
const cellAt = e => { const c = document.elementFromPoint(e.clientX, e.clientY); return c && c.closest(".cells [data-e]"); };
$("#page").addEventListener("pointerdown", e => {
  const c = e.target.closest(".cells [data-e]"); if (!c || e.button) return;
  grab = {id: c.dataset.e, last: c.dataset.e, touch: e.pointerType === "touch", base: new Set(S.sel), moved: false, on: !(S.sel.has(args[0]) || S.sel.has(c.dataset.e))};
  if (!grab.touch) e.preventDefault(); else if (c.hasPointerCapture && c.hasPointerCapture(e.pointerId)) c.releasePointerCapture(e.pointerId);
});
addEventListener("pointermove", e => {
  if (!grab || !cur || cur.name !== "title") return; const c = cellAt(e); if (!c || c.dataset.e === grab.last) return;
  grab.last = c.dataset.e; grab.moved = true;
  if (grab.touch && !S.picking && !S.sel.size) return setEp(c.dataset.e);
  const l = shown(), a = l.findIndex(x => x.id === grab.id), b = l.findIndex(x => x.id === grab.last); S.sel = new Set(grab.base);
  l.slice(Math.min(a, b), Math.max(a, b) + 1).forEach(x => x.mapped && pickEp(x.id, grab.on)); drawSel(); render();
});
addEventListener("pointercancel", () => { grab = null; });
addEventListener("pointerup", e => {
  if (!grab) return; const g = grab; grab = null; if (g.moved || !cur || cur.name !== "title") return;
  const l = shown(), x = l.find(y => y.id === g.id); if (!x) return;
  if (e.shiftKey && T.anchor) { const a = l.findIndex(y => y.id === T.anchor), b = l.indexOf(x); l.slice(Math.min(a, b), Math.max(a, b) + 1).forEach(y => y.mapped && pickEp(y.id, true)); drawSel(); return render(); }
  if (S.picking || S.sel.size || e.ctrlKey || e.metaKey) { if (x.mapped) pickEp(x.id, g.on); drawSel(); if (!g.touch) setEp(g.id); return render(); }
  setEp(g.id);
});
$("#page").addEventListener("keydown", e => {
  const c = e.target.closest(".cells [data-e]"); if (!c) return; const l = shown(), i = l.findIndex(x => x.id === c.dataset.e), st = {ArrowRight: 1, ArrowLeft: -1}[e.key];
  if (st && l[i + st]) { e.preventDefault(); setEp(l[i + st].id, true); const n = $(`.cells [data-e="${CSS.escape(l[i + st].id)}"]`); if (n) n.focus(); }
  else if (e.key === "Enter") setEp(c.dataset.e); else if (e.key === " ") { e.preventDefault(); pickEp(c.dataset.e, !(S.sel.has(args[0]) || S.sel.has(c.dataset.e))); drawSel(); render(); }
});

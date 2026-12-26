"use strict";
// ---------- the queue: what is being read right now, and what comes after ----------
const Q = {tab: "waiting", filter: "all", rows: [], total: 0, busy: false, again: null, open: new Set(), logs: {}, sig: "", pick: null, loaded: false};
const noPick = () => { Q.pick = {all: false, ids: new Set(), groups: new Set(), seasons: new Set()}; };
noPick();
const seasonKey = k => { const i = k.lastIndexOf("|"); return {group: k.slice(0, i), season: +k.slice(i + 1)}; };
function pickCount() {
  const p = Q.pick, c = S.jobs ? S.jobs.counts : {}, warn = S.jobs ? S.jobs.warn || 0 : 0;
  if (p.all) return Q.tab === "waiting" ? (c.queued || 0) + (c.held || 0) : ({done: (c.done || 0) - warn, warn, failed: c.failed || 0, later: c.later || 0, cancelled: c.cancelled || 0})[Q.filter] ?? finished(c);
  let n = p.ids.size;
  for (const g of Q.rows) if (p.groups.has(g.group)) n += g.count; else for (const s of g.seasons || []) if (p.seasons.has(g.group + "|" + s.season)) n += s.count;
  return n;
}
async function loadQueue(fresh) {
  if (Q.busy) { Q.again = !!fresh || !!Q.again; return; }   // never drop a request: do it right after this one
  Q.busy = true; Q.again = null; const at = Q.tab + Q.filter, open = [...Q.open].filter(k => k.startsWith("s:")).map(k => k.slice(2)).join(",");
  try {
    const r = await api("/api/queue?" + new URLSearchParams({section: Q.tab, filter: Q.tab === "waiting" ? "all" : Q.filter, offset: 0, limit: fresh ? 100 : Math.min(500, Math.max(100, Q.rows.length)), group: "1", open}));
    if (at === Q.tab + Q.filter) { Q.rows = r.items; Q.total = r.total; Q.loaded = true; drawQueue(); } else Q.again = true;
  } catch (e) {} finally { Q.busy = false; }
  if (Q.again !== null) loadQueue(Q.again);
}
async function moreRows() {
  if (Q.busy || Q.rows.length >= Q.total) return; Q.busy = true; const at = Q.tab + Q.filter;
  try { const r = await api("/api/queue?" + new URLSearchParams({section: Q.tab, filter: Q.tab === "waiting" ? "all" : Q.filter, offset: Q.rows.length, limit: 200, group: "1", open: ""})); if (at === Q.tab + Q.filter) { Q.rows = Q.rows.concat(r.items); Q.total = r.total; drawQueue(); } } catch (e) {} finally { Q.busy = false; }
}
async function bulk(action, only) {
  const p = Q.pick, body = only || {all: p.all, ids: [...p.ids], groups: [...p.groups], seasons: [...p.seasons].map(seasonKey)}, fin = ["retry", "drop"].includes(action);
  const r = await post(fin ? "/api/queue/finished" : action === "release" ? "/api/queue/release" : "/api/queue/bulk", {...body, action: action === "drop" ? "remove" : action, filter: Q.filter}), n = num(r.count);
  toast({next: `${n} moved to the front`, hold: `${n} on hold until you start them`, release: `${n} started`, remove: `${n} removed from the queue`, drop: `${n} removed from the list`, retry: r.count ? `${n} in the queue again` : "Nothing added: already waiting, or no longer in the library"}[action]);
  if (!only) noPick(); loadQueue(); pollJobs();
}
const box = (attr, on, off, what) => `<label class="tick"><input type="checkbox" class="qb" ${attr} ${on ? "checked" : ""} ${off ? "disabled" : ""} aria-label="Pick ${esc(what)}"></label>`;
const modes = g => g.modes.map(([m, n]) => g.modes.length > 1 ? `${num(n)} ${(MODE[m] || m).toLowerCase()}` : (MODE[m] || m).toLowerCase()).join(", ");
const states = x => [x.warn && `<span>${num(x.warn)} to look at</span>`, x.failed && `<span class="bad">${num(x.failed)} failed</span>`, x.later && `<span>${num(x.later)} will try again</span>`].filter(Boolean).join(", ");
function jobRow(j, covered, inShow) {
  const wait = j.status === "queued", open = Q.open.has(j.id), o = j.outcome, m = EP.exec(j.title), t = inShow && m ? `${+m[3]}. ${m[4]}` : m ? shortName(j.title) : j.title;
  const line = wait ? `${MODE[j.mode] || j.mode}${j.held ? ", on hold" : ""}` : `<span class="${o.state === "failed" ? "bad" : o.state === "good" ? "good" : ""}">${esc(o.label)}</span>${o.why && o.why !== o.label ? `. ${esc(o.why)}` : ""}`;
  return `<div class="li">${box(`data-pi="${j.id}"`, Q.pick.all || covered || Q.pick.ids.has(j.id), Q.pick.all || covered, t)}<button class="tt" data-log="${j.id}" aria-expanded="${open}"><strong>${esc(t)}</strong><small>${line}</small></button>${wait ? `<button class="b sm" data-next="${j.id}">Do next</button><button class="ib" data-rm="${j.id}" aria-label="Remove ${esc(t)} from the queue">${ic("x", 18, 2.4)}</button>` : `<button class="b sm" data-retry="${j.id}">${j.status === "done" ? "Do again" : "Try again"}</button><button class="ib" data-drop="${j.id}" aria-label="Remove ${esc(t)} from this list">${ic("x", 18, 2.4)}</button>`}</div>
    ${open ? `<p class="pre" style="padding:0 0 10px 44px">${esc(Q.logs[j.id] || "Loading…")}</p><p style="padding:0 0 12px 44px"><a href="#/title/${j.series_id ? enc(j.series_id) + "/" : ""}${enc(j.item_id)}">Open its page</a></p>` : ""}`;
}
function groupRow(g) {
  const wait = Q.tab === "waiting", p = Q.pick, gsel = p.all || p.groups.has(g.group), j = g.jobs && g.jobs[0];
  if (g.movie && !wait) return `<div class="grp">${jobRow(j, false)}</div>`;
  const open = Q.open.has("g:" + g.group), when = !wait ? "" : g.start == null ? "On hold" : S.jobs && S.jobs.paused ? "" : atTime(g.start), some = !gsel && ((g.seasons || []).some(s => p.seasons.has(g.group + "|" + s.season)));
  let body = "";
  if (open && g.movie) body = `<div class="gb" style="padding-left:0">${jobRow(j, gsel)}</div>`;
  else if (open) body = `<div class="gb">${g.tally && g.tally.length ? `<p class="hint" style="padding-bottom:8px">${g.tally.map(t => `${num(t.n)} ${esc(t.text)}`).join(", ")}</p>` : ""}${(g.seasons || []).map(s => {
    const k = g.group + "|" + s.season, so = Q.open.has("s:" + k), on = gsel || p.seasons.has(k), name = s.season ? `Season ${s.season}` : "Specials";
    return `<div class="li">${box(`data-ps="${esc(k)}"`, on, gsel, `${g.title}, ${name}`)}<button class="tt" data-sk="${esc(k)}" aria-expanded="${so}"><strong>${name}</strong><small>${plural(s.count, "episode")}${states(s) ? `, ${states(s)}` : ""}</small></button><button class="ib" data-sk="${esc(k)}" aria-expanded="${so}" aria-label="Show the episodes of ${name}"><span class="chev">${ic("right", 20)}</span></button></div>${so ? `<div style="padding-left:14px">${s.jobs.length ? s.jobs.map(x => jobRow(x, on, true)).join("") : `<p class="hint" style="padding:8px 0">Loading…</p>`}${s.jobs.length && s.count > s.jobs.length ? `<p class="hint">and ${num(s.count - s.jobs.length)} more</p>` : ""}</div>` : ""}`;
  }).join("")}</div>`;
  const line = g.movie ? `Movie, ${modes(g)}` : `${plural(g.count, "episode")}${wait ? `, ${modes(g)}` : states(g) ? `, ${states(g)}` : ""}`;
  return `<div class="grp"><div class="gh">${box(`data-pg="${esc(g.group)}" ${some ? 'data-half="1"' : ""}`, gsel, p.all, g.title)}<button class="tt" data-gk="${esc(g.group)}" aria-expanded="${open}"><strong>${esc(g.movie ? longName(g.title) : g.title)}</strong><small>${line}</small></button><span class="when">${when}</span><button class="ib" data-gk="${esc(g.group)}" aria-expanded="${open}" aria-label="Show what is in ${esc(g.title)}"><span class="chev">${ic("right", 20)}</span></button></div>${body}</div>`;
}
function drawQueue() {
  const list = $("#qList"), r = S.jobs; if (!list || !r) return;
  const c = r.counts, wait = Q.tab === "waiting", left = (c.queued || 0) + (c.running || 0), n = pickCount(), warn = r.warn || 0;
  const sub = wait ? left ? r.paused ? `${plural(left, "video")}, paused` : `${plural(left, "video")}${r.eta_seconds ? `, done at about ${atTime(r.eta_seconds)}` : ""}` : c.held ? "" : "Nothing is waiting." : `${plural(finished(c), "video")} so far`;
  put($("#qTop"), `<div class="qh"><h1 class="di">${wait ? "Up next" : "Finished"}</h1>${wait ? left ? `<button class="b ${r.paused ? "main" : "fill"}" data-a="${r.paused ? "resume" : "pause"}">${ic(r.paused ? "play" : "pause", 18, 2.5)}${r.paused ? "Resume" : "Pause"}</button>` : "" : `<button class="b" data-a="wait">${ic("left", 18, 2.4)}Up next</button>`}</div><p class="mu" style="margin:0 0 14px">${sub}</p>
    ${r.hold && r.hold.drive && left ? `<div class="note">Drive ${esc(r.hold.drive)} isn't there right now, so its videos wait. It goes on by itself when the drive is back.</div>` : ""}${r.hold && r.hold.watching && left ? `<div class="note">${r.hold.bypass ? "Carrying on" : "Waiting"} while someone is watching: ${esc(r.hold.watching.join(", "))}.<div class="row"><button class="b sm" data-a="${r.hold.bypass ? "holdon" : "bypass"}">${r.hold.bypass ? "Wait after all" : "Carry on anyway"}</button></div></div>` : ""}`);
  const f = [["all", "All", finished(c)], ["done", "Fine", Math.max(0, (c.done || 0) - warn)], ["warn", "To look at", warn], ["failed", "Failed", c.failed || 0], ["later", "Will try again", c.later || 0], ["cancelled", "Cancelled", c.cancelled || 0]];
  // (while waiting: what is done, at the top, because the list below can be hundreds of rows long)
  const go = (n, t, a) => n ? `<button class="chip s40" data-a="${a}">${t}<span class="mu">${num(n)}</span></button>` : "";
  put($("#qChips"), wait ? go(finished(c), "Finished", "finished") + go(c.failed, "Failed", "failed") + go(c.later, "Will try again", "later") + go(c.held, "Start those on hold", "release") : f.filter(x => x[2] || x[0] === "all" || x[0] === Q.filter).map(([k, t, n]) => `<button class="chip s40" data-f="${k}" aria-pressed="${Q.filter === k}">${t}<span class="mu">${num(n)}</span></button>`).join("") + (Q.filter === "failed" && c.failed ? `<button class="chip s40" data-a="retry">${c.failed > 1 ? "Try all of them again" : "Try it again"}</button>` : ""));
  put(list, !Q.loaded ? "" : Q.total ? Q.rows.map(groupRow).join("") + (Q.total > Q.rows.length ? `<p class="hint" style="padding:14px 0">Showing ${num(Q.rows.length)} of ${num(Q.total)}. Scroll for more.</p>` : "") : `<div class="empty">${wait ? `Pick something in the library and press Fix subtitles.<br><br><a href="#/">Go to the library</a>` : "Nothing here."}</div>`);
  $$("[data-half]", list).forEach(x => x.indeterminate = true);
  const b = (t, a) => `<button class="b" data-a="${a}">${t}</button>`;
  put($("#qPick"), n ? `<div class="pickbar"><strong>${num(n)} picked</strong>${wait ? b("Do next", "p-next") + (c.held ? b("Start", "p-release") : "") + (c.queued ? b("Hold", "p-hold") : "") + b("Remove", "p-remove") : b("Do again", "p-retry") + b("Remove", "p-drop")}<button class="ib" data-a="p-none" aria-label="Clear the pick">${ic("x", 18, 2.4)}</button></div>` : "");
  const foot = (t, s, b) => `<div><span><strong>${t}</strong><small>${s}</small></span>${b}</div>`, sm = (t, a) => `<button class="b sm" data-a="${a}">${t}</button>`;
  put($("#qFeet"), !wait ? foot(`${num(finished(c))} on the list`, "", sm("Clear…", "clear")) + (Q.total ? foot("Pick all of these", "", sm("Pick all", "all")) : "") : [(c.queued || 0) + (c.held || 0) > 0 && foot("Everything that waits", "", sm("Pick all", "all") + sm("Remove all", "cancel"))].filter(Boolean).join(""));
}
const heardAt = h => { const all = Math.max(1, Math.ceil(h.total / 60)); return `minute ${Math.min(all, Math.floor(h.at / 60) + 1)} of ${all}`; };
function drawStage() {
  const st = $("#lStage"), r = S.jobs; if (!st || !r) return; const j = r.running, c = r.counts, live = LV.r;
  // the last picture stays while its own video is finished; it says nothing about the next one
  if (live && live.on) LV.job = j && j.id; else if (LV.cur && j && LV.job !== j.id) Object.assign(LV, {buf: [], past: [], cur: null});
  const pics = live && (live.on || (j && LV.cur));
  $("#live").classList.toggle("idle", !j);
  const h = !(live && live.on) && j && j.heard && j.heard.total ? j.heard : null;   // listening: how far, and what is said there
  const n = h ? `Listening, ${heardAt(h)}` : live && live.on && live.total ? `${esc(live.phase)}, ${num(live.done)} of ${num(live.total)}` : j ? `${esc(j.stage)}, ${j.progress || 0}%` : "";
  put($("#lHead"), `<strong>${j ? esc(longName(j.title)) : r.paused && c.queued ? "The queue is paused" : c.queued ? "Starting…" : "Nothing to do right now"}</strong><span>${n}</span>`);
  const pc = h ? h.at / h.total * 100 : live && live.on && live.total ? live.done / live.total * 100 : j ? j.progress || 0 : 0; $("#lBar").style.width = (j ? Math.max(1, pc) : 0) + "%";
  put($("#lFoot"), j ? `<span>${h && h.at ? "What it hears" : pics && LV.cur ? `From the disc, at ${clock(LV.cur.start)}` : esc(MODE[j.mode] || j.mode)}</span><span class="row" style="gap:10px"><button class="b sm" data-a="full">Full screen</button><button class="b sm" data-a="stop">Stop this one</button></span>` : "");
  if (!pics || h) {
    Q.shown = null; const t = r.tally || {parts: []};
    put($("#lMid"), h && h.text ? `<span class="hears">${esc(h.text)}</span>` : h && h.at ? `<span class="mu">No one is talking right now</span>` : j ? `<span>${esc((j.log || []).slice(-1)[0] || j.message || "Getting started…")}</span>` : t.parts.length ? `<span>${t.show ? esc(t.show) + ": " : "Last time: "}${t.parts.map(p => `${num(p.n)} ${esc(p.text)}`).join(", ")}</span>` : `<span class="mu">Work shows up here as it happens.</span>`);
    put($("#lRead"), j ? `<div class="log">${(h && h.at ? (j.log || []).slice(-4) : (j.log || []).slice(-5, -1)).map(esc).join("<br>") || esc(MODE[j.mode] || "")}</div>` : `<span class="mu" style="color:#bcad9b">${t.parts.some(p => p.state === "look") ? `<a href="#/list">See what needs a look</a>` : ""}</span>`);
    put($("#lPast"), "");
  }
}
function showPicture(it) {
  const mid = $("#lMid"); if (!mid || Q.shown === it) return; Q.shown = it; mid._h = null;
  const w0 = mid.clientWidth, wide = Math.min(94, Math.max(18, it.w / 1920 * (w0 < 600 ? 230 : 135))), b = document.createElement("div"), img = new Image(); img.src = it.src; img.alt = it.text; b.className = "lpic"; b.style.width = wide + "%"; b.append(img);
  const tall = mid.clientHeight * .9, high = w0 * wide / 100 * it.h / it.w; if (high > tall) b.style.width = wide * tall / high + "%";
  for (const w of it.words) { const d = document.createElement("div"); d.className = "w"; d.style.cssText = `left:${w.x}%;top:${w.y}%;width:${w.w}%;height:${w.h}%;animation-delay:${Math.round(w.x * 8.5)}ms`; b.append(d); }
  const beam = document.createElement("div"); beam.className = "beam"; b.append(beam); mid.replaceChildren(b);
  let y = null; const rd = $("#lRead"); rd._h = null;
  rd.innerHTML = `<div class="said">${it.words.map(w => { const br = y !== null && w.y - y > 22 ? "<br>" : " "; y = w.y; return `${br}<span style="animation-delay:${Math.round(w.x * 8.5 + 60)}ms">${esc(w.t)}</span>`; }).join("")}</div>`;
  put($("#lPast"), LV.past.map(p => `<li><span>${clock(p.start)}</span><span>${esc(p.text.replace(/\n/g, " "))}</span></li>`).join(""));
}
PAGES.queue = {
  html: () => `<div class="phonebar"><h1 class="di">Queue</h1></div><div class="q2"><div><section id="live" aria-label="What is being worked on"><div class="lstage screen" id="lStage"><div class="head" id="lHead"></div><div class="mid" id="lMid"></div><div class="foot" id="lFoot"></div></div><span class="pbar" style="border-radius:0;height:6px;background:#33271e"><i id="lBar" style="width:0"></i></span><div class="lread screen" id="lRead"></div></section><ul class="past" id="lPast"></ul></div>
    <section class="r" aria-label="The list"><div id="qTop"></div><div class="chips" id="qChips" style="margin-bottom:10px"></div><div id="qList"></div><div id="qPick"></div><div class="feet" id="qFeet"></div></section></div>`,
  enter(fresh) { if (fresh) { Q.open.clear(); noPick(); Q.tab = args[0] === "done" ? "finished" : "waiting"; Q.filter = "all"; Q.rows = []; Q.loaded = false; Q.sig = ""; Q.shown = null; } loadQueue(true); if (LV.cur && LV.on) setTimeout(() => showPicture(LV.cur), 0); liveTick(); },
  render() { drawQueue(); drawStage(); },
  jobs(r) { const s = JSON.stringify([r.counts, r.running && r.running.id]); if (s !== Q.sig) { Q.sig = s; loadQueue(); } drawQueue(); drawStage(); },
  live() { drawStage(); }, picture(it) { showPicture(it); drawStage(); },
};
addEventListener("scroll", () => { if (cur && cur.name === "queue" && innerHeight + scrollY > document.documentElement.scrollHeight - 700) moreRows(); }, {passive: true});
function qTab(tab, filter = "all") { Q.tab = tab; Q.filter = filter; Q.open.clear(); noPick(); Q.rows = []; Q.total = 0; Q.loaded = false; drawQueue(); loadQueue(true); const y = $(".q2 .r").getBoundingClientRect().top + scrollY - 10; if (scrollY > y) scrollTo(0, y); }
$("#page").addEventListener("click", async e => {
  if (!cur || cur.name !== "queue") return;
  const b = e.target.closest("button,input.qb"); if (!b) return; const d = b.dataset, p = Q.pick;
  if (b.classList.contains("qb")) {
    const flip = (set, k) => b.checked ? set.add(k) : set.delete(k), g = k => Q.rows.find(x => x.group === k);
    if (d.pi) flip(p.ids, d.pi);
    if (d.pg) { flip(p.groups, d.pg); for (const s of (g(d.pg) || {}).seasons || []) { p.seasons.delete(d.pg + "|" + s.season); s.jobs.forEach(j => p.ids.delete(j.id)); } }   // the show covers its seasons and episodes
    if (d.ps) { flip(p.seasons, d.ps); const k = seasonKey(d.ps), s = ((g(k.group) || {}).seasons || []).find(x => x.season === k.season); if (s) s.jobs.forEach(j => p.ids.delete(j.id)); }
    return drawQueue();
  }
  if (d.gk) { const k = "g:" + d.gk; if (Q.open.delete(k)) { for (const x of [...Q.open]) if (x.startsWith("s:" + d.gk + "|")) Q.open.delete(x); } else { Q.open.add(k); const g = Q.rows.find(x => x.group === d.gk); if (g && g.seasons && g.seasons.length === 1) { Q.open.add(`s:${d.gk}|${g.seasons[0].season}`); loadQueue(); } } return drawQueue(); }
  if (d.sk) { const k = "s:" + d.sk; if (!Q.open.delete(k)) { Q.open.add(k); loadQueue(); } return drawQueue(); }
  if (d.log) {
    if (Q.open.delete(d.log)) return drawQueue(); Q.open.add(d.log); drawQueue();
    try { const j = await api(`/api/jobs/${d.log}`); Q.logs[d.log] = [...(j.log || []), ...((j.log || []).includes(j.message) ? [] : [j.message])].filter(Boolean).join("\n") || "Nothing on record."; } catch (x) { Q.logs[d.log] = "Couldn't load the details."; } return drawQueue();
  }
  if (d.next) { await post(`/api/jobs/${d.next}/next`); toast("Moved to the front"); return loadQueue(); }
  if (d.rm) { await post(`/api/jobs/${d.rm}/cancel`); p.ids.delete(d.rm); loadQueue(); return pollJobs(); }
  if (d.retry) return bulk("retry", {ids: [d.retry]}); if (d.drop) { p.ids.delete(d.drop); return bulk("drop", {ids: [d.drop]}); }
  if (d.f) return qTab("finished", d.f);
  const c = S.jobs.counts, A = {
    pause: () => post("/api/queue/pause"), resume: () => post("/api/queue/resume"), bypass: () => post("/api/queue/watch-bypass", {on: true}), holdon: () => post("/api/queue/watch-bypass", {on: false}),
    release: async () => { const r = await post("/api/queue/release"); toast(`${num(r.count)} started`); }, retry: async () => { const r = await post("/api/queue/retry-failed"); toast(`${num(r.added)} in the queue again`); },
    cancel: async () => { const n = (c.queued || 0) + (c.held || 0); if (await sure(`Remove all ${num(n)} from the queue?`, c.held ? `${num(c.held)} of them ${c.held === 1 ? "is" : "are"} on hold. Nothing happens to the videos.` : "Nothing happens to the videos.", "Remove all")) { const r = await post("/api/jobs/cancel"); toast(`${num(r.cancelled)} removed`); } },
    stop: async () => { const j = S.jobs.running; if (j && await sure(`Stop ${longName(j.title)}?`, "Its files stay as they were.", "Stop")) { await post(`/api/jobs/${j.id}/cancel`); toast("Stopping…"); } },
    full: () => { document.fullscreenElement ? document.exitFullscreen() : $("#live").requestFullscreen && $("#live").requestFullscreen().catch(() => {}); },
    finished: () => qTab("finished"), failed: () => qTab("finished", "failed"), later: () => qTab("finished", "later"), wait: () => qTab("waiting"), all: () => { noPick(); Q.pick.all = true; }, clear: clearList,
    "p-none": noPick, "p-next": () => bulk("next"), "p-hold": () => bulk("hold"), "p-release": () => bulk("release"), "p-retry": () => bulk("retry"),
    "p-remove": async () => { const n = pickCount(); if (n < 2 || await sure(`Remove ${num(n)} from the queue?`, "Nothing happens to the videos.", "Remove")) await bulk("remove"); }, "p-drop": async () => { const n = pickCount(); if (n < 2 || await sure(`Take ${num(n)} off the list?`, "Your subtitles stay as they are.", "Remove")) await bulk("drop"); },
  };
  if (A[d.a]) { await A[d.a](); drawQueue(); if (!["finished", "failed", "later", "wait", "full", "all", "p-none"].includes(d.a)) { pollJobs(); loadQueue(); } }
});
// clearing the finished list: what went well goes, what still needs you stays unless you say so
async function clearList() {
  const c = S.jobs.counts, warn = S.jobs.warn || 0, kinds = [["done", "Finished fine", Math.max(0, (c.done || 0) - warn), true], ["cancelled", "Cancelled", c.cancelled || 0, true], ["warn", "To look at", warn, false], ["failed", "Failed", c.failed || 0, false]].filter(k => k[2]);
  const r = await sure("Clear the finished list", "", "Clear", {html: `<p>Only this list is cleared. Your subtitles stay, and so does what Captionarr knows about each video.</p>` + kinds.map(([k, t, n, on]) => `<label class="pickl"><input type="checkbox" value="${k}" ${on ? "checked" : ""}>${t} (${num(n)})</label>`).join(""), read: d => $$("input:checked", d).map(x => x.value)});
  if (!r) return; let n = 0; for (const k of r) n += (await post("/api/queue/finished", {action: "remove", all: true, filter: k})).count; toast(n ? `${num(n)} cleared from the list` : "Nothing cleared"); noPick();
}

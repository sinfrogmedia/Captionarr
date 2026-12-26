"use strict";
// ---------- small helpers ----------
const $ = (s, b) => (b || document).querySelector(s), $$ = (s, b) => [...(b || document).querySelectorAll(s)];
const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c]));
const num = n => (n || 0).toLocaleString("en-US");
const plural = (n, one, many) => `${num(n)} ${n === 1 ? one : (many || one + "s")}`;
const pad2 = n => String(n).padStart(2, "0");
const enc = encodeURIComponent;
const POLLS = /^\/api\/(status|jobs|live)\b(?!\/)/;   // asked over and over: one that hangs (the phone changed networks) is given up
const api = async (path, opts = {}) => {
  let r;
  try { r = await fetch(path, {headers: {"Content-Type": "application/json"}, signal: AbortSignal.timeout && POLLS.test(path) ? AbortSignal.timeout(25000) : undefined, ...opts}); }
  catch (e) { const x = new Error("Can't reach Captionarr. Is it still running on the computer?"); x.offline = true; throw x; }
  let body = null; try { body = await r.json(); } catch (e) {}
  if (r.status === 401) { location.href = "/login?next=" + enc(location.pathname + location.search + location.hash); throw new Error("Signed out"); }
  if (!r.ok) throw new Error((body && body.detail) || `Something went wrong (${path.split("?")[0]}, ${r.status})`);
  return body;
};
const post = (path, body) => api(path, {method: "POST", body: JSON.stringify(body || {})});
const store = { get(k, d) { try { return localStorage.getItem(k) ?? d; } catch (e) { return d; } }, set(k, v) { try { localStorage.setItem(k, v); } catch (e) {} } };
const isPhone = () => matchMedia("(max-width:760px)").matches;
const clock = ms => { const s = Math.max(0, Math.floor(ms / 1000)); return `${s >= 3600 ? Math.floor(s / 3600) + ":" : ""}${pad2(Math.floor(s / 60) % 60)}:${pad2(s % 60)}`; };
function took(sec) {
  if (sec == null) return "";
  sec = Math.round(sec); if (sec < 60) return `${sec} s`;
  const m = Math.round(sec / 60); if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60), mm = m % 60; return mm ? `${h} h ${mm} min` : `${h} h`;
}
const atTime = sec => {
  const d = new Date(Date.now() + sec * 1000), t = d.toLocaleTimeString("en-US", {hour: "numeric", minute: "2-digit"});
  return d.toDateString() === new Date().toDateString() ? t : `${d.toLocaleDateString("en-US", {weekday: "short"})} ${t}`;
};
// "Black Clover S01E160 – The Messenger" -> the way a person says it
const EP = /^(.*) S(\d+)E(\d+) [–·-] ?(.*)$/;
const longName = t => { const m = EP.exec(t || ""); return m ? `${m[1]}, season ${+m[2]}, episode ${+m[3]}` : t || ""; };
const shortName = t => { const m = EP.exec(t || ""); return m ? `${m[1]}, S${+m[2]} E${+m[3]}` : t || ""; };

/// The reason for a doubt without the shop talk.
const plainWhy = t => { t = String(t || "").replace(/^[^:]{3,40} — [^:]{3,40}: /, "").replace(/[Ss]hifted ([+-])(\d+(?:\.\d+)?)s/g, (m, d, n) => `moved ${+(+n).toFixed(1)} s ${d === "+" ? "later" : "earlier"}`).replace(/\bmoved ([+-])(\d+(?:\.\d+)?)s/gi, (m, d, n) => `moved ${+(+n).toFixed(1)} s ${d === "+" ? "later" : "earlier"}`)
  .replace(/speech match (\d+)% → (\d+)%/g, "lines fall on talking $2% of the time, before it was $1%").replace(/ ?\(×[\d.]+\)/g, "").replace(/ — /g, ", ").trim(); return t ? t[0].toUpperCase() + t.slice(1) : ""; };

const P = {search:'<circle cx="11" cy="11" r="6.5"/><path d="M16 16l5 5"/>',stats:'<path d="M5 20v-7M12 20V4M19 20v-11"/>',gear:'<path d="M4 7h9M19 7h1M4 17h1M11 17h9"/><circle cx="16" cy="7" r="3"/><circle cx="8" cy="17" r="3"/>',
  down:'<path d="M6 9l6 6 6-6"/>',right:'<path d="M9 6l6 6-6 6"/>',left:'<path d="M15 6l-6 6 6 6"/>',check:'<path d="M4.5 12.5l5 5 10-11"/>',pause:'<path d="M8 5v14M16 5v14"/>',play:'<path d="M7 4.5v15l12.5-7.5z"/>',
  undo:'<path d="M9 7H15a5 5 0 010 10H7M9 7l4-4M9 7l4 4"/>',x:'<path d="M6 6l12 12M18 6L6 18"/>',sun:'<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2.5M12 19v2.5M2.5 12H5M19 12h2.5M5.3 5.3L7 7M17 17l1.7 1.7M18.7 5.3L17 7M7 17l-1.7 1.7"/>',
  moon:'<path d="M19.5 14.5A8 8 0 019.5 4.5a8 8 0 1010 10z"/>',grid:'<rect x="4" y="4" width="6.5" height="16" rx="1"/><rect x="13.5" y="4" width="6.5" height="16" rx="1"/>',strips:'<path d="M4 6.5h16M4 12h11M4 17.5h14"/>',
  more:'<path d="M5 12h.01M12 12h.01M19 12h.01"/>',lib:'<rect x="3.5" y="4" width="7" height="16" rx="1"/><rect x="13.5" y="4" width="7" height="16" rx="1"/>',eye:'<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="2.8"/>',
  queue:'<path d="M4 6h16M4 12h16M4 18h10"/>',out:'<path d="M9 21H5a2 2 0 01-2-2V5a2 2 0 012-2h4M16 17l5-5-5-5M21 12H9"/>',again:'<path d="M20 11a8 8 0 10-2.3 5.7M20 4v7h-7"/>',full:'<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>'};
const ic = (n, s = 20, w = 2, fill = "none") => `<svg width="${s}" height="${s}" viewBox="0 0 24 24" fill="${fill}" stroke="currentColor" stroke-width="${n === "more" ? 3.4 : w}" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${P[n]}</svg>`;
const LOGO = s => `<img src="/static/logo.svg" alt="" width="${s}" height="${s}">`;
const glyph = s => `<span class="c g" data-s="${s}" aria-hidden="true"></span>`;

// set innerHTML only when it changed, and never throw the keyboard back to the top of the page
function put(el, html) {
  if (!el || el._h === html) return false;
  el._h = html;
  const a = document.activeElement; let find = null;
  if (a && el.contains(a)) {
    if (a.id) find = "#" + CSS.escape(a.id);
    else { const d = [...a.attributes].filter(x => x.name.startsWith("data-")); if (d.length) find = d.map(x => `[${x.name}="${CSS.escape(x.value)}"]`).join(""); }
  }
  el.innerHTML = html;
  if (find) { const n = $(find, el); if (n) n.focus({preventScroll: true}); }
  return true;
}
// a list where only the rows that changed are touched: [[key, html], …]
const tpl = document.createElement("template");
function patch(box, rows) {
  const have = new Map();
  for (const c of [...box.children]) c._k ? have.set(c._k, c) : c.remove();
  let at = box.firstElementChild;
  for (const [k, html] of rows) {
    let el = have.get(k);
    if (!el || el._h !== html) {
      tpl.innerHTML = html;
      const n = tpl.content.firstElementChild; n._k = k; n._h = html;
      if (el) {
        const a = $("img", el), b = $("img", n); if (a && b && a.getAttribute("src") === b.getAttribute("src")) b.replaceWith(a);   // the loaded picture stays, so it doesn't flash
        if (at === el) at = el.nextElementSibling;
        el.remove();
      }
      el = n; box.insertBefore(el, at);
    } else if (el === at) at = at.nextElementSibling;
    else box.insertBefore(el, at);
    have.delete(k);
  }
  for (const el of have.values()) el.remove();
}

// ---------- messages and questions ----------
let toastT;
function toast(msg, act, fn) {
  const t = $("#toast");
  t.innerHTML = `<span>${esc(msg)}</span>${act ? `<button type="button">${esc(act)}</button>` : ""}`;
  if (act) $("button", t).onclick = () => { t.classList.remove("on"); fn(); };
  t.classList.add("on"); clearTimeout(toastT); toastT = setTimeout(() => t.classList.remove("on"), Math.max(act ? 7000 : 3000, msg.length * 65));
}
// a button whose request fails must never fail silently
addEventListener("unhandledrejection", e => { if (e.reason && e.reason.message) { toast(e.reason.message); e.preventDefault(); } });
/// Ask before something that can't be undone. Resolves to true/false, or to what `read` returns.
function sure(title, body, ok, o = {}) {
  return new Promise(done => {
    const d = $("#dlg");
    d.innerHTML = `<h2 class="di" id="dlgT">${esc(title)}</h2><div class="body">${o.html || esc(body)}</div><div class="foot"><button class="b" id="dNo">${esc(o.no || "Cancel")}</button><button class="b ${o.danger ? "solid" : "main"}" id="dYes">${esc(ok)}</button></div>`;
    let r = false;
    $("#dNo").onclick = () => d.close(); $("#dYes").onclick = () => { r = o.read ? o.read(d) : true; d.close(); };
    d.onclose = () => { d.onclose = null; done(r); };
    d.showModal(); (o.danger ? $("#dNo") : $("#dYes")).focus();
  });
}
let menuFrom = null;
/// A menu next to the button that opened it; on phones it comes up from the bottom.
function openMenu(btn, html, title, one, align = "right") {
  closeMenu(); menuFrom = btn;
  $("#over").innerHTML = `<div class="shade"></div><div class="menu ${one ? "one" : ""}" role="menu"><h2 class="x di"><span>${esc(title)}</span><button class="ib" data-close aria-label="Close">${ic("x", 22, 2.4)}</button></h2>${html}</div>`;
  const m = $(".menu"), r = btn.getBoundingClientRect();
  if (!isPhone()) {
    const w = m.offsetWidth, h = m.offsetHeight;
    m.style.left = Math.max(12, Math.min(innerWidth - w - 12, align === "right" ? r.right - w : r.left)) + "px";
    m.style.top = (r.bottom + h + 16 < innerHeight || r.top < h + 16 ? Math.max(8, Math.min(r.bottom + 8, innerHeight - h - 8)) : r.top - h - 8) + "px";
  }
  btn.setAttribute("aria-expanded", "true");
  const f = $("button:not(.x button):not([data-close])", m); if (f && !isPhone()) f.focus({preventScroll: true});
  return m;
}
function closeMenu(back) {
  if (!$("#over").firstChild) return;
  $("#over").innerHTML = ""; if (menuFrom) { menuFrom.setAttribute("aria-expanded", "false"); if (back) menuFrom.focus(); }
  menuFrom = null;
}
$("#over").addEventListener("click", e => { if (e.target.closest(".shade,[data-close]")) closeMenu(); });
document.addEventListener("keydown", e => { if (e.key === "Escape") closeMenu(true); });

// ---------- what the page knows ----------
const S = {movies: [], series: [], by: new Map(), strips: {}, audit: [], words: [], episodes: {}, order: {}, epShow: new Map(), sel: new Set(), picking: false, status: null, jobs: null,
  active: {shows: {}, items: {}}, sig: "", match: null, lib: null, down: false, loaded: false};
const MODE = {auto: "Fix subtitles", find: "Find only", sync: "Sync only", strip: "Export built-in subs", deep: "Deep sync", undo: "Undo last sync", convert: "Convert to SRT", another: "Find another", langs: "Languages"};
const lang = () => langName(S.status?.language || "en");

// ---------- languages ----------
const L3 = {ger: "de", fre: "fr", chi: "zh", dut: "nl", cze: "cs", gre: "el", rum: "ro", slo: "sk", per: "fa", may: "ms", ice: "is", alb: "sq", arm: "hy", baq: "eu", bur: "my", geo: "ka", mac: "mk", wel: "cy"};
const langNames = (() => { try { return new Intl.DisplayNames(["en"], {type: "language", fallback: "none"}); } catch (e) { return null; } })();
const langName = k => { if (!k) return "Not labelled"; try { return (langNames && langNames.of(L3[k] || k)) || k.toUpperCase(); } catch (e) { return k.toUpperCase(); } };
const langTag = k => k ? k.slice(0, 3).toUpperCase() : "?";
/// "EN ES" for something that can be heard in several languages, "" otherwise.
const tagsOf = l => { l = l.filter(Boolean); return l.length < 2 ? "" : l.length > 3 ? l.slice(0, 2).map(langTag).join(" ") + ` +${l.length - 2}` : l.map(langTag).join(" "); };
/// Which languages stay in these videos and which go, sound and subtitles. Nothing is picked beforehand.
async function languageBox(ids, what) {
  const d = $("#dlg"), del = {sound: new Set(), subtitles: new Set()}; let r = null, first = "", open = true, err = "", busy = false, before = null;
  ids = [...ids]; const list = l => l.map(langName).join(l.length === 2 ? " and " : ", "), hidden = hiddenNote(ids).trim();
  d.innerHTML = `<h2 class="di" id="dlgT">${esc(what ? `Languages in ${what}` : "Languages")}</h2><div id="lgB"></div>`;
  // how many of the videos a choice changes, and how many keep a sound because it's their only one
  const outcome = () => {
    let n = 0, only = 0;
    for (const g of r.alike) {
      const gone = g.sound.filter(l => del.sound.has(l)), all = gone.length > 0 && gone.length === g.sound.length;
      if (all) only += g.n;
      if (!all && (gone.length || g.also.some(l => del.sound.has(l))) || g.subtitles.some(l => del.subtitles.has(l)) || first && g.sound.includes(first) && g.sound[0] !== first) n += g.n;
    }
    return {n, only};
  };
  // "Spanish" when its sound and its subtitles both go, "Spanish sound and French subtitles" when they differ
  const goneText = () => {
    const a = [...del.sound], b = [...del.subtitles], few = l => l.length > 3 ? `${l.length} languages` : list(l), same = a.length === b.length && a.every(x => del.subtitles.has(x));
    return same || !r.subtitles.length ? few(a.length ? a : b) : [a.length && `${few(a)} sound`, b.length && `${few(b)} subtitles`].filter(Boolean).join(" and ");
  };
  const draw = () => {
    if (!r) return put($("#lgB"), `${err ? `<p class="bad" role="alert">${esc(err)}</p>` : "<p>Looking at the files…</p>"}<div class="foot"><button class="b" data-no>Cancel</button></div>`);
    const gone = [...new Set([...del.sound, ...del.subtitles])], left = r.sound.filter(x => !del.sound.has(x.lang)), foreign = r.sound.concat(r.subtitles).filter(y => y.lang && y.lang !== r.mine);
    if (first && !left.some(x => x.lang === first)) first = "";
    const o = outcome();
    const row = (kind, x) => {
      const on = del[kind].has(x.lang), sound = kind === "sound", several = r.sound.length > 1;
      const note = [`in ${r.videos === 1 ? "this video" : x.videos === r.videos ? `all ${num(r.videos)}` : `${num(x.videos)} of ${num(r.videos)}`}`, sound && x.first && several && (r.videos === 1 ? "plays first" : `plays first in ${num(x.first)}`),
        !x.lang && "the file doesn’t say which language it is", sound && on && several && (["ja", "ko", "zh", "th"].includes(x.lang) && "probably the original voices" || x.lang === r.mine && "this is your language"),
        !sound && x.lang === r.mine && "your language: “Export built-in subs” saves these as files first"].filter(Boolean).join(", ");
      const k = esc(`${kind}|${x.lang}`);
      return `<div class="li"><div class="tt"><strong>${esc(langName(x.lang))}</strong><small>${esc(note)}</small></div><div class="seg" role="group" aria-label="${esc(langName(x.lang))} ${kind}"><button data-keep="${k}" aria-pressed="${!on}">Keep</button><button data-drop="${k}" aria-pressed="${on}">Remove</button></div></div>`;
    };
    const none = r.sound.length > 0 && r.sound.every(x => del.sound.has(x.lang)), rows = kind => r[kind].map(x => row(kind, x)).join("");
    put($("#lgB"), (r.unread ? `<p class="hint">Still looking: ${plural(r.unread, "video")} to go.</p>` : "") + (!r.sound.length && !r.subtitles.length && !r.unread ? `<p>No languages found inside ${r.videos === 1 ? "this video" : "these videos"}.</p>` : "")
      + (before ? `<p class="hint">${before === r.videos ? r.videos === 1 ? "This video already waits" : "These videos already wait" : `${num(before)} of them already ${before === 1 ? "waits" : "wait"}`} in the queue for a change you picked earlier. It’s marked here, and what you pick now takes its place.</p>` : "")
      + (r.sound.length ? `<h3 class="lgh">Sound</h3>${rows("sound")}` : "") + (r.subtitles.length ? `<h3 class="lgh">Subtitles inside the file</h3>${rows("subtitles")}` : "")
      + (foreign.length > 1 ? `<p style="margin-top:12px"><button class="link" data-only>Mark everything but ${esc(langName(r.mine))} for removal</button></p>` : "")
      + (left.length > 1 ? `<label class="li" for="lgF"><span class="tt"><strong>Plays first</strong><small>For players that don’t choose by themselves</small></span><select id="lgF"><option value="">As it is now</option>${left.filter(x => x.lang).map(x => `<option value="${esc(x.lang)}" ${first === x.lang ? "selected" : ""}>${esc(langName(x.lang))}</option>`).join("")}</select></label>` : "")
      + `<p class="hint" style="margin-top:14px">${none ? `<span class="bad">One sound has to stay.</span>` : gone.length ? `What you remove is gone for good. Picture and the rest are copied untouched, and each new copy is checked before it replaces the old file.${o.only ? ` ${o.only === 1 ? "1 video keeps its sound: it has" : `${num(o.only)} videos keep their sound: they have`} nothing else to play.` : ""}` : first ? "Nothing is removed. Only which sound plays first changes." : "Nothing changes until you pick something."}${hidden && (gone.length || first) ? ` ${esc(hidden)}` : ""}</p>${err ? `<p class="bad" role="alert">${esc(err)}</p>` : ""}
      <div class="foot"><button class="b" data-no ${busy ? "disabled" : ""}>Cancel</button><button class="b ${gone.length ? "solid" : "main"}" data-yes ${busy || none || r.unread || !o.n ? "disabled" : ""}>${gone.length ? `Remove ${esc(goneText())}${r.videos > 1 ? ` from ${plural(o.n, "video")}` : ""}` : first ? `Play ${esc(langName(first))} first${r.videos > 1 ? ` in ${plural(o.n, "video")}` : ""}` : "Remove"}</button></div>`);
  };
  d.onclick = async e => {
    const b = e.target.closest("button"); if (!b) return; const x = b.dataset, [k, l] = (x.keep || x.drop || "").split("|");
    if (x.no !== undefined) return d.close(); if (!r || busy) return;
    if (x.keep) del[k].delete(l); else if (x.drop) del[k].add(l); else if (x.only !== undefined) for (const [kind, v] of [["sound", r.sound], ["subtitles", r.subtitles]]) v.forEach(y => y.lang && y.lang !== r.mine && del[kind].add(y.lang));
    else if (x.yes !== undefined) {
      const said = b.textContent; busy = true; err = ""; draw();
      try {
        // a track without a language is "und" in a file
        const l = v => [...v].map(y => y || "und"), q = await post("/api/jobs", {ids, mode: "langs", audio: l(del.sound), subtitles: l(del.subtitles), first}); if (open) d.close();
        const rest = q.busy ? `. ${num(q.busy)} ${q.busy === 1 ? "is" : "are"} waiting for something else, try again after that` : "";
        q.added ? toast(`${plural(q.added, "video")} in the queue: ${said}${rest}`, "See the queue", () => go("queue")) : toast(q.nothing ? "Nothing to do: none of these videos needs that change" : "Nothing added: something else is waiting for these videos already"); clearSel(); return pollJobs();
      } catch (z) { busy = false; err = z.message; }
    }
    draw();
  };
  d.onchange = e => { if (e.target.id === "lgF") { first = e.target.value; draw(); } };
  d.oncancel = e => { if (busy) e.preventDefault(); };
  d.onclose = () => { open = false; d.onclick = d.onchange = d.onclose = d.oncancel = null; };
  draw(); d.showModal();
  for (let bad = 0; open;) {
    try { const q = await api("/api/languages", {method: "POST", body: JSON.stringify({ids})}); if (before === null) { const w = q.waiting; before = w.videos; w.audio.forEach(l => del.sound.add(l === "und" ? "" : l)); w.subtitles.forEach(l => del.subtitles.add(l === "und" ? "" : l)); first = w.first || ""; } r = q; err = ""; bad = 0; } catch (z) { err = z.message; if (++bad > 5) { if (open) draw(); break; } }
    if (!open) return; draw(); if (r && !r.unread && !err) break; await new Promise(x => setTimeout(x, err ? 2500 : 300));
  }
}

// ---------- how a video stands, as one letter (web.rs says the same for the strips) ----------
const WORD = {o: "has subtitles", n: "has subtitles, timing not checked yet", p: "only a picture subtitle", w: "needs a look", f: "failed", m: "no subtitle", x: "can't be reached", r: "being worked on now"};
function letter(it) {
  if (S.active.items[it.id] === "running") return "r";
  if (!it.mapped || it.missing_on_disk || !it.has_file) return "x";
  const st = it.outcome && it.outcome.state;
  if (st === "look") return "w"; if (st === "failed") return "f";
  if (!it.subs.length) return it.pics.length ? "p" : "m";
  return !it.synced || it.synced.changed ? "n" : "o";
}
const count = (seasons, c) => (seasons || []).reduce((n, s) => { for (const x of s[1]) if (x === c) n++; return n; }, 0);

// ---------- actions ----------
const ACTIONS = [["Get a subtitle", [["find", "Find only", "Leaves the timing alone"], ["another", "Find another", "Swaps it for a different one"], ["convert", "Convert to SRT", "For TVs that can’t show .ass"]]],
  ["Fix the timing", [["sync", "Sync only", "Matches it to the voices"], ["deep", "Deep sync", "Slower, line by line"], ["undo", "Undo last sync", "Puts the old one back"]]],
  ["Clean up", [["langs", "Languages", "Choose which stay in the file"], ["ok", "Mark OK", "You checked it, stop asking"], ["strip", "Export built-in subs", "Saves them, then removes"], ["delete", "Delete subtitles", "Asks first, can’t be undone"]]]];
function actionMenu(btn, ids, what) {
  const m = openMenu(btn, ACTIONS.map(([h, list]) => `<div><h3>${h}</h3>${list.map(([k, t, d]) => `<button class="it" role="menuitem" data-run="${k}"><span${k === "delete" ? ' class="bad"' : ""}>${t}</span><small>${d}</small></button>`).join("")}</div>`).join("")
    + `<div style="grid-column:1/-1"><button class="it" role="menuitem" data-run="again">Do it all again<small>Finds, reads or syncs from scratch, also what is fine already</small></button></div>`, what || "Other actions");
  m.addEventListener("click", e => { const b = e.target.closest("[data-run]"); if (b) { closeMenu(); act(b.dataset.run, ids, what); } });
}
const STRIP = () => { const l = S.status?.language || "en"; return `${lang()} subtitles inside each video are saved as files next to it: the regular one as .${l}.srt, the hearing-impaired one as .${l}.sdh.srt. Files that are there already aren't replaced.\n\nBlu-ray subtitles are pictures. For those, Captionarr makes or finds a text subtitle that lines up; if it can't, the picture subtitle stays in the video.\n\nThen every subtitle track is taken out of the video. Picture and sound are copied untouched, and the new copy is checked before it replaces the original. Other languages, forced and commentary tracks are not kept.\n\nThe drive needs free space for one extra copy of each file while it works.`; };
/// How many videos a pick stands for (a show counts as its episodes).
const sizeOf = ids => ids.reduce((n, id) => n + (S.by.get(id)?.episodes ?? 1), 0);
async function act(kind, ids, what) {
  ids = [...ids]; if (!ids.length) return;
  const n = sizeOf(ids), of = n === 1 ? (what || "this video") : plural(n, "video"), hidden = hiddenNote(ids);
  if (kind === "fix") return fix(ids);
  if (kind === "langs") return languageBox(ids, what || plural(n, "video"));
  if (kind === "ok") return markOk(ids);
  if (kind === "delete") {
    if (!await sure(`Delete the subtitles of ${of}?`, `Every subtitle file next to ${n === 1 ? "it" : "them"} goes: all languages, backups too. Subtitles stored inside the video files stay.\n\nThis can't be undone.${hidden}`, "Delete", {danger: true})) return;
    const r = await post("/api/items/delete-subtitles", {ids});
    toast(r.files ? `Deleted ${plural(r.files, "file")} of ${plural(r.videos, "video")}${r.skipped ? `. ${r.skipped} skipped, they're in the queue` : ""}` : r.skipped ? `Nothing deleted: ${r.skipped} skipped, they're in the queue` : "There were no subtitle files to delete");
    clearSel(); return loadLibrary();
  }
  if (kind === "strip" && !await sure(`Export the built-in subtitles of ${of}?`, STRIP() + `\n\nThis changes the video files.` + hidden, "Export")) return;
  if (kind === "undo" && n > 1 && !await sure(`Undo the last sync of ${of}?`, `Each subtitle goes back to how it was before Captionarr last changed it. Where the earlier one wasn't kept, nothing changes and the queue says so.${hidden}`, "Undo")) return;
  if (kind === "another" && n > 1 && !await sure(`Find another subtitle for ${of}?`, `Each one is only replaced when a different one that fits turns up, and the old one is kept for Undo. Every try uses up downloads: some sites allow about 20 a day.${hidden}`, "Find others")) return;
  if (kind === "again" && n > 1 && !await sure(`Do ${of} again?`, `Everything is found, read or synced from scratch, also what is fine already.${hidden}`, "Do it again")) return;
  const mode = kind === "again" ? "auto" : kind, r = await post("/api/jobs", {ids, mode});
  r.added ? toast(`${plural(r.added, "video")} added to the queue: ${kind === "again" ? "all again" : MODE[mode]}`, "See the queue", () => go("queue")) : toast("Nothing added: it's in the queue already, or the folder can't be reached");
  clearSel(); pollJobs();
}
async function fix(ids) {
  const n = sizeOf(ids); if (n > 500 && !await sure(`Fix the subtitles of ${num(n)} videos?`, `What is fine already stays as it is. The rest is found, read or synced, one after the other, which can take days. You can pause or stop it on the Queue page.${hiddenNote(ids)}`, "Fix them")) return;
  const r = await post("/api/fix", {ids}), rest = [r.fine && `${num(r.fine)} fine already`, r.look && `${num(r.look)} for you to check`, r.waiting && `${num(r.waiting)} in the queue already`, r.away && `${num(r.away)} can't be reached`].filter(Boolean).join(", ");
  if (r.added) toast(`${plural(r.added, "video")} added to the queue${rest ? `. The rest: ${rest}` : ""}`, "See the queue", () => go("queue"));
  else if (r.look) toast(`Nothing to fix by itself: ${rest}`, "Check", () => go(ids.length === 1 ? "ask/" + ids[0] : "ask"));
  else toast(`Nothing to fix: ${rest || "no videos here"}`);
  clearSel(); pollJobs();
}
async function markOk(ids) {
  const eps = [];
  for (const id of ids) {
    if (!S.by.has(id)) { eps.push(id); continue; }
    if (!S.episodes[id]) await loadEpisodes(id);
    eps.push(...S.episodes[id].filter(e => letter(e) === "w").map(e => e.id));   // a whole show: only what is in doubt
  }
  const can = eps.filter(id => { const it = itemOf(id); return !it || it.subs.length; });
  if (!can.length) return toast(eps.length ? "There is no subtitle to mark" : "Nothing here needs a look");
  const back = []; let not = eps.length - can.length, why = "";
  for (const id of can) try { back.push((await post(`/api/items/${enc(id)}/right`, {shift_ms: 0})).undo); } catch (e) { not++; why = e.message; if (e.offline) break; }
  const rest = not ? `, ${num(not)} not (${why || "no subtitle"})` : "";
  if (!back.length) toast(why || "Nothing was marked"); else toast((back.length === 1 ? "Marked as OK" : `${num(back.length)} marked as OK`) + rest, "Undo", async () => { for (const t of back.reverse()) await post("/api/undo", {undo: t}); toast("Taken back"); loadLibrary(); });
  clearSel(); await loadLibrary();
}

// ---------- the pick: movies, episodes and whole shows, wherever they are ----------
function clearSel() { S.sel.clear(); S.picking = false; drawSel(); render(); }
function hiddenNote(ids) { const h = typeof libHidden === "function" ? libHidden(ids) : 0; return h ? `\n\n${num(h)} of them ${h === 1 ? "isn't" : "aren't"} on this page right now.` : ""; }
function drawSel() {
  const n = sizeOf([...S.sel]), on = n > 0 || S.picking, h = n ? libHidden([...S.sel]) : 0;
  document.body.classList.toggle("picking", on);
  put($("#selbar"), !on ? "" : `<div class="selbar" role="toolbar" aria-label="Picked videos"><strong>${n ? `${num(n)} picked` : "Pick some"}${h ? `<small>${num(h)} not shown</small>` : ""}</strong>
    <div class="split"><button class="b main" id="sFix" ${n ? "" : "disabled"}>Fix subtitles</button><button class="b main" id="sMore" aria-label="More actions" aria-haspopup="menu" ${n ? "" : "disabled"}>${ic("down", 20, 2.6)}</button></div>
    <button class="b" id="sNo">${n ? "Clear" : "Done"}</button></div>`);
  drawMini();
}
$("#selbar").addEventListener("click", e => {
  const b = e.target.closest("button"); if (!b) return;
  if (b.id === "sFix") fix([...S.sel]); else if (b.id === "sMore") actionMenu(b, [...S.sel], plural(sizeOf([...S.sel]), "video")); else clearSel();
});

// ---------- pages ----------
const PAGES = {}; let cur = null, args = [], byLink = false, ways = [];
const go = p => { byLink = true; const h = "#/" + p; location.hash === h ? route() : location.hash = h; };
const OLD = {"#queue": "#/queue", "#look": "#/list", "#tv": "#/"};
const same0 = (n, p) => cur && cur.name === n && (n === "ask" || cur.key === location.hash);
async function route() {
  if (OLD[location.hash]) return location.replace(OLD[location.hash]);
  const parts = location.hash.replace(/^#\/?/, "").split("/").map(decodeURIComponent), name = PAGES[parts[0]] ? parts[0] : "home";
  const key = location.hash || "#/";
  if (cur && cur.stay && !(name === cur.name) && !await cur.stay()) { history.replaceState(null, "", cur.key); return; }
  const same = cur && cur.name === name && (cur.keep ? cur.keep(parts.slice(1)) : false), back = !byLink && ways.at(-2) === key, fresh = byLink; byLink = false;
  if (cur) store2(cur.key);
  closeMenu(); if (!same0(name, parts)) $("#toast").classList.remove("on");
  for (const d of [$("#dlg"), $("#sheet")]) if (d.open) d.close();
  if (back) ways.pop(); else if (ways.at(-1) !== key) ways.push(key);
  if (!same) {
    if (cur && cur.leave) cur.leave();
    if (cur && S.sel.size && !(cur.name === "home" && name === "title") && !(cur.name === "title" && name === "home")) { S.sel.clear(); S.picking = false; }
  }
  args = parts.slice(1); cur = Object.assign(PAGES[name], {name, key});
  document.body.dataset.page = name;
  if (!same) { const p = $("#page"); p._h = null; p.className = "page"; p.innerHTML = cur.html ? cur.html() : ""; }
  drawTop(); drawSel();
  if (cur.enter) cur.enter(!same);
  render();
  if (!same) scrollTo(0, !fresh && scrolls.get(key) || 0);
}
const scrolls = new Map(), store2 = k => scrolls.set(k, scrollY);
addEventListener("hashchange", route);
addEventListener("pageshow", e => { if (e.persisted) { pollStatus(); pollJobs(); } });
document.addEventListener("click", e => { const a = e.target.closest("a[href^='#/']"); if (a) { byLink = true; if (a.getAttribute("href") === location.hash) { e.preventDefault(); scrollTo(0, 0); route(); } } });
function render() { if (cur && cur.render) cur.render(); }

// ---------- the bars ----------
const looks = () => S.audit.length;
function drawTop() {
  const c = S.jobs ? S.jobs.counts : {}, q = (c.running || 0) + (c.queued || 0), at = {home: 0, title: 0, ask: 1, list: 1, time: 1, queue: 2}[cur && cur.name], n = x => x ? `<span class="n">${num(x)}</span>` : "";
  const on = i => at === i ? 'aria-current="page"' : "", light = document.documentElement.dataset.theme === "light";
  const sw = lab => `<button class="theme" role="switch" aria-checked="${light}" aria-label="Light colors" data-theme-flip><span class="track">${ic("moon", 17)}${ic("sun", 17)}<span class="knob">${ic("moon", 16, 2.2)}${ic("sun", 16, 2.2)}</span></span>${lab ? `<span class="lab">${light ? "Light" : "Dark"}</span>` : ""}</button>`;
  const auth = S.status && S.status.auth && S.status.auth.enabled;
  put($("#top"), `<a class="brand di" href="#/" aria-label="Captionarr, home" style="text-decoration:none">${LOGO(38)}<span>Captionarr</span></a>
    <nav aria-label="Main"><a href="#/" ${on(0)}>Library</a><a href="#/ask" ${on(1)}>Needs you${n(looks())}</a><a href="#/queue" ${on(2)}>Queue${n(q)}</a></nav>
    <div class="tools"><a class="side" href="#/stats" ${cur && cur.name === "stats" ? 'aria-current="page"' : ""} aria-label="Stats">${ic("stats", 19)}<span>Stats</span></a><a class="side" href="#/settings" ${cur && cur.name === "settings" ? 'aria-current="page"' : ""} aria-label="Settings">${ic("gear", 19)}<span>Settings</span></a>${auth ? `<button class="side" data-signout aria-label="Sign out" title="Sign out">${ic("out", 19)}</button>` : ""}${sw(true)}</div>`);
  const t = (i, href, icon, name, c) => `<a href="${href}" ${on(i)}><span class="i">${ic(icon, 22, at === i ? 2.4 : 1.8)}${c ? `<span class="n">${num(c)}</span>` : ""}</span>${name}</a>`;
  put($("#tabs"), t(0, "#/", "lib", "Library") + t(1, "#/ask", "eye", "Needs you", looks()) + t(2, "#/queue", "queue", "Queue", q) + `<button data-more ${["stats", "settings"].includes(cur && cur.name) ? 'aria-current="page"' : ""}><span class="i">${ic("more", 22)}</span>More</button>`);
  $$("[data-switch]").forEach(x => put(x, sw(false)));
}
document.addEventListener("click", e => {
  if (e.target.closest("[data-theme-flip]")) {
    const d = document.documentElement, light = d.dataset.theme !== "light";
    light ? d.dataset.theme = "light" : delete d.dataset.theme; store.set("theme", light ? "light" : "dark");
    $('meta[name="theme-color"]').content = light ? "#eeebe7" : "#15100c"; drawTop(); render();
  } else if (e.target.closest("[data-signout]")) signOut();
  else if (e.target.closest("[data-more]")) {
    const auth = S.status && S.status.auth && S.status.auth.enabled;
    openMenu(e.target.closest("[data-more]"), `<div><button class="it" data-p="stats">Stats</button><button class="it" data-p="settings">Settings</button><button class="it" data-p="fresh">Reload the library<small>${esc(libLine())}</small></button>${auth ? `<button class="it" data-p="out">Sign out</button>` : ""}</div>`, "More", true)
      .addEventListener("click", x => { const p = x.target.closest("[data-p]"); if (!p) return; closeMenu(); p.dataset.p === "fresh" ? reloadLibrary() : p.dataset.p === "out" ? signOut() : go(p.dataset.p); });
  }
});
if (document.documentElement.dataset.theme === "light") $('meta[name="theme-color"]').content = "#eeebe7";
async function signOut() { if (await sure("Sign out of Captionarr?", "", "Sign out")) { await fetch("/logout", {method: "POST"}); location.href = "/login"; } }
const probing = () => { const p = S.status && S.status.probe; return p && p.running && p.total ? `Looking inside the files: ${num(p.done)} of ${num(p.total)}` : ""; };
const libLine = () => { if (probing()) return probing(); const l = S.status && S.status.library; return !l ? "" : l.status === "ready" ? `Last read ${l.updated}` : l.message || ""; };
async function reloadLibrary() { await post("/api/library/refresh"); toast("Reading the library from Jellyfin again…"); pollStatus(); }

// ---------- data ----------
let libBusy = false, libAgain = false, auditT, auditWait = 1500;
async function loadEpisodes(id) {
  const list = await api(`/api/series/${enc(id)}/episodes`);
  for (const e of list) { e.series = id; S.epShow.set(e.id, id); }
  S.episodes[id] = list; S.order[id] = list.map(e => e.id); return list;
}
async function loadLibrary() {
  if (libBusy) { libAgain = true; return; }
  libBusy = true;
  try {
    const [audit, words] = await Promise.all([api("/api/audit").catch(() => ({items: S.audit})), api("/api/words").catch(() => ({items: S.words}))]);
    // the history is still being gone through: look again in a moment
    if (audit.busy) { clearTimeout(auditT); auditT = setTimeout(() => loadLibrary().catch(() => {}), auditWait = Math.min(auditWait * 2, 60000)); } else auditWait = 1500;
    const [movies, series, strips] = await Promise.all([api("/api/movies"), api("/api/series"), api("/api/strips"), typeof loadMatch === "function" ? loadMatch() : null]);
    Object.assign(S, {movies, series, strips, audit: audit.items, words: words.items, by: new Map(series.map(s => [s.id, s])), loaded: true});
    const open = cur && cur.name === "title" ? args[0] : null;
    for (const id of Object.keys(S.episodes)) if (id !== open) delete S.episodes[id]; else if (S.by.has(id)) await loadEpisodes(id);
    for (const a of audit.items) if (a.series_id) S.epShow.set(a.item_id, a.series_id);
    const known = new Set(movies.map(m => m.id));
    for (const id of [...S.sel]) if (!known.has(id) && !S.by.has(id) && !S.epShow.has(id)) S.sel.delete(id);
    drawTop(); drawSel(); render();
  } finally {
    libBusy = false;
    if (libAgain) { libAgain = false; setTimeout(() => loadLibrary().catch(() => {}), 300); }
  }
}
const itemOf = id => S.movies.find(m => m.id === id) || (S.episodes[S.epShow.get(id)] || []).find(e => e.id === id);

let statusT;
async function pollStatus() {
  clearTimeout(statusT);
  try {
    const st = S.status = await api("/api/status");
    if (S.down) { S.down = false; S.sig = ""; pollJobs(); }
    const lib = st.library; let b = "";
    if (lib.status === "error" && !st.needs_key) b += `<div class="banner bad"><span>${esc(lib.message)}</span><a href="#/settings/jellyfin">Settings</a></div>`;
    if (st.auth && st.auth.half) b += `<div class="banner bad"><span>.env names a user but no password, so anyone on your network can use this page.</span><a href="#/settings/phone">Sign-in</a></div>`;
    const un = st.unmapped.reduce((a, [, n]) => a + n, 0);
    if (un && !S.hideUn) b += `<div class="banner"><span>${plural(un, "video")} ${un === 1 ? "is" : "are"} in folders Captionarr can't reach.</span><a href="#/settings/folders">Folders</a><button class="ib" data-hide="hideUn" aria-label="Hide">${ic("x", 18, 2.4)}</button></div>`;
    if (st.away && !S.hideAway) b += `<div class="banner"><span>${plural(st.away, "video")} ${st.away === 1 ? "isn't" : "aren't"} there right now. Is a drive off, or was a folder moved?</span><button class="ib" data-hide="hideAway" aria-label="Hide">${ic("x", 18, 2.4)}</button></div>`;
    if (st.setup && st.setup.downloading) b += `<div class="banner"><span>${esc(st.setup.downloading)}</span></div>`;
    else if (st.setup && !st.setup.ffmpeg) b += `<div class="banner bad"><span>ffmpeg isn't there yet. Captionarr downloads it by itself; check your internet connection if this stays.</span></div>`;
    if (!st.sources.length && !S.hideSrc) b += `<div class="banner"><span>No subtitle sites are switched on, so nothing can be downloaded.</span><a href="#/settings/sources">Sources</a><button class="ib" data-hide="hideSrc" aria-label="Hide">${ic("x", 18, 2.4)}</button></div>`;
    if (st.update && st.update.available && !S.hideUpd) b += `<div class="banner"><span>Captionarr ${esc(st.update.latest)} is out (you have ${esc(st.update.current)}).</span><button class="link" data-update>Update now</button><button class="ib" data-hide="hideUpd" aria-label="Hide">${ic("x", 18, 2.4)}</button></div>`;
    put($("#banners"), b);
    const ended = S.probing && !st.probe.running; S.probing = st.probe && st.probe.running;
    if (lib.read && lib.read !== S.lib) { await loadLibrary(); S.lib = lib.read; } else if (ended || S.probing && S.loaded && Date.now() - lastLoad > 45000) { lastLoad = Date.now(); loadLibrary().catch(() => {}); }   // what was found out so far, now and then
    drawTop(); if (!S.loaded) render();
  } catch (e) {
    if (e.offline) { S.down = true; put($("#banners"), `<div class="banner bad"><span>Can't reach Captionarr. It may be restarting, or the computer is off or asleep. Trying again by itself.</span></div>`); }
  }
  statusT = setTimeout(pollStatus, document.hidden ? 60000 : 5000);
}
$("#banners").addEventListener("click", async e => {
  const h = e.target.closest("[data-hide]"), u = e.target.closest("[data-update]");
  if (h) { S[h.dataset.hide] = true; h.parentElement.remove(); $("#banners")._h = null; }
  if (u) installUpdate(u, S.status.update);
});
async function installUpdate(b, u) {
  const said = b.textContent, was = S.status?.version;
  if (!await sure(`Install Captionarr ${String(u.latest).replace(/^v/i, "")}?`, "It is downloaded from GitHub and checked, then Captionarr restarts by itself. The queue is kept.", "Install")) return;
  b.disabled = true; b.textContent = "Updating…";
  try {
    const r = await post("/api/update"); toast(r.message || "Updating…");
    for (let i = 0; i < 40; i++) { await new Promise(x => setTimeout(x, 1500)); try { if ((await api("/api/status")).version !== was) break; } catch (x) {} }
    location.reload();
  } catch (x) { toast("Not updated: " + x.message); b.disabled = false; b.textContent = said; }
}

let jobsT, pollNo = 0, reloadT = 0, lastLoad = 0, doneCount = null;
const finished = c => (c.done || 0) + (c.failed || 0) + (c.later || 0) + (c.cancelled || 0);
async function pollJobs() {
  clearTimeout(jobsT);
  const no = ++pollNo; let busy = false;
  try {
    const open = cur && cur.name === "title" ? args[0] : "", r = await api("/api/jobs?" + new URLSearchParams({sig: S.sig, open}));
    if (no !== pollNo) return;   // a newer request is on its way
    const last = S.jobs, c = r.counts, changed = !!r.active, was = last && last.running, step = j => j ? [j.id, j.progress, j.stage].join() : "";
    busy = (c.running || 0) + (c.queued || 0) > 0;
    S.jobs = r; S.sig = r.sig; if (r.active) S.active = r.active;
    drawTop(); drawMini(); if (cur && cur.jobs) cur.jobs(r, changed);
    // the run just ended: say how it went, wherever you are
    if (last && !busy && (last.counts.running || 0) + (last.counts.queued || 0) > 0 && r.tally && r.tally.parts.length)
      toast(`Finished${r.tally.show ? ` ${r.tally.show}` : ""}: ${r.tally.parts.map(p => `${num(p.n)} ${p.text}`).join(", ")}`);
    const n = `${r.batch ? r.batch.done : 0}/${finished(c)}`;   // the list of finished jobs stops growing at some point
    if (doneCount !== null && n !== doneCount) { clearTimeout(reloadT); reloadT = setTimeout(() => { lastLoad = Date.now(); loadLibrary().catch(() => {}); }, Math.max(0, 4000 - (Date.now() - lastLoad))); }
    doneCount = n;
    if (changed || step(r.running) !== step(was)) { if (cur && cur.name !== "queue" && cur.live !== false) render(); }
    if (r.running) liveTick();
  } catch (e) {}
  clearTimeout(jobsT);
  jobsT = setTimeout(pollJobs, document.hidden ? 30000 : busy && !S.jobs?.paused ? 1200 : 4000);
}
document.addEventListener("visibilitychange", () => { if (!document.hidden) { pollStatus(); pollJobs(); } });

// ---------- the picture being read right now ----------
const LV = {after: 0, run: 0, buf: [], past: [], cur: null, until: 0, on: false, t: 0, busy: false, r: null};
async function liveTick() {
  if (LV.busy || document.hidden) return;
  LV.busy = true; clearTimeout(LV.t); let wait = 0;
  try {
    const r = LV.r = await api("/api/live?after=" + LV.after);
    if (r.run !== LV.run) Object.assign(LV, {run: r.run, buf: [], past: [], cur: null});
    LV.on = r.on; LV.after = r.on ? r.seq : LV.after;
    if (r.on) { wait = 700; LV.buf.push(...r.items); LV.buf = LV.buf.slice(-3); nextPicture(); }   // never far behind what is really being read
    else if (S.jobs && S.jobs.running) wait = 2500;
    if (cur && cur.live) cur.live(r);
  } catch (e) { wait = 4000; }
  LV.busy = false;
  if (wait) LV.t = setTimeout(liveTick, wait);
}
function nextPicture() {
  if (Date.now() < LV.until || !LV.buf.length) return;
  const it = LV.buf.shift(), img = new Image(), run = LV.run;
  LV.until = Date.now() + 5000; img.onerror = () => { LV.until = 0; };
  img.onload = () => {
    if (run !== LV.run) { LV.until = 0; return; }
    if (LV.cur) { LV.past.unshift(LV.cur); LV.past.length = Math.min(LV.past.length, 5); }
    let y = null, text = ""; for (const w of it.words) { text += (y === null ? "" : w.y - y > 22 ? "\n" : " ") + w.t; y = w.y; }
    LV.cur = {...it, src: img.src, text, img};
    drawMini(); if (cur && cur.picture) cur.picture(LV.cur);
    LV.until = Date.now() + 1500; setTimeout(nextPicture, 1520);
  };
  img.src = `/api/live/${LV.run}/${it.n}`;
}
/// What is going on, in a few words: {title, line, pic, progress}; null when nothing is.
function nowState() {
  const r = S.jobs; if (!r) return null;
  const c = r.counts, left = c.queued || 0, j = r.running, more = left ? `${num(left)} more in the queue` : "The last one";
  const h = !LV.on && j && j.heard && j.heard.total ? j.heard : null;
  if (h) return {job: shortName(j.title), title: `Listening to ${shortName(j.title)}`, line: more, progress: Math.max(1, h.at / h.total * 100), stage: `Listening, ${heardAt(h)}`};
  if (j) return {job: shortName(j.title), title: `${LV.on ? "Reading" : j.stage || "Working on"} ${shortName(j.title)}`, line: more, live: LV.on && LV.cur, progress: j.progress || 0, stage: j.stage || "Working"};
  if (!left) return null;
  if (r.paused) return {title: "The queue is paused", line: `${num(left)} waiting`, stage: "Paused", paused: true};
  if (r.hold && r.hold.drive) return {title: `Waiting for drive ${r.hold.drive}`, line: "It isn't there right now", stage: "Waiting"};
  if (r.hold && r.hold.watching && !r.hold.bypass) return {title: "Waiting: someone is watching", line: r.hold.watching.join(", "), stage: "Waiting"};
  return {title: "Starting…", line: `${num(left)} waiting`, stage: "Starting"};
}
const nowScreen = s => s.live ? `<img src="${s.live.src}" alt=""><hr><span class="said">${esc(s.live.text)}</span>` : `<span class="said">${esc(s.stage)}</span>${s.progress ? `<span class="pbar" style="width:100%"><i style="width:${Math.max(3, s.progress)}%"></i></span>` : ""}`;
function drawMini() {
  const m = $("#mini"), s = nowState(), on = s && cur && cur.name === "home" && !S.sel.size && !S.picking;
  m.hidden = !on; if (!on) return;
  put(m, `<button class="go" data-q><span class="scr screen">${nowScreen(s).replace("<hr>", "")}</span><span class="tx"><strong class="cut" style="display:block">${esc(s.job || s.title)}</strong><span class="mu">${esc(s.line)}</span></span></button><button class="ib" data-pp aria-label="${s.paused ? "Resume" : "Pause"} the queue">${ic(s.paused ? "play" : "pause", 22, 2.4)}</button>`);
}
$("#mini").addEventListener("click", async e => { if (e.target.closest("[data-pp]")) { await post(S.jobs.paused ? "/api/queue/resume" : "/api/queue/pause"); pollJobs(); } else go("queue"); });
// a poster that doesn't exist: the title set in type instead (error events don't bubble, so catch them on the way down)
document.addEventListener("error", e => {
  const t = e.target; if (t.tagName !== "IMG") return;
  if (t.dataset.t !== undefined) { const d = document.createElement("span"); d.className = t.dataset.small ? "noimg" : "t"; d.textContent = t.dataset.small ? "" : t.dataset.t; t.replaceWith(d); }
  else if (t.dataset.wide !== undefined) t.remove();
}, true);

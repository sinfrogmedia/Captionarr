"use strict";
// ---------- the questions: is this word right, is this timing right? Five at a time ----------
const R = {list: [], i: 0, said: "", undo: null, skipped: new Set(), state: "", of: "", one: false, back: ""};
const V = {el: null, shift: 0, spot: 0, t: null, clip: null, raf: 0, id: null, clips: new Map(), tried: false};

/// Every question there is: a video with unclear words, or one whose timing is in doubt.
function askable(of) {
  const w = new Set(S.words.map(x => x.item_id)), ok = a => !a.busy && (!of || a.item_id === of || a.series_id === of || (of === "movies" && !a.series));
  const words = S.audit.filter(a => w.has(a.item_id) && ok(a)).map(a => ({kind: "word", a})), time = S.audit.filter(a => !w.has(a.item_id) && a.has_sub && ok(a)).map(a => ({kind: "time", a}));
  const v = []; while (words.length || time.length) { if (words.length) v.push(words.shift()); if (time.length) v.push(time.shift()); }
  return v;
}
const placeOf = a => a.series ? `${a.series}, ${a.season ? `season ${a.season}, episode ${a.episode}` : `special ${a.episode}`}` : a.title;
async function gather(of, max) {
  const out = [], words = new Map();
  for (const q of askable(of)) {
    if (q.kind === "time") { if (!R.skipped.has(q.a.item_id)) out.push({kind: "time", id: q.a.item_id, where: placeOf(q.a), why: plainWhy(q.a.reason), can_undo: q.a.can_undo}); }
    else words.set(q.a.item_id, q.a);
  }
  const wq = [];
  for (const [id, a] of words) {
    if (wq.length >= max) break;
    try { const r = await api(`/api/items/${enc(id)}/words`); for (const x of r.items) if (!R.skipped.has(id + ":" + x.key)) wq.push({kind: "word", id, where: placeOf(a), ...strip(x)}); } catch (e) {}
  }
  // words and timing take turns, words first
  const v = []; while (v.length < max && (wq.length || out.length)) { if (wq.length) v.push(wq.shift()); if (out.length && v.length < max) v.push(out.shift()); }
  return v;
}
// position and italics codes stay out of sight and are put back when saving
function strip(x) {
  const m = /^(\{\\an\d\})?(<i>)?([\s\S]*?)(<\/i>)?$/.exec(x.text), plain = m && !!m[2] === !!m[4] && !/<\/?i>/.test(m[3]);
  const wrap = plain ? [(m[1] || "") + (m[2] || ""), m[4] || ""] : ["", ""], shown = plain ? m[3] : x.text, bare = t => t.slice(wrap[0].length, t.length - wrap[1].length);
  return {key: x.key, start: x.start, png: x.png, word: x.word.replace(/<\/?i>/g, ""), full: x.text, wrap, shown, typed: shown, maybe: (x.maybe || []).filter(t => t.startsWith(wrap[0]) && t.endsWith(wrap[1])).map(bare)};
}
async function begin(of, fresh) {
  R.state = "wait"; R.of = of || ""; R.one = false; R.i = 0; if (fresh) { R.said = ""; R.undo = null; } render();
  const one = of && !S.by.has(of) && of !== "movies", max = one ? 200 : 5;
  if (one) for (const k of [...R.skipped]) if (k.split(":")[0] === of) R.skipped.delete(k);   // asked for by name: all of it
  let list = await gather(of, max);
  if (!list.length && R.skipped.size) { R.skipped.clear(); list = await gather(of, max); }   // only skipped ones left: they come back
  R.list = list; R.one = !!one; R.state = list.length ? "ask" : "none"; if (cur.name === "ask") show5();
}
function show5() { V.id = null; stopVideo(); const p = $("#page"); p._h = null; render(); }
const Qn = () => R.list[R.i], leftOver = () => R.list.filter(q => !q.done).length;
/// On to the next one that isn't answered; the end when there is none.
function next(said, undo, skipped) {
  const q = Qn(); q.done = skipped ? "skip" : "yes"; q.undo = undo || null; R.said = said; R.undo = q;
  if (q.kind === "word" && !skipped && q.saved !== undefined) R.list.forEach(x => { if (!x.done && x.id === q.id && x.full === q.full && x.full) { x.full = q.saved; Object.assign(x, {shown: q.typed, typed: q.typed}); } });
  const n = R.list.length; let k = -1; for (let s = 1; s < n; s++) if (!R.list[(R.i + s) % n].done) { k = (R.i + s) % n; break; }
  if (k < 0) R.state = "done"; else R.i = k;
  show5(); if (!skipped) loadLibrary().catch(() => {});
}
async function takeBack() {
  const q = R.undo; if (!q) return;
  if (q.undo) await post("/api/undo", {undo: q.undo});
  if (q.kind === "word") { R.skipped.delete(q.id + ":" + q.key); q.typed = q.shown; } else R.skipped.delete(q.id);
  q.done = null; R.undo = null; R.said = ""; R.state = "ask"; R.i = R.list.indexOf(q); show5(); loadLibrary().catch(() => {});
}
const head = () => {
  const n = leftOver(), many = R.list.length;
  return `<div class="askhead"><a class="ib phoneonly" href="${esc(R.back || "#/")}" aria-label="Close">${ic("x", 22, 2.4)}</a><h1 class="di">${many === 1 ? "One question" : n === 1 ? "Last one" : `${num(n)} to go`}</h1>${many > 1 && many <= 12 ? `<span class="pips" aria-hidden="true">${R.list.map((q, i) => `<i class="${i === R.i ? "cur" : q.done ? "was" : ""}"></i>`).join("")}</span>` : ""}<span class="sp"></span>
    ${R.said ? `<span class="saidit">${ic("check", 18, 2.6)}<span>${esc(R.said)}</span></span>${R.undo ? `<button class="b sm" data-a="undo">${ic("undo", 17)}Undo</button>` : ""}` : ""}${looks() ? `<a class="link all" href="#/list">See all ${num(looks())}</a>` : ""}</div>`;
};
const undo2 = () => R.said ? `<div class="undo2"><span>${esc(R.said)}</span>${R.undo ? `<button class="link" data-a="undo">Undo</button>` : ""}</div>` : "";
function film() {
  if (R.list.length < 2 || R.list.length > 5) return "";
  return `<div class="film" style="grid-template-columns:repeat(${R.list.length},minmax(0,${R.list.length < 5 ? "280px" : "1fr"}))">${R.list.map((q, i) => `<button data-to="${i}" ${i === R.i ? 'aria-current="step"' : ""} ${q.done ? "disabled style='opacity:1'" : ""}><span class="f">${q.kind === "word" ? `<img src="data:image/png;base64,${q.png}" alt=""><span class="said">${esc(q.typed || "…")}</span>` : `${ic("play", 24, 2)}<span class="said">${esc(q.where)}</span>`}</span><span class="lb">${q.done ? ic("check", 16, 2.8) : ""}${i === R.i ? "This one" : q.done === "skip" ? "Skipped" : q.done ? "Answered" : "Next"}</span></button>`).join("")}</div>`;
}
function wordPage(q) {
  return `<div class="ask">${head()}<div class="stage screen"><div class="head"><strong>${esc(q.where)}</strong><span>${clock(q.start)}</span></div><div class="wpic"><img src="data:image/png;base64,${q.png}" alt="The subtitle as it is on the disc"></div><div class="foot">The picture on the disc</div></div>
    <label class="field screen"><span>${q.full ? `What was read. Not sure about <b>${esc(q.word)}</b>. ${isPhone() ? "Tap" : "Type"} to change it.` : "This couldn’t be read, so it was left out. Type what it says, or leave it out."}</span><textarea id="wt" rows="${Math.max(1, q.typed.split("\n").length)}" spellcheck="true" aria-label="The text as it should be">${esc(q.typed)}</textarea></label>
    <div class="maybe" id="wm"></div><div class="acts5" id="wa"></div>${undo2()}${film()}</div>`;
}
function wordButtons() {
  const q = Qn(); if (!q || q.kind !== "word") return; const t = q.typed.trim(), same = t === q.shown.trim(), one = same && q.maybe.length === 1 ? q.maybe[0] : null;
  put($("#wm"), same && q.maybe.length > 1 ? `<span class="mu">Did you mean</span>${q.maybe.map((m, i) => `<button class="b" data-maybe="${i}">${esc(m.replace(/\n/g, " "))}</button>`).join("")}` : "");
  $("#wm").hidden = !$("#wm").innerHTML;
  put($("#wa"), `<button class="b" data-a="skip">Skip</button>${one ? `<button class="b" data-a="keep">It’s right as read</button><button class="b main" data-a="use">Use “${esc(one.replace(/\n/g, " "))}”</button>` : same ? `<button class="b main" data-a="keep">${q.full ? "It’s right as read" : "Leave it out"}</button>` : `<button class="b" data-a="back">Put it back</button><button class="b main" data-a="save">${t ? "Save my fix" : "Take this line out"}</button>`}`);
}
async function saveWord(text) {
  const q = Qn(), t = text === null ? null : text.trim(), body = {key: q.key, text: t === null ? null : t ? q.wrap[0] + t + q.wrap[1] : ""};
  $$("#wa button").forEach(b => b.disabled = true);
  try {
    const r = await post(`/api/items/${enc(q.id)}/words`, body); if (t !== null) { q.saved = body.text; q.typed = t; }
    next(t === null ? (q.full ? "Kept as it was read" : "Left out") : t ? `Changed to “${t.replace(/\n/g, " ")}”` : "Line taken out", r.undo);
  } catch (e) { toast(e.message); $$("#wa button").forEach(b => b.disabled = false); }
}

// ---- timing ----
function timePage(q) {
  return `<div class="ask">${head()}<div class="stage screen"><div class="head" id="vh"><span><strong>${esc(q.where)}</strong>${q.why ? `<br>${esc(q.why)}` : ""}</span><span id="vat"></span></div><div class="vid" id="vid"><div class="msg">Getting a few seconds of the video…</div></div></div>
    <div class="scope screen" id="scope" aria-hidden="true"><div class="bars" id="bars"></div><canvas id="wave"></canvas><div class="head1" id="head1" style="left:0"></div></div>
    <div class="snd" id="snd" hidden></div><div class="acts5 time"><div class="nudge" role="group" aria-label="Move the subtitle"><button class="b" data-n="-100" aria-label="Subtitle 0.1 seconds earlier">−0.1 s</button><span id="vm" aria-live="polite">As it is</span><button class="b" data-n="100" aria-label="Subtitle 0.1 seconds later">+0.1 s</button></div>
      <button class="b" data-a="play" id="vp" aria-label="Play or pause">${ic("play", 18)}<span>Play again</span></button><button class="b" data-a="spot" id="vs">Another spot</button><span class="sp"></span>${R.state === "time" ? "" : `<button class="b" data-a="skip">Skip</button>`}<button class="b" data-a="off" aria-haspopup="menu" aria-expanded="false">It’s off</button><button class="b main" data-a="right">Looks right</button></div>${undo2()}${film()}</div>`;
}
/// A clip, asked for once: the next question's is asked for while this one is on show.
function clipOf(id, at, track) {
  const k = id + "@" + at + "@" + track; if (!V.clips.has(k)) { const p = api(`/api/items/${enc(id)}/clip/${at}?audio=${track}`); p.catch(() => V.clips.delete(k)); V.clips.set(k, p); if (V.clips.size > 24) V.clips.delete(V.clips.keys().next().value); }
  return V.clips.get(k);
}
function stopVideo() { cancelAnimationFrame(V.raf); if (V.el) { V.el.pause(); V.el.removeAttribute("src"); V.el.load(); V.el = null; } V.clip = null; }
/// The sound to play: the language chosen last, when the video has it; else what the server picked (yours).
const trackOf = t => { const want = store.get("sound", ""), hit = want && t.sound.find(x => !x.extra && x.lang === want); return hit ? hit.n : t.play; };
function soundBar() {
  const b = $("#snd"), t = V.t; if (!b || !t) return; const now = t.sound.find(x => x.n === V.track) || t.sound[0]; if (!now) return put(b, "");
  const same = x => t.sound.filter(y => y.lang === x.lang).length > 1, name = x => langName(x.lang) + (x.extra ? " (commentary)" : same(x) ? `, track ${x.n + 1}` : "");
  const mine = S.status?.language || "en", dub = t.dub_of && now.lang === mine ? `The lines follow the ${langName(t.dub_of)} original, so in this dub they can start a little early or late.` : now.lang && now.lang !== mine && !t.sound.some(x => x.lang === mine) ? `This video has no ${langName(mine)} sound.` : "";
  put(b, (t.sound.length > 1 ? `<label for="sndS">Sound</label><select id="sndS">${t.sound.map(x => `<option value="${x.n}" ${x === now ? "selected" : ""}>${esc(name(x))}</option>`).join("")}</select>` : "") + (dub ? `<span class="hint">${esc(dub)}</span>` : "")); b.hidden = !b.innerHTML;
}
async function loadTiming(q) {
  if (V.id !== q.id) { Object.assign(V, {id: q.id, shift: q.shift || 0, spot: 0, t: null}); }
  stopVideo(); moved();
  try {
    if (!V.t) { const t = await api(`/api/items/${enc(q.id)}/timing`); if (V.id !== q.id) return; V.t = t; V.track = trackOf(t); }
    soundBar();
    const s = V.t.spots[V.spot], vs = $("#vs"); if (!vs) return;
    vs.hidden = V.t.spots.length < 2; $("#vat").textContent = clock(s.at); drawBars();
    put($("#vid"), `<div class="msg">Getting a few seconds of the video…</div>`);
    const track = V.track, c = await clipOf(q.id, s.at, track); if (V.id !== q.id || !$("#vid") || V.t.spots[V.spot] !== s || V.track !== track) return;
    V.clip = c; const v = document.createElement("video"); v.playsInline = true; v.preload = "auto"; v.src = c.video; v.muted = V.mute || false;
    const box = $("#vid"); box._h = null; box.innerHTML = `<span class="sub" id="vsub"></span><button class="big" id="vbig" data-a="play" aria-label="Play">${ic("play", 40, 2)}</button>`; box.prepend(v); V.el = v;
    v.onplay = v.onpause = v.onended = () => { const on = !v.paused && !v.ended; $("#vbig") && ($("#vbig").hidden = on); const b = $("#vp"); if (b) b.innerHTML = on ? ic("pause", 18, 2.4) + "<span>Pause</span>" : ic("play", 18) + `<span>${v.currentTime > .2 ? "Play again" : "Play"}</span>`; };
    v.onerror = () => { box.innerHTML = `<div class="msg">This clip can’t be played here. You can still move the subtitle by the sound wave, or skip.</div>`; };
    v.onclick = playPause; drawWave(); tick(); v.play().catch(() => v.onpause());
    // get the next ones ready
    const t2 = V.t.spots[(V.spot + 1) % V.t.spots.length]; if (t2 !== s) clipOf(q.id, t2.at, track);
    const n = R.state === "ask" && R.list.find((x, i) => i > R.i && !x.done && x.kind === "time"); if (n) api(`/api/items/${enc(n.id)}/timing`).then(t => clipOf(n.id, t.spots[0].at, trackOf(t))).catch(() => {});
  } catch (e) { const b = $("#vid"); if (b && V.id === q.id) { b._h = null; b.innerHTML = `<div class="msg">${esc(e.message)}</div>`; } }
}
const LENGTH = () => V.t ? V.t.spots[V.spot].len : 13000;
function drawBars() {
  const b = $("#bars"); if (!b || !V.t) return; const s = V.t.spots[V.spot], w = 100 / s.len, now = V.el ? V.el.currentTime * 1000 : -1;
  put(b, s.cues.map((c, i) => { const l = (c.s + V.shift) * w, wd = (c.e - c.s) * w; return l > 100 || l + wd < 0 ? "" : `${V.shift ? `<i style="left:${c.s * w}%;width:${wd}%"></i>` : ""}`; }).join("") + s.cues.map(c => { const l = (c.s + V.shift) * w, wd = (c.e - c.s) * w; return l > 100 || l + wd < 0 ? "" : `<span class="${now >= c.s + V.shift && now < c.e + V.shift ? "cur" : ""}" style="left:${l}%;width:${wd}%">${esc(c.t.replace(/\n/g, " "))}</span>`; }).join(""));
}
function drawWave() {
  const c = $("#wave"); if (!c || !V.clip || !V.t) return; const r = c.getBoundingClientRect(), d = devicePixelRatio || 1; c.width = r.width * d; c.height = r.height * d;
  const g = c.getContext("2d"), v = V.clip.wave, len = LENGTH(), n = Math.floor(r.width / 7), cues = V.t.spots[V.spot].cues; g.scale(d, d);
  for (let i = 0; i < n; i++) {
    const a = i / n * len, b = (i + 1) / n * len, from = Math.floor(a / V.clip.step), to = Math.max(from + 1, Math.floor(b / V.clip.step)); let top = 0; for (let k = from; k < to && k < v.length; k++) top = Math.max(top, v[k]);
    const h = Math.max(3, top / 100 * r.height), mid = (a + b) / 2, on = cues.some(x => mid >= x.s + V.shift && mid < x.e + V.shift);
    g.fillStyle = on ? "#f5ecdd" : "#8d7d6e"; g.beginPath(); g.roundRect(i * 7 + 1.5, (r.height - h) / 2, 4, h, 2); g.fill();
  }
}
function tick() {
  cancelAnimationFrame(V.raf); if (!V.el || !V.t || !$("#head1")) return;
  const ms = V.el.currentTime * 1000, on = V.t.spots[V.spot].cues.filter(c => ms >= c.s + V.shift && ms < c.e + V.shift).map(c => c.t).slice(0, 2);
  $("#head1").style.left = Math.min(100, ms / LENGTH() * 100) + "%"; put($("#vsub"), esc(on.join("\n"))); drawBars();
  V.raf = requestAnimationFrame(tick);
}
function playPause() { const v = V.el; if (!v) return; if (!v.paused && !v.ended) return v.pause(); if (v.ended || v.currentTime > LENGTH() / 1000 - .3) v.currentTime = 0; v.play().catch(() => {}); }
function moved() {
  const m = $("#vm"), s = V.shift; if (m) m.textContent = !s ? "As it is" : `${(Math.abs(s) / 1000).toFixed(1)} s ${s > 0 ? "later" : "earlier"}`;
  const q = R.state === "time" ? R.solo : Qn(); if (q) q.shift = s; drawBars(); drawWave();
}
function nudge(ms) { V.shift = Math.max(-600000, Math.min(600000, V.shift + ms)); moved(); }
async function timeRight(btn) {
  const q = R.state === "time" ? R.solo : Qn(), s = V.shift; btn.disabled = true;
  try {
    const r = await post(`/api/items/${enc(q.id)}/right`, {shift_ms: s}), said = s ? `Moved ${(Math.abs(s) / 1000).toFixed(1)} s ${s > 0 ? "later" : "earlier"} and marked as right` : "Marked as right";
    if (R.state === "time") { soloDone(said, r.undo); } else next(said, r.undo);
  } catch (e) { toast(e.message); btn.disabled = false; }
}
function soloDone(said, undo) {
  // shown once the other page is there: changing pages clears what was said before
  const say = () => toast(said, undo ? "Undo" : "", async () => { await post("/api/undo", {undo}); toast("Taken back"); loadLibrary(); });
  stopVideo(); loadLibrary().catch(() => {}); addEventListener("hashchange", () => setTimeout(say, 60), {once: true});
  ways.length > 1 ? history.back() : go("");
}
async function instead(mode) {
  const q = R.state === "time" ? R.solo : Qn();
  if (mode === "undo") { await post("/api/jobs", {ids: [q.id], mode}); pollJobs(); const t = "The last sync will be undone"; return R.state === "time" ? soloDone(t) : next(t); }
  const r = await post(`/api/items/${enc(q.id)}/instead`, {mode}); pollJobs();
  const t = mode === "deep" ? "Deep sync added to the queue" : "Looking for another one, in the queue"; R.state === "time" ? soloDone(t, r.undo) : next(t, r.undo);
}
function skip() { const q = Qn(); R.skipped.add(q.kind === "word" ? q.id + ":" + q.key : q.id); next("Skipped. It comes back later", null, true); }

PAGES.ask = {
  live: false,
  html: () => "",
  keep: () => false,
  enter() { R.back = args[0] ? (S.epShow.has(args[0]) ? `#/title/${enc(S.epShow.get(args[0]))}/${enc(args[0])}` : S.by.has(args[0]) ? `#/title/${enc(args[0])}` : "#/list") : "#/"; if (S.loaded) begin(args[0], true); else R.state = "load"; },
  leave() { stopVideo(); V.id = null; },
  render() {
    if (R.state === "load" && S.loaded) return void begin(args[0], true);
    const p = $("#page"), q = Qn();
    if (R.state === "load" || R.state === "wait") return void put(p, `<div class="empty" style="padding-top:20vh">One moment…</div>`);
    if (R.state === "ask") {
      if (p._q !== q || !$(".ask", p)) { p._q = q; p._h = null; put(p, q.kind === "word" ? wordPage(q) : timePage(q)); if (q.kind === "word") { wordButtons(); const t = $("#wt"); if (!isPhone()) { t.focus({preventScroll: true}); t.setSelectionRange(t.value.length, t.value.length); } fit(t); } else loadTiming(q); }
      return;
    }
    p._q = null; const more = askable().length, yes = R.list.filter(x => x.done === "yes").length, skips = R.list.filter(x => x.done === "skip").length, n = looks();
    const line = R.state === "none" ? (n ? "The rest can only be looked at in the list." : "Nothing needs you.") : skips && !yes ? `You skipped ${skips === 1 ? "it" : `all ${skips}`}. ${skips === 1 ? "It comes" : "They come"} back later.` : `${yes === 1 ? "That was one." : `That was ${yes}.`} ${n ? `The other ${num(n)} can wait.` : "Nothing else needs you."}`;
    const nx = Math.min(5, more);
    put(p, `<div class="done"><h1 class="sub">${n && R.state !== "none" ? "All done for now." : "All done."}</h1><p class="sub">${esc(line)}</p><div class="go">${nx && R.state === "done" ? `<button class="b main big" data-a="more">${nx} more</button>` : n ? `<a class="b main big" href="#/list" style="text-decoration:none">See the list</a>` : ""}${R.undo ? `<button class="b dark big" data-a="undo">${ic("undo", 18)}Undo the last one</button>` : ""}<a class="b dark big" href="${esc(R.back.includes("title") ? R.back : "#/")}" style="text-decoration:none">Back to ${R.back.includes("title") ? "its page" : "the library"}</a></div></div>`);
  },
};
PAGES.time = {
  live: false, html: () => "", enter() { R.state = "time"; R.solo = null; R.said = ""; R.list = []; this.go(); }, leave() { stopVideo(); V.id = null; R.state = ""; }, render() { if (!R.solo) this.go(); },
  async go() {
    if (!S.loaded || R.solo) return; const id = args[0]; let it = itemOf(id), a = S.audit.find(x => x.item_id === id);
    const ep = it && S.epShow.has(id) && S.by.get(S.epShow.get(id));
    R.solo = {kind: "time", id, where: a ? placeOf(a) : ep ? `${ep.title}, season ${it.season}, episode ${it.episode}` : it ? it.title : "", why: a ? plainWhy(a.reason) : ""}; R.back = ep ? `#/title/${enc(ep.id)}/${enc(id)}` : `#/title/${enc(id)}`;
    if (!R.solo.where) api(`/api/items/${enc(id)}/timing`).then(t => { R.solo.where = longName(t.title); const s = $("#vh strong"); if (s) s.textContent = R.solo.where; }).catch(() => {});
    const p = $("#page"); p._h = null; put(p, timePage(R.solo)); const h = $(".askhead h1"); h.textContent = "Check the timing"; loadTiming(R.solo);
  },
};
$("#page").addEventListener("change", e => {
  if (e.target.id !== "sndS" || !V.t) return; V.track = +e.target.value; const x = V.t.sound.find(y => y.n === V.track); if (x && !x.extra && x.lang) store.set("sound", x.lang);   // the next videos start with it too
  loadTiming(R.state === "time" ? R.solo : Qn());
});
function fit(t) { t.style.height = "auto"; t.style.height = t.scrollHeight + "px"; }
$("#page").addEventListener("input", e => { if (e.target.id === "wt") { Qn().typed = e.target.value; fit(e.target); wordButtons(); } });
$("#page").addEventListener("click", async e => {
  if (!cur || !["ask", "time"].includes(cur.name)) return; const b = e.target.closest("button"); if (!b) return; const d = b.dataset, q = Qn();
  if (d.n) return nudge(+d.n); if (d.to) { R.i = +d.to; return show5(); } if (d.maybe) { q.typed = q.maybe[+d.maybe]; $("#wt").value = q.typed; fit($("#wt")); return wordButtons(); }
  if (d.a === "undo") return takeBack(); if (d.a === "skip") return skip(); if (d.a === "keep") return saveWord(null); if (d.a === "use") return saveWord(q.maybe[0]); if (d.a === "save") return saveWord(q.typed);
  if (d.a === "back") { q.typed = q.shown; $("#wt").value = q.shown; fit($("#wt")); return wordButtons(); }
  if (d.a === "more") return begin("", false); if (d.a === "play") return playPause(); if (d.a === "right") return timeRight(b);
  if (d.a === "spot" && V.t) { V.spot = (V.spot + 1) % V.t.spots.length; return loadTiming(R.state === "time" ? R.solo : q); }
  if (d.a === "off") openMenu(b, `<div><button class="it" data-i="deep">Deep sync<small>Matches every line to the voices, a few minutes</small></button><button class="it" data-i="another">Find another<small>Swaps it for a different one, if one fits</small></button>${(R.solo || q || {}).can_undo || S.audit.find(x => x.item_id === (R.state === "time" ? R.solo : q).id)?.can_undo ? `<button class="it" data-i="undo">Undo last sync<small>Puts the old timing back</small></button>` : ""}</div>`, "It’s off", true)
    .addEventListener("click", x => { const y = x.target.closest("[data-i]"); if (y) { closeMenu(); instead(y.dataset.i); } });
});
// moving the subtitle by hand: drag a line, or press anywhere else in the wave to listen from there
let pull = null;
$("#page").addEventListener("pointerdown", e => { const s = e.target.closest("#scope"); if (!s || !V.t || e.button) return; pull = {x: e.clientX, from: V.shift, w: s.clientWidth, on: false}; s.setPointerCapture(e.pointerId); });
$("#page").addEventListener("pointermove", e => { if (!pull) return; const dx = e.clientX - pull.x; if (!pull.on && Math.abs(dx) < 6) return; pull.on = true; const v = pull.from + Math.round(dx / pull.w * LENGTH() / 50) * 50; if (v !== V.shift) { V.shift = v; moved(); } });
addEventListener("pointerup", e => { if (!pull) return; const p = pull; pull = null; if (p.on) { V.shift = Math.round(V.shift / 100) * 100; return moved(); } const s = $("#scope"); if (V.el && s) { V.el.currentTime = Math.max(0, (e.clientX - s.getBoundingClientRect().left) / p.w * LENGTH() / 1000); V.el.play().catch(() => {}); } });
addEventListener("pointercancel", () => { pull = null; });
document.addEventListener("keydown", e => {
  if (!cur || !["ask", "time"].includes(cur.name) || $("#dlg").open || $("#over").firstChild) return; const word = e.target.id === "wt";
  if (word && e.key === "Enter" && !e.shiftKey) { e.preventDefault(); const b = $("#wa .main"); if (b) b.click(); return; }
  if (word || e.target.matches("input,select,textarea") || !$("#scope")) return;
  if (e.key === "ArrowLeft" || e.key === "ArrowRight") { e.preventDefault(); nudge(e.key === "ArrowLeft" ? -100 : 100); } else if (e.key === " " && !e.target.matches("button,a")) { e.preventDefault(); playPause(); }
});
addEventListener("resize", () => { if ($("#wave")) drawWave(); });

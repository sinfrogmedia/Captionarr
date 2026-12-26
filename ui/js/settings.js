"use strict";
// ---------- stats ----------
const pct = (a, b) => b ? Math.round(100 * a / b) : 0;
let statsT = 0;
PAGES.stats = {
  live: false,
  html: () => `<div class="phonebar"><a class="ib" href="#/" aria-label="Back to the library">${ic("left", 24, 2.4)}</a><h1 class="di">Stats</h1></div><div class="plain" id="stats"><div class="empty">One moment…</div></div>`,
  enter() { const go = async () => { clearTimeout(statsT); if (!cur || cur.name !== "stats") return; try { this.draw(await api("/api/stats")); } catch (e) { put($("#stats"), `<div class="empty">${esc(e.message)}</div>`); } statsT = setTimeout(go, 6000); }; go(); },
  draw(s) {
    if (!$("#stats")) return; const t = s.today, T = s.total, tile = (v, l, sm = "") => `<div class="tile"><b>${v}</b><span>${l}</span>${sm ? `<small>${sm}</small>` : ""}</div>`, avg = (a, n, u) => n ? `${(a / n).toFixed(u === "s" ? 1 : 0)}${u === "s" ? " s" : "%"}` : "–";
    const max = Math.max(1, ...s.history.map(h => h.downloaded + h.synced + h.failed)), src = Object.entries(T.by_source).sort((a, b) => b[1] - a[1]), top = Math.max(1, ...src.map(x => x[1]));
    const bar = h => { const n = h.downloaded + h.synced + h.failed, seg = (v, c) => v ? `<i class="${c}" style="display:block;height:${100 * v / n}%"></i>` : ""; return `<div class="col" title="${h.day}: ${h.downloaded} downloaded, ${h.synced} synced, ${h.failed} failed"><div class="stack" style="height:${Math.max(2, 82 * n / max)}%">${seg(h.synced, "s1")}${seg(h.downloaded, "s2")}${seg(h.failed, "s3")}</div>${new Date(h.day + "T12:00:00").toLocaleDateString("en-US", {weekday: "narrow"})}</div>`; };
    const cov = (l, c) => `<div class="meter"><span>${l}</span><span class="m"><i style="width:${pct(c.with_subs, c.mapped)}%"></i></span><span class="mu">${num(c.with_subs)} of ${num(c.mapped)}</span></div>`;
    const quota = Object.entries(s.quotas || {}).map(([n, v]) => `<div class="meter" style="grid-template-columns:150px 1fr"><span>${esc(n)}</span><span>${v.exhausted ? "None left" : v.remaining != null ? `${num(v.remaining)} left` : "Unknown"}<span class="mu">${v.reset ? `, new ones ${new Date(v.reset).toLocaleString("en-US", {weekday: "short", hour: "numeric", minute: "2-digit"})}` : ""}</span></span></div>`).join("");
    put($("#stats"), `<h2 class="di">Today</h2><div class="tiles">${tile(num(t.synced), "synced")}${tile(num(t.downloaded), "downloaded")}${tile(num(t.failed), "failed")}${tile(num(t.not_found), "nothing found")}</div>
      <h2 class="di">Last 14 days</h2><div class="hist">${s.history.map(bar).join("")}</div><div class="key"><span><i class="s1"></i>Synced</span><span><i class="s2"></i>Downloaded</span><span><i class="s3"></i>Failed</span></div>
      <h2 class="di">Your library</h2>${cov("Movies", s.library.movies)}${cov("Episodes", s.library.episodes)}<p class="hint">Videos in folders Captionarr can reach, with a subtitle next to them.</p>
      <h2 class="di">Since ${esc(s.since)}</h2><div class="tiles">${tile(num(T.synced), "synced", T.shift_n ? `moved ${avg(T.shift_abs, T.shift_n, "s")} on average` : "")}${tile(num(T.downloaded), "downloaded")}${tile(num(T.failed + T.not_found), "failed", `${num(T.not_found)} had no subtitle anywhere`)}${tile(took(T.sync_seconds) || "0 s", "of syncing", T.synced ? `about ${Math.round(T.sync_seconds / T.synced)} s each` : "")}</div>
      <h2 class="di">How well the timing fits</h2><div class="tiles">${tile(avg(T.match_after, T.match_n), "of the time a line is up, someone speaks", `was ${avg(T.match_before, T.match_n)} before syncing`)}${tile(avg(t.match_after, t.match_n), "today", t.match_n ? `was ${avg(t.match_before, t.match_n)}` : "no syncs yet")}${tile(num(T.low_match), "with a low match", "below 50%, worth a look")}</div><p class="hint">With music, laughter and lines that stay up a little, a good sync is usually 60 to 75%. Against a subtitle inside the video it is 90% or more.</p>
      <h2 class="di">Where downloads came from</h2>${src.map(([n, v]) => `<div class="meter"><span>${esc(n)}</span><span class="m"><i style="width:${100 * v / top}%"></i></span><span class="mu">${num(v)}${t.by_source[n] ? `, ${num(t.by_source[n])} today` : ""}</span></div>`).join("") || `<p class="mu">Nothing downloaded yet.</p>`}${quota ? `<h2 class="di">Daily limits</h2>${quota}` : ""}`);
  },
};

// ---------- settings ----------
const LANGS = [["en", "English"], ["es", "Spanish"], ["fr", "French"], ["de", "German"], ["it", "Italian"], ["pt", "Portuguese"], ["nl", "Dutch"], ["sv", "Swedish"], ["no", "Norwegian"], ["da", "Danish"], ["fi", "Finnish"], ["pl", "Polish"], ["ru", "Russian"], ["ja", "Japanese"], ["ko", "Korean"], ["zh", "Chinese"], ["ar", "Arabic"], ["tr", "Turkish"], ["pt-br", "Portuguese (Brazil)"], ["zh-tw", "Chinese (Taiwan)"], ["bg", "Bulgarian"], ["ca", "Catalan"], ["cs", "Czech"], ["el", "Greek"], ["et", "Estonian"], ["fa", "Persian"], ["he", "Hebrew"], ["hi", "Hindi"], ["hr", "Croatian"], ["hu", "Hungarian"], ["id", "Indonesian"], ["is", "Icelandic"], ["lt", "Lithuanian"], ["lv", "Latvian"], ["ms", "Malay"], ["ro", "Romanian"], ["sk", "Slovak"], ["sl", "Slovenian"], ["sr", "Serbian"], ["th", "Thai"], ["uk", "Ukrainian"], ["vi", "Vietnamese"]].sort((a, b) => (b[0] === "en") - (a[0] === "en") || a[1].localeCompare(b[1]));
const SECRETS = ["jellyfin_api_key", "opensubtitles_api_key", "opensubtitles_password", "subdl_api_key", "wyzie_api_key", "subsource_api_key"];
const text = (k, label, hint, o = {}) => ({k, label, hint, type: "text", ...o}), secret = (k, label, hint) => ({k, label, hint, type: "secret"}), sw = (k, label, hint) => ({k, label, hint, type: "sw"}), pickOne = (k, label, list, hint) => ({k, label, list, hint, type: "select"});
const SITE = (id, name, about, fields = []) => ({site: id, k: "use_" + id, name, about, fields});
const SECTIONS = [
  ["phone", "Phone", []],
  ["jellyfin", "Jellyfin", [text("jellyfin_url", "Server address", "", {ph: "http://192.168.1.20:8096"}), secret("jellyfin_api_key", "API key", "In Jellyfin: Dashboard, API Keys."), {html: `<button class="b" data-a="test">Test the connection</button> <span id="testRes" class="hint" role="status"></span>`},
    sw("refresh_jellyfin", "Tell Jellyfin about new subtitles", "It reads the video again, so the subtitle shows up right away."), sw("pause_while_playing", "Wait while someone is watching", "The queue holds while something plays in Jellyfin, and carries on afterwards.")]],
  ["subtitles", "Subtitles", [pickOne("language", "Language", LANGS), sw("new_videos", "Take care of new episodes and movies", "When something new turns up in Jellyfin, it gets a subtitle and its timing is checked. If no subtitle is out yet, Captionarr looks again over the next week. What you have now is left alone."), sw("skip_hearing_impaired", "Without sound notes", "Prefer subtitles without [door creaks] and the like."), sw("ass_to_srt", "Turn .ass into .srt", "Many TVs can't show .ass. The original is kept for Undo."),
    sw("ocr_pictures", "Read Blu-ray subtitles", "Those are pictures; Captionarr turns English ones into text. Words it isn't sure of are kept for you to check."), sw("auto_queue_pictures", "Look for videos with only a picture subtitle", "They are put in the queue on hold, ready to start. Checked every 10 minutes."),
    sw("extract_builtin", "Save built-in subtitles before removing them", "As .en.srt, and .en.sdh.srt for the hearing-impaired, if those aren't there yet.")]],
  ["timing", "Timing", [text("max_offset_seconds", "Move a subtitle by at most (seconds)", "Raise it for videos with long ads or intros before the episode. 180 is 3 minutes.", {num: true}), sw("deep_sync", "Deep sync when in doubt", "When the quick sync isn't sure, every line is timed by what is said. Free, on this computer, a few minutes per episode."),
    pickOne("whisper_model", "Speech model for Deep sync", [["tiny.en", "Fastest (75 MB)"], ["base.en", "Balanced (145 MB), recommended"], ["small.en", "Most accurate (485 MB), about 3 times slower"]], "Downloaded once, the first time it's needed."), sw("whisper_gpu", "Use the graphics card", "Falls back to the processor by itself."),
    text("whisper_threads", "Processor threads for Deep sync", "2 is the default, never more than half of what the computer has. Videos and other programs always go first.", {num: true}), sw("keep_backups", "Keep .bak files", "The subtitle from before a sync stays next to the video. Undo works without this."), {html: `<button class="b" data-a="baks">Delete all .bak subtitles</button> <span id="bakRes" class="hint" role="status"></span><p class="hint">Backups next to your videos, from Captionarr or SubSyncarr. Your synced subtitles stay.</p>`}]],
  ["sources", "Sources", [{html: `<button class="b" data-a="check">Check my sources</button> <span id="chkRes" class="hint" role="status"></span>`},
    SITE("subsource", "SubSource", `Movies and shows. The free key is good for thousands of subtitles a day. Make a free account at <a href="https://subsource.net" target="_blank" rel="noopener">subsource.net</a>, open the API tab of your account page there, create a key and paste it here.`, [secret("subsource_api_key", "API key")]),
    SITE("opensubtitles", "OpenSubtitles", "A free account gives about 20 downloads a day. Needs a key and a sign-in.", [secret("opensubtitles_api_key", "API key"), text("opensubtitles_username", "Username"), secret("opensubtitles_password", "Password")]), SITE("subdl", "SubDL", `About 50 downloads a day with a free key, from <a href="https://subdl.com/panel/api" target="_blank" rel="noopener">subdl.com/panel/api</a>. You need a free account there.`, [secret("subdl_api_key", "API key")]),
    SITE("wyzie", "Wyzie Subs", `Free key, 1,000 searches and downloads a day together, from <a href="https://sub.wyzie.io/redeem" target="_blank" rel="noopener">sub.wyzie.io/redeem</a>.`, [secret("wyzie_api_key", "API key")]), SITE("podnapisi", "Podnapisi", "No account needed."), SITE("gestdown", "Gestdown", "Shows only. No account needed."), SITE("yify", "YIFY Subtitles", "Movies only. No account needed.")]],
  ["folders", "Folders", [{k: "path_map", type: "area", label: "Jellyfin's folders on this computer", hint: "One per line: the path Jellyfin shows = the same folder here. For example: /data/movies = D:\\Movies. Leave it empty when Jellyfin is installed on this computer without Docker."}]],
  ["about", "About and updates", [{html: `<div id="updBox"></div>`}, sw("check_updates", "Look for new versions", "Asks GitHub twice a day. Nothing is installed until you press Update.")]],
];
const FL = SECTIONS.flatMap(s => s[2]).flatMap(f => f.site ? [f, ...f.fields] : [f]).filter(f => f.k), isOn = v => ["1", "true", "yes", "on"].includes(String(v).toLowerCase());
const G = {was: null, now: {}, saved: {}, gone: new Set(), sec: "phone", check: null};
const dirtyOf = () => G.was && FL.some(f => f.type === "secret" ? G.now[f.k] || G.gone.has(f.k) : String(G.now[f.k]) !== String(G.was[f.k]));
function fieldHtml(f) {
  if (f.html) return `<div class="fld">${f.html}</div>`; const id = "f_" + f.k, v = G.now[f.k] ?? "", h = f.hint ? `<p class="hint">${f.hint}</p>` : "";
  if (f.type === "sw") return `<div class="fld"><label class="swrow"><input type="checkbox" data-k="${f.k}" ${v ? "checked" : ""}><span><b>${f.label}</b>${f.hint ? `<span class="hint">${f.hint}</span>` : ""}</span></label></div>`;
  if (f.site) { const r = G.check && G.check.find(x => x.name.toLowerCase().startsWith(f.site.slice(0, 5))), W = {works: ["good", "Works"], key: ["bad", "Wrong key"], nokey: ["", "Needs a key"], limit: ["", "Limit reached"], unsure: ["", "Not sure"], down: ["bad", "Not working"], off: ["", "Off"]};
    return `<div class="src"><label class="swrow"><input type="checkbox" data-k="${f.k}" ${v ? "checked" : ""}><span><b>${f.name}</b><span class="hint">${f.about}</span></span></label>${r ? `<p class="res"><strong class="${(W[r.state] || W.unsure)[0]}">${(W[r.state] || W.unsure)[1]}.</strong> ${esc(r.message)}</p>` : ""}${v ? f.fields.map(x => `<div style="margin-left:38px">${fieldHtml(x)}</div>`).join("") : ""}</div>`; }
  if (f.type === "secret") { const s = G.saved[f.k], g = G.gone.has(f.k); return `<div class="fld"><label for="${id}">${f.label}</label><div class="secret"><input type="password" id="${id}" data-k="${f.k}" autocomplete="new-password" value="${esc(G.now[f.k] || "")}" placeholder="${g ? "Goes when you save" : s ? `Saved (${esc(s)})` : ""}" ${g ? "disabled" : ""}>${s ? `<button class="b" data-gone="${f.k}">${g ? "Keep" : "Remove"}</button>` : ""}</div>${h}</div>`; }
  if (f.type === "select") { const l = v && !f.list.some(x => x[0] === v) ? [[v, v], ...f.list] : f.list; return `<div class="fld"><label for="${id}">${f.label}</label><select id="${id}" data-k="${f.k}">${l.map(([k, t]) => `<option value="${esc(k)}" ${k === v ? "selected" : ""}>${esc(t)}</option>`).join("")}</select>${h}</div>`; }
  if (f.type === "area") return `<div class="fld"><label for="${id}">${f.label}</label><textarea id="${id}" data-k="${f.k}" spellcheck="false">${esc(v)}</textarea>${h}</div>`;
  return `<div class="fld"><label for="${id}">${f.label}</label><input type="text" id="${id}" data-k="${f.k}" value="${esc(v)}" placeholder="${esc(f.ph || "")}" ${f.num ? 'inputmode="numeric"' : 'autocapitalize="none" spellcheck="false"'}>${h}</div>`;
}
function extra(sec) {
  const st = S.status || {}, light = document.documentElement.dataset.theme === "light";
  if (sec === "phone") { const a = st.addresses || []; return `<div class="fld">${a.length ? `<p style="margin-bottom:8px">Type this in your phone’s browser, on the same Wi-Fi:</p>${a.map(x => `<p class="addr">${esc(x)}</p>`).join("")}<p class="hint">Add it to your Home Screen to open it like an app. If it doesn’t open, let Captionarr through Windows Firewall for private networks.</p>` : `<p>This computer isn’t on a home network right now, so phones can’t open Captionarr.</p>`}</div><div class="fld"><span class="lb">Sign-in</span>${st.auth && st.auth.enabled ? `<p>On. The page asks for ${esc(st.auth.user)}’s password.</p>` : `<p><strong>Off.</strong> Anyone on your network can open this page, delete subtitles and change videos.</p><p class="hint">To set a password, put these two lines into a file called .env next to captionarr.exe and restart:</p><p class="pre">CAPTIONARR_USERNAME=you\nCAPTIONARR_PASSWORD=something-long</p>`}</div><div class="fld"><span class="lb">Colors on this device</span><div class="seg" style="width:max-content"><button data-look="dark" aria-pressed="${!light}">${ic("moon", 18)}<span style="display:inline">Dark</span></button><button data-look="light" aria-pressed="${light}">${ic("sun", 18)}<span style="display:inline">Light</span></button></div></div>`; }
  if (sec === "subtitles" && st.new_videos) return `<div class="fld"><p class="hint" style="margin-top:0">${st.new_videos.waiting ? `${plural(st.new_videos.waiting, "new video")} ${st.new_videos.waiting === 1 ? "is" : "are"} waiting for a subtitle.` : "New videos: all taken care of."}</p></div>`;
  if (sec === "folders") { const u = st.unmapped || [], l = st.per_library || []; return (u.length ? `<div class="fld"><span class="lb">Can’t be reached</span><p class="hint" style="margin-bottom:8px">Jellyfin has videos here. Add a line above for each.</p>${u.map(([r, n]) => `<p class="pre">${esc(r)} (${plural(n, "video")})</p>`).join("")}</div>` : "") + (l.length ? `<div class="fld"><span class="lb">Movies from each Jellyfin library</span>${l.map(x => `<p class="pre">${esc(x.library)}: ${plural(x.movies, "movie")}${x.jellyfin_total != null && x.jellyfin_total > x.movies ? ` (Jellyfin lists ${num(x.jellyfin_total)}; the rest are collections or extras)` : ""}</p>`).join("")}</div>` : ""); }
  if (sec === "about") return `<div class="fld"><p class="hint" style="margin-top:0">${esc((st.library || {}).message || "")}${st.sources && st.sources.length ? `. Sources: ${esc(st.sources.join(", "))}` : ""}</p></div><div class="fld"><button class="b" data-a="fresh">Read the library again</button> <button class="b" data-a="restart">Restart Captionarr</button> <span id="resRes" class="hint" role="status"></span></div><div class="fld"><p class="hint">Typefaces: Anybody, Atkinson Hyperlegible Next and Fira Sans, under the <a href="/static/fonts/LICENSES.txt" target="_blank" rel="noopener">Open Font License</a>.</p></div>`;
  return "";
}
PAGES.settings = {
  live: false,
  html: () => `<div class="phonebar"><a class="ib" href="#/" aria-label="Back to the library">${ic("left", 24, 2.4)}</a><h1 class="di">Settings</h1></div><div class="set"><nav aria-label="Settings" id="sNav"></nav><section id="sBody"><div class="empty">One moment…</div></section></div><div id="sSave"></div>`,
  keep: () => true,
  async enter(fresh) { G.sec = SECTIONS.some(s => s[0] === args[0]) ? args[0] : "phone"; if (fresh || !G.was) await this.read(); render(); scrollTo(0, 0); },
  async read() {
    const s = await api("/api/settings"), v = {}; G.gone.clear(); G.saved = {}; G.check = null;
    for (const f of FL) { if (f.type === "secret") { G.saved[f.k] = s[f.k] || ""; v[f.k] = ""; } else if (f.type === "sw" || f.site) v[f.k] = isOn(s[f.k]); else if (f.type === "area") v[f.k] = String(s[f.k] || "").split(";").map(x => x.trim()).filter(Boolean).join("\n"); else v[f.k] = s[f.k] ?? ""; }
    G.was = v; G.now = {...v};
  },
  render() {
    if (!G.was || !$("#sNav")) return; const s = SECTIONS.find(x => x[0] === G.sec);
    put($("#sNav"), SECTIONS.map(x => `<button data-sec="${x[0]}" ${x === s ? 'aria-current="page"' : ""}>${x[1]}</button>`).join(""));
    // never under someone's fingers: a page that is redrawn while typing loses the cursor
    const box = $("#sBody"), at = document.activeElement;
    if (!(box._h && box._sec === G.sec && at && box.contains(at) && at.matches("input:not([type=checkbox]),textarea"))) put(box, `<h1 class="di">${s[1]}</h1>${s[2].map(fieldHtml).join("")}${extra(s[0])}`); box._sec = G.sec; this.version(); this.bar();
  },
  // the version, and whether there is a newer one
  version() {
    const b = $("#updBox"), st = S.status || {}, u = G.upd || st.update || {}; if (!b) return;
    put(b, `<p><strong>Captionarr ${esc(st.version || "")}</strong>, built ${esc(st.built || "")}</p><p class="hint" role="status">${G.asking ? "Asking GitHub…" : u.available ? `Captionarr ${esc(String(u.latest).replace(/^v/i, ""))} is out.` : u.message ? esc(u.message) : u.latest ? "This is the newest version." : ""}</p>${u.available && u.notes ? `<p class="pre" style="white-space:pre-wrap">${esc(u.notes)}</p>` : ""}<p style="margin-top:10px">${u.available ? `<button class="b main" data-a="update">Update to ${esc(String(u.latest).replace(/^v/i, ""))}</button> ` : ""}<button class="b" data-a="upcheck" ${G.asking ? "disabled" : ""}>Check for updates</button> <a class="link" href="https://github.com/sinfrogmedia/captionarr/releases" target="_blank" rel="noopener" style="margin-left:10px">What’s new</a></p>`);
  },
  bar() { put($("#sSave"), dirtyOf() ? `<div class="savebar"><strong id="sErr" role="alert">Not saved yet</strong><button class="b" data-a="drop">Discard</button><button class="b main" data-a="save">Save</button></div>` : ""); },
  async stay() { if (!dirtyOf()) return true; return sure("Leave without saving?", "What you changed in Settings is lost.", "Leave"); },
};
$("#page").addEventListener("input", e => {
  const k = e.target.dataset && e.target.dataset.k; if (!k || !cur || cur.name !== "settings") return;
  G.now[k] = e.target.type === "checkbox" ? e.target.checked : e.target.value; if (k.startsWith("use_")) { const b = $("#sBody"); b._h = null; render(); const n = $(`[data-k="${k}"]`); if (n) n.focus({preventScroll: true}); } else cur.bar();
});
$("#page").addEventListener("click", async e => {
  if (!cur || cur.name !== "settings") return; const b = e.target.closest("button"); if (!b) return; const d = b.dataset;
  if (d.sec) { history.replaceState(null, "", "#/settings/" + d.sec); cur.key = location.hash; G.sec = d.sec; $("#sBody")._h = null; render(); $('#sNav [aria-current]').scrollIntoView({block: "nearest", inline: "center"}); return scrollTo(0, 0); }
  if (d.gone) { G.gone.has(d.gone) ? G.gone.delete(d.gone) : G.gone.add(d.gone); G.now[d.gone] = ""; $("#sBody")._h = null; return render(); }
  if (d.look) { if ((document.documentElement.dataset.theme === "light") !== (d.look === "light")) $("[data-theme-flip]").click(); return render(); }
  const out = (id, t, c = "") => { const x = $(id); if (x) { x.textContent = t; x.className = "hint " + c; } };
  if (d.a === "drop") { G.now = {...G.was}; G.gone.clear(); $("#sBody")._h = null; return render(); }
  if (d.a === "save") {
    const v = {_clear: [...G.gone]}; for (const f of FL) v[f.k] = typeof G.now[f.k] === "boolean" ? (G.now[f.k] ? "1" : "0") : f.type === "area" ? G.now[f.k].split("\n").map(x => x.trim()).filter(Boolean).join(";") : String(G.now[f.k]);
    const again = G.now.jellyfin_api_key || G.gone.has("jellyfin_api_key") || ["jellyfin_url", "language", "path_map"].some(k => G.was[k] !== G.now[k]);
    b.disabled = true; try { await post("/api/settings", v); } catch (x) { $("#sErr").textContent = `Not saved. ${x.message}`; b.disabled = false; return; }
    toast(again ? "Saved. Reading the library again…" : "Saved"); if (again) await post("/api/library/refresh"); await cur.read(); $("#sBody")._h = null; render(); return pollStatus();
  }
  if (d.a === "test") { out("#testRes", "Asking Jellyfin…"); try { const r = await post("/api/settings/test", {jellyfin_url: G.now.jellyfin_url, jellyfin_api_key: G.now.jellyfin_api_key}); out("#testRes", r.message + (r.ok && dirtyOf() ? " (not saved yet)" : ""), r.ok ? "good" : "bad"); } catch (x) { out("#testRes", x.message, "bad"); } }
  if (d.a === "check") {
    if (dirtyOf()) return out("#chkRes", "Save first: the check uses the saved settings."); b.disabled = true; out("#chkRes", "Asking each site for one well-known title, up to half a minute…");
    try { G.check = (await post("/api/sources/check")).sources; $("#sBody")._h = null; render(); } catch (x) { out("#chkRes", x.message, "bad"); b.disabled = false; }
  }
  if (d.a === "baks") { out("#bakRes", "Looking…"); try { const c = await api("/api/backups"); if (!c.count) return out("#bakRes", "There are none."); out("#bakRes", ""); if (!await sure(`Delete ${plural(c.count, "backup")}?`, `${num(Math.max(1, Math.round(c.bytes / 1024)))} KB. Only .bak subtitle files go. This can't be undone.`, "Delete", {danger: true})) return; const r = await post("/api/backups/delete"); out("#bakRes", `Deleted ${plural(r.removed, "backup")}.`); loadLibrary(); } catch (x) { out("#bakRes", x.message, "bad"); } }
  if (d.a === "fresh") return reloadLibrary();
  if (d.a === "upcheck") { G.asking = true; cur.version(); try { G.upd = await api("/api/update"); } catch (x) { G.upd = {message: x.message}; } G.asking = false; return cur && cur.version && cur.version(); }
  if (d.a === "update") return installUpdate(b, G.upd || S.status.update);
  if (d.a === "restart" && await sure("Restart Captionarr?", "The queue is kept. If something is running, it starts over.", "Restart")) {
    out("#resRes", "Restarting…"); try { await post("/api/restart"); for (let i = 0; i < 40; i++) { await new Promise(r => setTimeout(r, 1500)); try { if ((await fetch("/health", {cache: "no-store"})).ok) return location.reload(); } catch (x) {} } out("#resRes", "It hasn't come back yet. Start captionarr.exe by hand.", "bad"); } catch (x) { out("#resRes", x.message, "bad"); }
  }
});
addEventListener("beforeunload", e => { if (cur && cur.name === "settings" && dirtyOf()) e.preventDefault(); });

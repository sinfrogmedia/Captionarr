//! Web server: the same page and JSON API the Docker version had.
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path as UrlPath, Query, Request};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

use crate::jellyfin::Jellyfin;
use crate::jobs::JOBS;
use crate::library::{item_files, LIBRARY};
use crate::probe::PROBES;
use crate::stats::STATS;
use crate::{auth, config, outcome, paths, providers, updates};

#[derive(RustEmbed)]
#[folder = "ui/"]
struct Ui;

type Res = Result<Response, Response>;

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"detail": msg.into()}))).into_response()
}

/// Run blocking work (disk, Jellyfin) off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("worker thread panicked")
}

pub fn router() -> Router {
    Router::new()
        .route("/", get(index))
        .route("/static/{*file}", get(static_file))
        .route("/favicon.ico", get(|| async { asset("favicon.svg", "no-cache") }))
        .route("/health", get(|| async { Json(json!({"ok": true, "app": "captionarr", "build": crate::build_number()})) }))
        .route("/show-window", post(show_window))
        .route("/login", get(login_page).post(login))
        .route("/logout", get(logout).post(logout))
        .route("/api/status", get(status))
        .route("/api/library/refresh", post(|| async { Json(json!({"started": LIBRARY.refresh_async()})) }))
        .route("/api/movies", get(movies))
        .route("/api/series", get(series))
        .route("/api/series/{id}/episodes", get(episodes))
        .route("/api/filter", get(filter_items))
        .route("/api/poster/{id}", get(poster))
        .route("/api/backdrop/{id}", get(backdrop))
        .route("/api/strips", get(strips))
        .route("/api/languages", post(languages))
        .route("/api/fix", post(fix))
        .route("/api/items/{id}/timing", get(|UrlPath(id): UrlPath<String>| async move {
            blocking(move || match LIBRARY.get(&id) {
                Some(it) => crate::clip::timing(&it).map(Json).map_err(|e| err(StatusCode::CONFLICT, e)),
                None => Err(err(StatusCode::NOT_FOUND, "This video isn't in the library any more")),
            }).await
        }))
        .route("/api/items/{id}/clip/{at}", get(|UrlPath((id, at)): UrlPath<(String, i64)>, Query(q): Query<HashMap<String, String>>| async move {
            let track = q.get("audio").and_then(|a| a.parse().ok());
            blocking(move || match LIBRARY.get(&id) {
                Some(it) => crate::clip::clip(&it, at.clamp(0, 86_400_000), track).map(Json).map_err(|e| err(StatusCode::CONFLICT, e)),
                None => Err(err(StatusCode::NOT_FOUND, "This video isn't in the library any more")),
            }).await
        }))
        .route("/api/clips/{name}", get(clip_file))
        // answers: each gives back what to hand to /api/undo
        .route("/api/items/{id}/right", post(|UrlPath(id): UrlPath<String>, Json(b): Json<Value>| async move {
            let shift = b["shift_ms"].as_i64().unwrap_or(0);
            answered(blocking(move || crate::answers::right(&id, shift)).await.map(|t| json!({"undo": t})))
        }))
        .route("/api/items/{id}/instead", post(|UrlPath(id): UrlPath<String>, Json(b): Json<Value>| async move {
            let mode = b["mode"].as_str().unwrap_or("").to_string();
            if !["deep", "another"].contains(&mode.as_str()) {
                return Err(err(StatusCode::BAD_REQUEST, "bad mode"));
            }
            answered(blocking(move || crate::answers::job(&id, &mode)).await.map(|t| json!({"undo": t})))
        }))
        .route("/api/undo", post(|Json(b): Json<Value>| async move {
            let t = b["undo"].as_str().unwrap_or("").to_string();
            answered(blocking(move || crate::answers::undo(&t)).await.map(|_| json!({"ok": true})))
        }))
        .route("/api/items/{id}/files", get(item_files_api).delete(delete_item_file))
        .route("/api/items/{id}/synced", post(mark_synced))
        .route("/api/items/{id}/reviewed", post(mark_reviewed))
        .route("/api/audit", get(audit))
        .route("/api/backups", get(backups_count))
        .route("/api/backups/delete", post(backups_delete))
        .route("/api/jobs", get(jobs_poll).post(add_jobs))
        .route("/api/jobs/cancel", post(|| async { Json(json!({"cancelled": blocking(|| JOBS.cancel_waiting()).await})) }))
        .route("/api/jobs/clear", post(|| async {
            blocking(|| JOBS.clear_finished()).await;
            Json(json!({"ok": true}))
        }))
        .route("/api/queue", get(queue_page))
        .route("/api/queue/pause", post(|| async {
            blocking(|| JOBS.set_paused(true)).await;
            Json(json!({"ok": true}))
        }))
        .route("/api/queue/resume", post(|| async {
            blocking(|| JOBS.set_paused(false)).await;
            Json(json!({"ok": true}))
        }))
        .route("/api/queue/watch-bypass", post(|Json(b): Json<Value>| async move {
            crate::playback::set_bypass(b["on"].as_bool().unwrap_or(true));
            Json(json!({"ok": true}))
        }))
        .route("/api/items/delete-subtitles", post(|Json(b): Json<Value>| async move {
            let ids: Vec<String> = b["ids"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
            // (all of it in there: it goes on when the page that asked is closed meanwhile)
            let (files, videos, skipped) = blocking(move || {
                let (files, videos, skipped, refresh) = LIBRARY.delete_subtitles(&ids, &|id| JOBS.is_busy(id));
                if config::flag("refresh_jellyfin") && !refresh.is_empty() {
                    // let Jellyfin notice the files are gone (one refresh per show or movie), in the background
                    std::thread::spawn(move || {
                        let jf = crate::jellyfin::Jellyfin::new();
                        for id in refresh {
                            let _ = jf.post(&format!("/Items/{id}/Refresh"), &[("metadataRefreshMode", "Default".into()), ("imageRefreshMode", "None".into()),
                                ("replaceAllMetadata", "false".into()), ("replaceAllImages", "false".into())]);
                        }
                    });
                }
                (files, videos, skipped)
            }).await;
            Json(json!({"files": files, "videos": videos, "skipped": skipped}))
        }))
        .route("/api/queue/release", post(|Json(b): Json<Value>| async move {
            // no selection named at all = every one on hold; an empty selection = none
            let named = ["ids", "groups", "seasons"].iter().any(|k| b[*k].is_array());
            let pick = pick_from(&b);
            let all = pick.all || !named;
            Json(json!({"count": blocking(move || JOBS.release(if all { None } else { Some(&pick) })).await}))
        }))
        .route("/api/queue/find-pictures", post(|| async { Json(json!({"count": blocking(crate::autofind::check).await})) }))
        .route("/api/queue/bulk", post(|Json(b): Json<Value>| async move {
            let pick = pick_from(&b);
            let action = b["action"].as_str().unwrap_or("").to_string();
            if !["next", "hold", "remove"].contains(&action.as_str()) {
                return Err(err(StatusCode::BAD_REQUEST, "bad action"));
            }
            Ok(Json(json!({"count": blocking(move || JOBS.bulk(&action, &pick)).await})))
        }))
        .route("/api/queue/finished", post(|Json(b): Json<Value>| async move {
            let pick = pick_from(&b);
            let filter = b["filter"].as_str().unwrap_or("all").to_string();
            let action = b["action"].as_str().unwrap_or("").to_string();
            if !["retry", "remove"].contains(&action.as_str()) {
                return Err(err(StatusCode::BAD_REQUEST, "bad action"));
            }
            Ok(Json(json!({"count": blocking(move || JOBS.again(|| JOBS.finished(&action, &pick, &filter))).await})))
        }))
        .route("/api/queue/retry-failed", post(|| async { Json(json!({"added": blocking(|| JOBS.again(|| JOBS.retry(None))).await})) }))
        .route("/api/jobs/{id}", get(job_detail))
        .route("/api/jobs/{id}/next", post(|UrlPath(id): UrlPath<String>| async move { Json(json!({"ok": blocking(move || JOBS.do_next(&id)).await})) }))
        .route("/api/jobs/{id}/cancel", post(|UrlPath(id): UrlPath<String>| async move { Json(json!({"ok": blocking(move || JOBS.cancel_job(&id)).await})) }))
        .route("/api/jobs/{id}/retry", post(|UrlPath(id): UrlPath<String>| async move {
            Json(json!({"added": blocking(move || JOBS.again(|| JOBS.retry(Some(&id)))).await}))
        }))
        .route("/api/stats", get(stats))
        .route("/api/settings", get(|| async { Json(Value::Object(config::public())) }).post(save_settings))
        .route("/api/settings/test", post(test_jellyfin))
        .route("/api/sources/check", post(check_sources))
        .route("/api/update", get(update_check).post(update_install))
        .route("/api/restart", post(restart))
        .route("/api/words", get(|| async { Json(json!({"items": blocking(crate::words::list).await})) }))
        .route("/api/items/{id}/words", get(|UrlPath(id): UrlPath<String>| async move {
            blocking(move || crate::words::of(&id)).await.map(Json).ok_or_else(|| err(StatusCode::NOT_FOUND, "no unclear words here"))
        }).post(|UrlPath(id): UrlPath<String>, Json(b): Json<Value>| async move {
            let key = b["key"].as_u64().unwrap_or(u64::MAX) as usize;
            let text = b["text"].as_str().map(String::from);
            answered(blocking(move || crate::answers::word(&id, key, text.as_deref())).await.map(|(t, left)| json!({"undo": t, "left": left})))
        }))
        .route("/api/live", get(|Query(q): Query<HashMap<String, String>>| async move {
            Json(crate::live::state(q.get("after").and_then(|a| a.parse().ok()).unwrap_or(0)))
        }))
        .route("/api/live/{run}/{n}", get(|UrlPath((run, n)): UrlPath<(u64, usize)>| async move {
            match blocking(move || crate::live::png(run, n)).await {
                Some(b) => ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "max-age=3600")], b).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }))
        .layer(middleware::from_fn(require_login))
        .layer(middleware::from_fn(safe_headers))
}

/// Other sites may not show Captionarr inside a hidden frame, and files are only what they say they are.
async fn safe_headers(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert("x-content-type-options", header::HeaderValue::from_static("nosniff"));
    h.insert("content-security-policy", header::HeaderValue::from_static("frame-ancestors 'self'; base-uri 'self'; form-action 'self'"));
    h.insert("referrer-policy", header::HeaderValue::from_static("same-origin"));
    r
}

/// An answer that couldn't be carried out says why, as a sentence.
fn answered(r: Result<Value, String>) -> Result<Json<Value>, Response> {
    r.map(Json).map_err(|e| {
        let mut c = e.chars();
        let text = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
        err(StatusCode::CONFLICT, text)
    })
}

fn pick_from(b: &Value) -> crate::jobs::Pick {
    let strs = |k: &str| b[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
    let seasons = b["seasons"].as_array().into_iter().flatten()
        .filter_map(|x| Some((x["group"].as_str()?.to_string(), x["season"].as_i64()?))).collect();
    crate::jobs::Pick { all: b["all"] == true, ids: strs("ids"), groups: strs("groups"), seasons }
}

/// JSON the browser may keep: when nothing changed since its last visit, it gets a short "same as before".
fn cached_json(headers: &HeaderMap, v: &Value) -> Response {
    let body = serde_json::to_vec(v).unwrap_or_default();
    let tag = format!("\"{}\"", auth::hex(&sha1_bytes(&body)[..10]));
    let same = headers.get(header::IF_NONE_MATCH).and_then(|t| t.to_str().ok()) == Some(tag.as_str());
    let head = [(header::ETAG, tag), (header::CACHE_CONTROL, "private, no-cache".to_string()), (header::CONTENT_TYPE, "application/json".to_string())];
    if same { (StatusCode::NOT_MODIFIED, head).into_response() } else { (head, body).into_response() }
}

/// Started a second time on this computer: bring up the window of the copy that's running.
async fn show_window(ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Json<Value> {
    #[cfg(windows)]
    let has_window = crate::tray::ACTIVE.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(windows))]
    let has_window = false;
    let shown = has_window && addr.ip().is_loopback();
    #[cfg(windows)]
    if shown {
        crate::tray::SHOW.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Json(json!({"shown": shown}))
}

// ------------------------------------------------------------------------------------------------ static
fn asset(name: &str, cache: &str) -> Response {
    match Ui::get(name) {
        Some(f) => {
            let mime = mime_guess::from_path(name).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string()), (header::CACHE_CONTROL, cache.to_string())],
             f.data.into_owned())
                .into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A page of ours, its parts named by this build so a browser never mixes an old one in.
fn page(name: &str, cache: &'static str) -> Response {
    let text = Ui::get(name).map(|f| String::from_utf8_lossy(&f.data).replace("?v=0", &format!("?v={}", crate::build_number()))).unwrap_or_default();
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, cache)], text).into_response()
}

async fn index() -> Response {
    page("index.html", "no-cache")
}

async fn static_file(UrlPath(file): UrlPath<String>) -> Response {
    if file.contains("..") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    asset(&file, if file.ends_with(".woff2") || file.ends_with(".css") || file.ends_with(".js") { "max-age=31536000, immutable" } else { "max-age=3600" })
}

// ------------------------------------------------------------------------------------------------ sign-in
fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|c| {
        let (k, v) = c.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

fn https(headers: &HeaderMap) -> bool {
    headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).map(|v| v.eq_ignore_ascii_case("https")).unwrap_or(false)
}

/// A name or address that can only be this computer on a home network (not one anybody could register).
fn home_host(host: &str) -> bool {
    let name = if let Some(v6) = host.strip_prefix('[') { v6.split(']').next().unwrap_or("") } else { host.split(':').next().unwrap_or("") };
    let name = name.trim_end_matches('.').to_lowercase();
    name.parse::<std::net::IpAddr>().is_ok() || !name.contains('.')
        || [".local", ".lan", ".home", ".internal", ".localdomain", ".home.arpa", ".localhost", ".ts.net"].iter().any(|s| name.ends_with(s))
}

async fn require_login(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let headers = req.headers();
    if ![Method::GET, Method::HEAD, Method::OPTIONS].contains(req.method()) {
        // refuse requests sent from other websites (browsers add Origin to them)
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
            let o = origin.split("://").nth(1).unwrap_or(origin);
            if !o.eq_ignore_ascii_case(host) {
                return err(StatusCode::FORBIDDEN, "Cross-site request refused");
            }
        } else if headers.get("sec-fetch-site").map(|v| v == "cross-site").unwrap_or(false) {
            return err(StatusCode::FORBIDDEN, "Cross-site request refused");
        }
        // without a sign-in, a web page could point its own name at this computer and pass as the same site
        if !auth::enabled() && !home_host(headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("")) {
            return err(StatusCode::FORBIDDEN, "For safety, changes from an internet address need a sign-in: set CAPTIONARR_USERNAME and CAPTIONARR_PASSWORD in .env");
        }
    }
    if !auth::enabled() || auth::PUBLIC.contains(&path.as_str()) || path.starts_with("/static/") || auth::valid(cookie(headers, auth::COOKIE).as_deref()) {
        return next.run(req).await;
    }
    if path.starts_with("/api/") {
        return err(StatusCode::UNAUTHORIZED, "Sign in first");
    }
    let q = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    let nxt = format!("{path}{q}");
    let to = if nxt == "/" { "/login".to_string() } else { format!("/login?next={}", urlencoding::encode(&nxt)) };
    Redirect::to(&to).into_response()
}

async fn login_page(headers: HeaderMap) -> Response {
    if !auth::enabled() || auth::valid(cookie(&headers, auth::COOKIE).as_deref()) {
        return Redirect::to("/").into_response();
    }
    page("login.html", "no-store")
}

async fn login(ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    let wants_json = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).unwrap_or("").contains("application/json");
    let refuse = |msg: String, code: StatusCode| -> Response {
        if wants_json {
            err(code, msg)
        } else {
            Redirect::to(&format!("/login?error={}", urlencoding::encode(&msg))).into_response()
        }
    };
    if !auth::enabled() {
        return Redirect::to("/").into_response();
    }
    let ip = auth::client_ip(addr.ip(), headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()));
    let wait = auth::locked(&ip);
    if wait > 0 {
        return refuse(format!("Too many wrong passwords — try again in {} min", wait / 60 + 1), StatusCode::TOO_MANY_REQUESTS);
    }
    let raw = String::from_utf8_lossy(&body[..body.len().min(8192)]).to_string();
    let form: HashMap<String, String> = url_form(&raw);
    let get = |k: &str| form.get(k).cloned().unwrap_or_default();
    auth::attempt(&ip);
    let (user, pw) = (get("username"), get("password"));
    if !blocking(move || auth::check(&user, &pw)).await {
        tracing::warn!("failed sign-in from {ip}");
        tokio::time::sleep(std::time::Duration::from_millis(600)).await; // slows down guessing
        return refuse("Wrong username or password".into(), StatusCode::UNAUTHORIZED);
    }
    auth::succeeded(&ip);
    let remember = get("remember") == "1";
    let (token, exp) = auth::make_token(remember);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut c = format!("{}={token}; Path=/; HttpOnly; SameSite=Lax", auth::COOKIE);
    if remember {
        c += &format!("; Max-Age={}", exp.saturating_sub(now));
    }
    if https(&headers) {
        c += "; Secure";
    }
    let mut resp = if wants_json { Json(json!({"ok": true})).into_response() } else { Redirect::to("/").into_response() };
    resp.headers_mut().append(header::SET_COOKIE, c.parse().unwrap());
    resp
}

fn url_form(raw: &str) -> HashMap<String, String> {
    raw.split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let dec = |s: &str| urlencoding::decode(&s.replace('+', " ")).map(|c| c.into_owned()).unwrap_or_default();
            Some((dec(k), dec(v)))
        })
        .collect()
}

async fn logout() -> Response {
    let mut resp = Redirect::to("/login").into_response();
    resp.headers_mut().append(header::SET_COOKIE, format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0", auth::COOKIE).parse().unwrap());
    resp
}

// ------------------------------------------------------------------------------------------------ API
async fn status() -> Json<Value> {
    Json(blocking(status_now).await)
}

fn status_now() -> Value {
    let (unmapped, per_library, away) = {
        let d = LIBRARY.data.lock();
        let mut u: Vec<(String, u64)> = d.unmapped.iter().map(|(k, v)| (k.clone(), *v)).collect();
        u.sort_by_key(|x| std::cmp::Reverse(x.1));
        // files Jellyfin knows that aren't there right now (a drive that is off, a folder that moved)
        let away = d.movies.values().chain(d.episodes.values()).filter(|i| i.missing_on_disk).count();
        (u, d.per_library.clone(), away)
    };
    let mut setup = crate::setup::status();
    if let Some(p) = updates::progress() {
        setup["downloading"] = json!(p);
    }
    json!({
        "library": *LIBRARY.state.lock(),
        "jobs": JOBS.counts(),
        "language": config::language(),
        "sources": providers::enabled_names(),
        "unmapped": unmapped,
        "away": away,
        "new_videos": crate::newcomers::status(),
        "needs_key": config::get("jellyfin_api_key").trim().is_empty(),
        "per_library": per_library,
        "probe": PROBES.state(),
        "auth": {"enabled": auth::enabled(), "user": if auth::enabled() { auth::username() } else { String::new() }, "half": !auth::enabled() && !auth::username().is_empty()},
        "version": env!("CARGO_PKG_VERSION"),
        "update": updates::cached(),
        "setup": setup,
        "built": crate::BUILT,
        "addresses": crate::lan_urls(),
    })
}

/// Past syncs the history has doubts about. The library must not call something fine that the "Needs a look" list
/// calls doubtful. Going through a long history takes a while, so it is done in the background and kept.
struct Doubt {
    why: String,
    /// time of the sync it is about: a newer sync isn't doubted for it
    time: String,
    raw: Value,
}
static DOUBTS: parking_lot::Mutex<Option<HashMap<String, Doubt>>> = parking_lot::Mutex::new(None);
static DOUBTS_NEXT: parking_lot::Mutex<Option<std::time::Instant>> = parking_lot::Mutex::new(None);
static DOUBTS_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Read the history's doubts again if it's time; true while that is going on.
fn refresh_doubts() -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    if DOUBTS_NEXT.lock().map(|t| std::time::Instant::now() < t).unwrap_or(false) || LIBRARY.state.lock()["status"] != "ready" {
        return DOUBTS_BUSY.load(SeqCst);
    }
    if DOUBTS_BUSY.swap(true, SeqCst) {
        return true;
    }
    std::thread::spawn(|| {
        let t = std::time::Instant::now();
        if let Ok(list) = std::panic::catch_unwind(history_doubts) {
            *DOUBTS.lock() = Some(list.into_iter().filter_map(doubt_from).collect());
        }
        // a slow disk or a very long history: look less often
        *DOUBTS_NEXT.lock() = Some(std::time::Instant::now() + (t.elapsed() * 20).max(std::time::Duration::from_secs(20)));
        DOUBTS_BUSY.store(false, SeqCst);
    });
    true
}

fn doubt_from(raw: Value) -> Option<(String, Doubt)> {
    let list: Vec<&str> = raw["reasons"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
    let mut why = list.join("; ");
    let first = why.chars().next()?;
    why = first.to_uppercase().collect::<String>() + &why[first.len_utf8()..];
    Some((raw["item_id"].as_str()?.to_string(), Doubt { why, time: raw["time"].as_str().unwrap_or("").to_string(), raw }))
}

fn doubt<T>(id: &str, synced: Option<&Value>, f: impl FnOnce(&Doubt) -> T) -> Option<T> {
    let time = synced?["time"].as_str()?;
    DOUBTS.lock().as_ref()?.get(id).filter(|d| d.time == time).map(f)
}

/// What a video's last result means, doubts included.
fn outcome_of(id: &str, last: Option<&Value>, synced: Option<&Value>) -> Option<outcome::Outcome> {
    let o = outcome::of_item(last, synced)?;
    if o.state == outcome::State::Look || o.state == outcome::State::Failed {
        return Some(o);
    }
    Some(match doubt(id, synced, |d| d.why.clone()) {
        Some(why) => outcome::Outcome { state: outcome::State::Look, label: "Synced on weak evidence".into(), why },
        None => o,
    })
}

fn state_of(it: &crate::library::Item) -> Option<outcome::State> {
    let s = outcome::state_of_item(it.last.as_ref(), it.synced.as_ref())?;
    let settled = s == outcome::State::Look || s == outcome::State::Failed;
    Some(if !settled && doubt(&it.id, it.synced.as_ref(), |_| ()).is_some() { outcome::State::Look } else { s })
}

/// Adds what each video's last result means ("outcome").
fn with_outcomes(mut list: Vec<Value>) -> Value {
    for v in &mut list {
        v["outcome"] = outcome_of(v["id"].as_str().unwrap_or(""), Some(&v["last"]), Some(&v["synced"])).map(|o| o.json()).unwrap_or(Value::Null);
    }
    Value::Array(list)
}

async fn movies(headers: HeaderMap) -> Response {
    blocking(move || cached_json(&headers, &with_outcomes(LIBRARY.movie_list()))).await
}

async fn series(headers: HeaderMap) -> Response {
    blocking(move || {
        let mut list = LIBRARY.series_list();
        let mut look: HashMap<String, (u32, u32)> = HashMap::new();
        for e in LIBRARY.data.lock().episodes.values() {
            match state_of(e) {
                Some(outcome::State::Look) => look.entry(e.series_id.clone()).or_default().0 += 1,
                Some(outcome::State::Failed) => look.entry(e.series_id.clone()).or_default().1 += 1,
                _ => {}
            }
        }
        for s in &mut list {
            let (l, f) = look.get(s["id"].as_str().unwrap_or("")).copied().unwrap_or_default();
            s["look"] = json!(l);
            s["failed"] = json!(f);
        }
        cached_json(&headers, &Value::Array(list))
    })
    .await
}

async fn episodes(UrlPath(id): UrlPath<String>, headers: HeaderMap) -> Response {
    blocking(move || cached_json(&headers, &with_outcomes(LIBRARY.episode_list(&id)))).await
}

/// The library filters, in one place, so a show's row, its episodes and "Select all" always agree.
fn matches(f: &str, it: &crate::library::Item, lang: &str, busy: &HashSet<String>) -> bool {
    let reachable = it.path.is_some() && !it.missing_on_disk;
    let mine = |kind: &str| it.embedded.iter().flatten()
        .any(|s| s.kind == kind && !s.forced && !s.commentary && (kind == "text" || s.lang != "und") && crate::library::lang_matches(&s.lang, lang));
    let state = || state_of(it);
    match f {
        "missing" => reachable && it.subs.is_empty() && it.pics.is_empty(),
        "has" => !it.subs.is_empty() || !it.pics.is_empty(),
        "picture" => reachable && it.subs.is_empty() && (!it.pics.is_empty() || (mine("image") && !mine("text"))),
        "look" => state() == Some(outcome::State::Look),
        "failed" => state() == Some(outcome::State::Failed),
        // a subtitle that was replaced after its sync counts as never synced
        "notsynced" => reachable && !it.subs.is_empty() && it.synced.as_ref().map(|y| y["changed"] == true).unwrap_or(true),
        "synced" => it.synced.is_some(),
        "builtin" => it.embedded.as_ref().map(|e| !e.is_empty()).unwrap_or(false),
        "languages" => it.audio.as_ref().map(|a| crate::library::sound_languages(a).iter().filter(|l| !l.is_empty()).count() > 1).unwrap_or(false),
        "active" => busy.contains(&it.id),
        "unmapped" => !reachable,
        _ => true,
    }
}

/// Which videos a filter matches: {"movies": [ids], "episodes": {show id: [ids]}}
async fn filter_items(Query(q): Query<HashMap<String, String>>, headers: HeaderMap) -> Response {
    blocking(move || {
        let f = q.get("f").cloned().unwrap_or_default();
        let busy: HashSet<String> = if f == "active" {
            JOBS.summary()["active"].as_array().into_iter().flatten().filter_map(|j| j["item_id"].as_str().map(String::from)).collect()
        } else {
            HashSet::new()
        };
        let lang = config::language();
        let d = LIBRARY.data.lock();
        let mut movies: Vec<&str> = d.movies.values().filter(|i| matches(&f, i, &lang, &busy)).map(|i| i.id.as_str()).collect();
        movies.sort_unstable();
        let mut eps: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
        for e in d.episodes.values().filter(|i| matches(&f, i, &lang, &busy)) {
            eps.entry(&e.series_id).or_default().push(&e.id);
        }
        eps.values_mut().for_each(|v| v.sort_unstable());
        cached_json(&headers, &json!({"movies": movies, "episodes": eps}))
    })
    .await
}

/// The queue's state for the page, asked for every second or two. The list of waiting videos can be huge, so it is
/// summed up per show; single videos are listed only for movies and for the shows open on the page (`open=id,id`),
/// and all of it only when it changed (`sig`).
async fn jobs_poll(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    Json(blocking(move || {
        let shown = auth::hex(&sha1_bytes(q.get("open").map(|o| o.as_str()).unwrap_or("").as_bytes())[..4]);
        let have = q.get("sig").and_then(|s| s.split_once(':')).filter(|s| s.1 == shown).and_then(|s| s.0.parse().ok());
        let mut s = JOBS.summary_since(have);
        s["sig"] = json!(format!("{}:{shown}", s["rev"]));
        s["tally"] = batch_tally(&s);
        let active = s["active"].take();
        if active.is_null() {
            s.as_object_mut().map(|o| o.remove("active")); // the page has it already
            return s;
        }
        let open: HashSet<&str> = q.get("open").map(|o| o.split(',').collect()).unwrap_or_default();
        let mut shows: std::collections::BTreeMap<&str, [u32; 3]> = Default::default();
        let mut items = Map::new();
        for j in active.as_array().into_iter().flatten() {
            let (show, item) = (j["series_id"].as_str().unwrap_or(""), j["item_id"].as_str().unwrap_or(""));
            let k = if j["status"] == "running" { 0 } else if j["stage"] == "On hold" { 2 } else { 1 };
            if !show.is_empty() {
                shows.entry(show).or_default()[k] += 1;
            }
            if show.is_empty() || k == 0 || open.contains(show) {
                items.insert(item.to_string(), json!(["running", "queued", "held"][k]));
            }
        }
        s["active"] = json!({"shows": shows, "items": items});
        s
    })
    .await)
}

async fn poster(UrlPath(id): UrlPath<String>) -> Res {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    let data = blocking(move || -> Option<Vec<u8>> {
        let file = paths::sub("posters").join(format!("{}.jpg", auth::hex(&sha1_bytes(id.as_bytes()))));
        if let Ok(b) = std::fs::read(&file) {
            return Some(b);
        }
        let b = Jellyfin::new().image(&id).ok()?;
        let _ = paths::write_atomic(&file, &b);
        Some(b)
    })
    .await
    // no picture: don't let the browser ask again for every redraw
    .ok_or_else(|| (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "max-age=600")]).into_response())?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "max-age=604800")], data).into_response())
}

/// The wide picture of a show or movie, for the top of its page.
async fn backdrop(UrlPath(id): UrlPath<String>) -> Res {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    let data = blocking(move || -> Option<Vec<u8>> {
        let file = paths::sub("posters").join(format!("{}-wide.jpg", auth::hex(&sha1_bytes(id.as_bytes()))));
        if let Ok(b) = std::fs::read(&file) {
            return Some(b);
        }
        let b = Jellyfin::new().picture(&id, "Backdrop", &[("maxWidth", "1920"), ("quality", "82")]).ok()?;
        let _ = paths::write_atomic(&file, &b);
        Some(b)
    })
    .await
    .ok_or_else(|| (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "max-age=600")]).into_response())?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "max-age=604800")], data).into_response())
}

/// A clip for the timing check. Phones ask for it in pieces, so parts of the file can be asked for.
async fn clip_file(UrlPath(name): UrlPath<String>, headers: HeaderMap) -> Response {
    let Some(data) = blocking(move || crate::clip::file(&name).and_then(|p| std::fs::read(p).ok())).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let len = data.len();
    let head = [(header::CONTENT_TYPE, "video/mp4".to_string()), (header::ACCEPT_RANGES, "bytes".into()), (header::CACHE_CONTROL, "private, max-age=3600".into())];
    match headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|r| part_of(r, len)) {
        Some((a, b)) => (StatusCode::PARTIAL_CONTENT, head, [(header::CONTENT_RANGE, format!("bytes {a}-{b}/{len}"))], data[a..=b].to_vec()).into_response(),
        None => (head, data).into_response(),
    }
}

/// "bytes=0-99" → (0, 99), within a file of `len` bytes.
fn part_of(range: &str, len: usize) -> Option<(usize, usize)> {
    let (a, b) = range.strip_prefix("bytes=")?.split_once('-')?;
    let last = len.checked_sub(1)?;
    let (a, b) = match (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
        (Ok(a), Ok(b)) => (a, b.min(last)),
        (Ok(a), Err(_)) => (a, last),
        (Err(_), Ok(n)) => (len.saturating_sub(n), last),
        _ => return None,
    };
    (a <= b).then_some((a, b))
}

/// One letter per episode, for the strips: o has a subtitle, n the same but its timing was never checked, p only a
/// picture subtitle, w needs a look, f failed, m missing, x not reachable.
fn letter(it: &crate::library::Item) -> char {
    use outcome::State::*;
    if it.path.is_none() || it.missing_on_disk {
        return 'x';
    }
    let (state, none) = (state_of(it), it.subs.is_empty() && it.pics.is_empty());
    match state {
        Some(Look) => 'w',
        Some(Failed) => 'f',
        _ if none => 'm',
        _ if it.subs.is_empty() => 'p',
        _ if it.synced.as_ref().map(|y| y["changed"] == true).unwrap_or(true) => 'n',
        _ => 'o',
    }
}

/// Every show as its seasons, each a word of letters, in the order of its episode list: {show: [[season, "oomo"]]}
async fn strips(headers: HeaderMap) -> Response {
    blocking(move || {
        let d = LIBRARY.data.lock();
        let mut out = Map::new();
        for s in d.series.values() {
            let mut seasons: Vec<(i64, String)> = vec![];
            for e in s.episodes.iter().filter_map(|e| d.episodes.get(e)) {
                match seasons.last_mut().filter(|x| x.0 == e.season) {
                    Some(x) => x.1.push(letter(e)),
                    None => seasons.push((e.season, letter(e).to_string())),
                }
            }
            out.insert(s.id.clone(), json!(seasons));
        }
        drop(d);
        cached_json(&headers, &Value::Object(out))
    })
    .await
}

/// What "Fix subtitles" does with a video: the job it needs, or why it needs none.
#[derive(PartialEq, Debug)]
enum Need {
    Job(&'static str),
    Fine,
    /// only a person can tell
    Look,
    Away,
}

fn need(it: &crate::library::Item) -> Need {
    match letter(it) {
        'x' => Need::Away,
        'w' => Need::Look,
        'o' if it.subs.iter().any(|s| crate::jobs::tosrt::wanted(std::path::Path::new(s))) => Need::Job("convert"),
        'o' => Need::Fine,
        _ => Need::Job("auto"),
    }
}

/// The job "Fix subtitles" would start for a video, if any.
pub fn job_needed(it: &crate::library::Item) -> Option<&'static str> {
    match need(it) {
        Need::Job(m) => Some(m),
        _ => None,
    }
}

/// Which languages the picked videos have inside. Ones whose tracks weren't read yet are read now, for a few seconds;
/// "unread" says how many are left (the page asks again).
async fn languages(Json(p): Json<Value>) -> Json<Value> {
    let ids: Vec<String> = p["ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    Json(blocking(move || {
        let items: Vec<crate::library::Item> = LIBRARY.expand(&ids).iter().filter_map(|id| LIBRARY.get(id)).filter(|i| i.path.is_some() && !i.missing_on_disk).collect();
        let todo: Vec<&crate::library::Item> = items.iter().filter(|i| i.audio.is_none()).collect();
        let (next, until) = (std::sync::atomic::AtomicUsize::new(0), std::time::Instant::now() + std::time::Duration::from_secs(3));
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| while std::time::Instant::now() < until {
                    let Some(it) = todo.get(next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)) else { break };
                    let path = it.path.as_deref().unwrap_or("");
                    let audio = PROBES.audio(path);
                    if audio.is_none() && !std::path::Path::new(path).exists() {
                        LIBRARY.update(&it.id, |i| i.missing_on_disk = true); // its drive is off: not "a video without sound"
                        continue;
                    }
                    let audio = audio.unwrap_or_default(); // unreadable: nothing to offer, and not asked again
                    let subs = PROBES.cached(path);
                    LIBRARY.update(&it.id, |i| {
                        i.audio = Some(audio);
                        if subs.is_some() {
                            i.embedded = subs;
                        }
                    });
                });
            }
        });
        let key = |t: &str| crate::library::lang_key(t);
        let (mut sound, mut subs): (Vec<Value>, Vec<Value>) = (vec![], vec![]);
        let count = |v: &mut Vec<Value>, k: &str, first: bool, only: bool| {
            let i = v.iter().position(|x| x["lang"] == k).unwrap_or_else(|| { v.push(json!({"lang": k, "videos": 0, "first": 0, "only": 0})); v.len() - 1 });
            for (f, on) in [("videos", true), ("first", first), ("only", only)] {
                v[i][f] = json!(v[i][f].as_u64().unwrap_or(0) + on as u64);
            }
        };
        let (mut n, mut unread) = (0, 0);
        // videos that have the same languages, counted together: the page can tell exactly how many a choice changes
        let mut alike: HashMap<(Vec<String>, Vec<String>, Vec<String>), u64> = HashMap::new();
        for it in items.iter().filter_map(|i| LIBRARY.get(&i.id)).filter(|i| !i.missing_on_disk) {
            let Some(audio) = &it.audio else { unread += 1; continue };
            n += 1;
            let l = crate::library::sound_languages(audio);
            for (i, k) in l.iter().enumerate() {
                count(&mut sound, k, i == 0, l.len() == 1);
            }
            let mut seen: Vec<String> = vec![];
            for k in it.embedded.iter().flatten().map(|s| key(&s.lang)) {
                if !seen.contains(&k) {
                    count(&mut subs, &k, false, false);
                    seen.push(k);
                }
            }
            seen.sort();
            // commentaries go with their language too, though they don't count as the sound
            let mut also: Vec<String> = audio.iter().filter(|a| a.extra).map(|a| key(&a.lang)).filter(|k| !l.contains(k)).collect();
            also.sort();
            also.dedup();
            *alike.entry((l, seen, also)).or_default() += 1;
        }
        for v in [&mut sound, &mut subs] {
            v.sort_by_key(|x| std::cmp::Reverse(x["videos"].as_u64()));
        }
        json!({"videos": n, "unread": unread, "sound": sound, "subtitles": subs, "mine": config::language(),
               "waiting": JOBS.waiting_languages(&items.iter().map(|i| i.id.clone()).collect()),
               "alike": alike.into_iter().map(|((s, t, a), n)| json!({"sound": s, "subtitles": t, "also": a, "n": n})).collect::<Vec<_>>()})
    })
    .await)
}

/// "Fix subtitles": every picked video gets what it needs, and what is fine already is left alone.
async fn fix(Json(p): Json<Value>) -> Json<Value> {
    let ids: Vec<String> = p["ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    Json(blocking(move || {
        let all = LIBRARY.expand(&ids);
        // what the app put on hold by itself starts now, as asked
        JOBS.drop_offers(&all.iter().filter(|id| LIBRARY.get(id).map(|it| matches!(need(&it), Need::Job(_))).unwrap_or(false)).cloned().collect());
        let busy = JOBS.busy_items();
        let (mut fine, mut look, mut away, mut waiting) = (0, 0, 0, 0);
        let (mut auto, mut convert): (Vec<String>, Vec<String>) = (vec![], vec![]);
        for id in all {
            let Some(it) = LIBRARY.get(&id) else { continue };
            match need(&it) {
                Need::Away => away += 1,
                Need::Look => look += 1,
                Need::Fine => fine += 1,
                Need::Job(_) if busy.contains(&id) => waiting += 1,
                Need::Job("convert") => convert.push(id),
                Need::Job(_) => auto.push(id),
            }
        }
        let added = JOBS.add(&auto, "auto") + JOBS.add(&convert, "convert");
        json!({"added": added, "fine": fine, "look": look, "away": away, "waiting": waiting})
    })
    .await)
}

pub fn sha1_bytes(b: &[u8]) -> Vec<u8> {
    use sha1::Digest;
    sha1::Sha1::digest(b).to_vec()
}

async fn item_files_api(UrlPath(id): UrlPath<String>) -> Res {
    blocking(move || {
        let it = LIBRARY.get(&id).ok_or_else(|| err(StatusCode::NOT_FOUND, "not found"))?;
        let lang = config::language();
        let files = it.path.as_deref().map(|p| item_files(p, &lang)).unwrap_or_default();
        let builtin = it.path.as_deref().and_then(|p| PROBES.get(p, false));
        if builtin.is_some() {
            let b = builtin.clone();
            LIBRARY.update(&id, |i| i.embedded = b);
        }
        let video = match &it.path {
            Some(p) => std::path::Path::new(p).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
            None => it.jf_path.rsplit(['/', '\\']).next().unwrap_or("").to_string(),
        };
        Ok(Json(json!({"id": id, "mapped": it.path.is_some(), "busy": JOBS.is_busy(&id), "files": files,
                       "builtin": builtin, "video": video, "synced": it.synced,
                       "outcome": outcome_of(&id, it.last.as_ref(), it.synced.as_ref()).map(|o| o.json()),
                       "last": it.last}))
        .into_response())
    })
    .await
}

async fn delete_item_file(UrlPath(id): UrlPath<String>, Query(q): Query<HashMap<String, String>>) -> Res {
    let q_id = id.clone();
    if blocking(move || JOBS.is_busy(&q_id)).await {
        return Err(err(StatusCode::CONFLICT, "This item is being processed — wait for it to finish"));
    }
    let name = q.get("name").cloned().unwrap_or_default();
    blocking(move || LIBRARY.delete_file(&id, &name))
        .await
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({"ok": true})).into_response())
}

async fn mark_synced(UrlPath(id): UrlPath<String>, Json(p): Json<Value>) -> Res {
    let on = p["synced"].as_bool().unwrap_or(true);
    blocking(move || LIBRARY.mark_synced(&id, on)).await.map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({"ok": true})).into_response())
}

async fn backups_count() -> Json<Value> {
    Json(blocking(|| {
        let files = LIBRARY.backup_files();
        let bytes: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
        json!({"count": files.len(), "bytes": bytes})
    })
    .await)
}

async fn job_running() -> bool {
    blocking(|| JOBS.counts()["running"].as_u64().unwrap_or(0) > 0).await
}

async fn backups_delete() -> Res {
    if job_running().await {
        return Err(err(StatusCode::CONFLICT, "Pause the queue and wait for the video it is working on"));
    }
    let removed = blocking(|| {
        LIBRARY.backup_files().iter().filter(|f| f.to_string_lossy().ends_with(".bak")).filter(|f| std::fs::remove_file(f).is_ok()).count()
    })
    .await;
    Ok(Json(json!({"removed": removed})).into_response())
}

async fn add_jobs(Json(p): Json<Value>) -> Res {
    let ids: Vec<String> = p["ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    let mode = p["mode"].as_str().unwrap_or("auto").to_string();
    if !crate::jobs::MODES.contains(&mode.as_str()) {
        return Err(err(StatusCode::BAD_REQUEST, "bad mode"));
    }
    // which languages: short names only
    let opts = if mode == "langs" {
        let list = |k: &str| p[k].as_array().into_iter().flatten().filter_map(|v| v.as_str()).filter(|l| !l.is_empty() && l.len() < 40).map(String::from).collect::<Vec<_>>();
        let (audio, subtitles) = (list("audio"), list("subtitles"));
        let first = p["first"].as_str().filter(|f| f.len() < 40).unwrap_or("").to_string();
        if audio.is_empty() && subtitles.is_empty() && first.is_empty() {
            return Err(err(StatusCode::BAD_REQUEST, "No language was picked"));
        }
        json!({"audio": audio, "subtitles": subtitles, "first": first})
    } else {
        Value::Null
    };
    let added = blocking(move || {
        // videos known to have none of those languages needn't wait in the queue to be told so
        let (mut all, language, langs) = (LIBRARY.expand(&ids), config::language(), crate::strip::Languages::from(&opts));
        if mode == "langs" {
            all.retain(|id| LIBRARY.get(id).map(|i| i.path.is_some() && !i.missing_on_disk).unwrap_or(false));
        }
        let ids: Vec<String> = if mode == "langs" {
            all.iter().filter(|id| LIBRARY.get(id).and_then(|it| crate::strip::languages_to_do(&it, &langs, &language)) != Some(false)).cloned().collect()
        } else { ids };
        let nothing = if mode == "langs" { all.len() - ids.len() } else { 0 };
        // A video waiting "on hold" (found automatically) counts as already queued, so pressing a button for it would
        // do nothing. What the user asks for now takes its place.
        let want: HashSet<String> = LIBRARY.expand(&ids).into_iter().collect();
        JOBS.drop_offers(&want);
        let added = JOBS.add_with(&ids, &mode, &opts);
        (added, nothing, if mode == "langs" { ids.len().saturating_sub(added) } else { 0 })
    })
    .await;
    Ok(Json(json!({"added": added.0, "nothing": added.1, "busy": added.2})).into_response())
}

/// How the current (or last) run went so far: its finished jobs summed up, and the show's name if it's all one show.
fn batch_tally(summary: &Value) -> Value {
    static LAST: parking_lot::Mutex<Option<(String, Value)>> = parking_lot::Mutex::new(None);
    let done = summary["batch"]["done"].as_u64().unwrap_or(0) as usize;
    if done == 0 {
        return json!({"parts": [], "total": 0});
    }
    // asked every second: only worked out again when a job finished
    let key = format!("{done}{}", summary["counts"]);
    if let Some((_, v)) = LAST.lock().as_ref().filter(|(k, _)| *k == key) {
        return v.clone();
    }
    let page = JOBS.page("finished", "all", 0, usize::MAX, false);
    let v = tally_of_run(page["items"].as_array().map(|a| a.as_slice()).unwrap_or(&[]), done);
    *LAST.lock() = Some((key, v.clone()));
    v
}

fn tally_of_run(finished: &[Value], done: usize) -> Value {
    let time = |j: &Value| j["finished"].as_str().unwrap_or("").to_string();
    // the times have no year: around New Year, January comes after December
    let (dec, jan) = (finished.iter().any(|j| time(j).starts_with("12-")), finished.iter().any(|j| time(j).starts_with("01-")));
    let mut jobs: Vec<&Value> = finished.iter().filter(|j| j["status"] != "cancelled" || !j["seconds"].is_null()).collect();
    jobs.sort_by_key(|j| { let t = time(j); std::cmp::Reverse((dec && jan && t.starts_with("01-"), t)) });
    jobs.truncate(done);
    let shows: HashSet<&str> = jobs.iter().map(|j| j["series"].as_str().unwrap_or("")).collect();
    let show = if shows.len() == 1 { shows.into_iter().next().filter(|s| !s.is_empty()) } else { None };
    json!({"parts": outcome::tally(jobs.iter().copied()), "total": jobs.len(), "show": show})
}

/// What the sync history itself has doubts about.
fn history_doubts() -> Vec<Value> {
    crate::history::HISTORY.audit()
}

/// Everything that needs a look, each with the reason: finished jobs and sync records that say so themselves, and
/// past syncs the history has doubts about.
fn needs_a_look() -> Vec<Value> {
    let busy = JOBS.busy_items();
    let d = LIBRARY.data.lock();
    let mut v: Vec<(String, i64, i64, Value)> = d.movies.values().chain(d.episodes.values())
        .filter(|i| state_of(i) == Some(outcome::State::Look))
        .filter_map(|i| {
            let o = outcome_of(&i.id, i.last.as_ref(), i.synced.as_ref())?;
            let ep = i.kind == "episode";
            let title = if ep { format!("S{:02}E{:02} · {}", i.season, i.episode, i.title) } else if i.year > 0 { format!("{} ({})", i.title, i.year) } else { i.title.clone() };
            let y = i.synced.clone().unwrap_or(Value::Null);
            let a = doubt(&i.id, i.synced.as_ref(), |d| (d.why.clone(), d.raw["can_undo"] == true, d.raw["undo_note"].clone()));
            let reason = a.as_ref().map(|a| a.0.clone())
                .unwrap_or_else(|| if o.why.is_empty() { o.label.clone() } else { format!("{}: {}", o.label, o.why) });
            // without a note from the history, the job itself says whether it can go back
            let can = a.as_ref().map(|a| a.1).unwrap_or(y["can_undo"] == true || y["how"] == "synced" || y["how"] == "deep");
            Some((if ep { i.series_title.clone() } else { i.title.clone() }, i.season, i.episode,
                  json!({"item_id": i.id, "title": title, "series": if ep { i.series_title.as_str() } else { "" }, "season": i.season,
                         "episode": i.episode, "series_id": i.series_id, "busy": busy.contains(&i.id), "has_sub": i.path.is_some() && !i.subs.is_empty(),
                         "reason": reason, "when": y["time"], "how": y["how"], "can_undo": can, "undo_note": a.map(|a| a.2)})))
        })
        .collect();
    v.sort_by(|a, b| (&a.0, a.1, a.2).cmp(&(&b.0, b.1, b.2)));
    v.into_iter().map(|x| x.3).collect()
}

async fn audit(headers: HeaderMap) -> Response {
    blocking(move || {
        let busy = refresh_doubts();
        cached_json(&headers, &json!({"items": needs_a_look(), "busy": busy}))
    })
    .await
}

/// "I looked, it's fine": off the list.
async fn mark_reviewed(UrlPath(id): UrlPath<String>) -> Res {
    blocking(move || {
        // "marked" records win over older results and doubts
        LIBRARY.mark_synced(&id, true)
    })
    .await.map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({"ok": true})).into_response())
}

async fn queue_page(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let section = q.get("section").cloned().unwrap_or_else(|| "waiting".into());
    let filter = q.get("filter").cloned().unwrap_or_else(|| "all".into());
    let offset = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
    let limit = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(100usize).min(500);
    let group = q.get("group").map(|v| v == "1").unwrap_or(false);
    // seasons opened on the page ("show|season,show|season"): only those come with their episodes
    let open = q.get("open").cloned().unwrap_or_default();
    Json(blocking(move || {
        let mut page = JOBS.page(&section, &filter, offset, limit, group);
        slim_page(&mut page, &open.split(',').collect());
        page
    })
    .await)
}

fn slim_page(page: &mut Value, open: &HashSet<&str>) {
    let label = |j: &mut Value| if j["status"] != "queued" { j["outcome"] = outcome::of_job(j).json(); };
    let grouped = page["grouped"] == true;
    for row in page["items"].as_array_mut().into_iter().flatten() {
        if !grouped {
            label(row);
            continue;
        }
        if row["movie"] == true {
            row["jobs"].as_array_mut().into_iter().flatten().for_each(label);
            continue;
        }
        // how many of a show's finished jobs failed or need a look, so it needn't be opened to find out
        let count = |jobs: &Value, want: &str| jobs.as_array().into_iter().flatten()
            .filter(|j| if want == "warn" { j["status"] == "done" && outcome::state_of_job(j) == outcome::State::Look } else if want == "later" { crate::jobs::tries_again(j) } else { j["status"] == want && !crate::jobs::tries_again(j) }).count();
        for k in ["warn", "failed", "later"] {
            row[k] = json!(count(&row["jobs"], k));
        }
        if row["jobs"][0]["status"] != "queued" {
            row["tally"] = json!(outcome::tally(row["jobs"].as_array().into_iter().flatten()));
        }
        row["jobs"] = json!([]);
        let g = row["group"].as_str().unwrap_or("").to_string();
        for se in row["seasons"].as_array_mut().into_iter().flatten() {
            for k in ["warn", "failed", "later"] {
                se[k] = json!(count(&se["jobs"], k));
            }
            if open.contains(format!("{g}|{}", se["season"]).as_str()) {
                se["jobs"].as_array_mut().into_iter().flatten().for_each(label);
            } else {
                se["jobs"] = json!([]);
            }
        }
    }
}

async fn job_detail(UrlPath(id): UrlPath<String>) -> Res {
    blocking(move || JOBS.job(&id)).await
        .map(|mut j| {
            j["outcome"] = outcome::of_job(&j).json();
            Json(j).into_response()
        })
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "no such job"))
}

async fn stats() -> Json<Value> {
    Json(blocking(stats_now).await)
}

fn stats_now() -> Value {
    let mut s = STATS.snapshot();
    let lib = {
        let d = LIBRARY.data.lock();
        let cover = |items: &mut dyn Iterator<Item = &crate::library::Item>| {
            let (mut total, mut mapped, mut with_subs) = (0, 0, 0);
            for i in items {
                total += 1;
                if i.path.is_some() {
                    mapped += 1;
                    if !i.subs.is_empty() || !i.pics.is_empty() {
                        with_subs += 1;
                    }
                }
            }
            json!({"total": total, "mapped": mapped, "with_subs": with_subs})
        };
        json!({"movies": cover(&mut d.movies.values()), "episodes": cover(&mut d.episodes.values())})
    };
    s["library"] = lib;
    s["queue"] = JOBS.counts();
    s
}

async fn save_settings(Json(p): Json<Map<String, Value>>) -> Res {
    blocking(move || config::save(&p)).await.map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(json!({"ok": true})).into_response())
}

/// Try the Jellyfin address and key on the page, without saving them. A blank key means the saved one.
async fn test_jellyfin(body: Bytes) -> Json<Value> {
    let b: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    Json(blocking(move || {
        let mut jf = Jellyfin::new();
        let saved = jf.url.clone();
        if let Some(u) = b["jellyfin_url"].as_str().map(str::trim).filter(|u| !u.is_empty()) {
            jf.url = u.trim_end_matches('/').to_string();
            if !jf.url.starts_with("http") {
                jf.url = format!("http://{}", jf.url);
            }
        }
        if !config::unchanged_secret("jellyfin_api_key", &b["jellyfin_api_key"]) {
            jf.key = b["jellyfin_api_key"].as_str().unwrap_or("").trim().to_string();
        } else if jf.url != saved {
            // the saved key only goes to the address it was saved with
            return json!({"ok": false, "message": "For another address, type the API key too"});
        }
        match jf.test() {
            Ok(m) => json!({"ok": true, "message": m}),
            Err(e) => {
                let t = e.to_string();
                let why = if t.contains("401") || t.contains("403") || t.contains("refused") { "Jellyfin answered, but it refused this API key".to_string() }
                    else if t.contains("error sending request") || t.contains("can't reach") { format!("Nothing answers at {}. Check the address, and that Jellyfin is running", jf.url) }
                    else { format!("Can't use this Jellyfin: {t}") };
                json!({"ok": false, "message": why})
            }
        }
    })
    .await)
}

/// How a source's answer to a test search should be read: (state, message).
fn read_answer(res: &Result<usize, String>, keyed: bool) -> (&'static str, String) {
    match res {
        Ok(0) if keyed => ("unsure", "Answered, but found nothing for a very well-known title. The key may be refused, or the site may be having trouble".into()),
        Ok(0) => ("unsure", "Answered, but found nothing for a very well-known title. The site may be having trouble".into()),
        Ok(n) => ("works", format!("Works ({n} result{} for a test search)", if *n == 1 { "" } else { "s" })),
        Err(e) => {
            let has = |c: &[&str]| c.iter().any(|c| e.contains(c));
            if has(&["HTTP 401", "HTTP 403", "refused"]) && keyed {
                ("key", "The site refused this key".into())
            } else if has(&["HTTP 429", "HTTP 402", "HTTP 406", "limit", "too many"]) {
                ("limit", "Limit reached. It works again later by itself".into())
            } else if has(&["HTTP 403"]) {
                ("down", "The site refused the request (HTTP 403)".into())
            } else if has(&["HTTP 5"]) {
                ("down", format!("The site is having trouble ({e})"))
            } else {
                ("down", format!("Can't be reached ({})", e.chars().take(100).collect::<String>()))
            }
        }
    }
}

/// One real, harmless search per source that's switched on (nothing is downloaded).
async fn check_sources() -> Json<Value> {
    static LAST: parking_lot::Mutex<Option<(std::time::Instant, String, Value)>> = parking_lot::Mutex::new(None);
    Json(blocking(|| {
        // pressed twice in a row with the same settings: the answer is still good
        let settings = serde_json::to_string(&config::all()).unwrap_or_default();
        let mut last = LAST.lock();
        if let Some((_, _, v)) = last.as_ref().filter(|(t, s, _)| t.elapsed().as_secs() < 15 && *s == settings) {
            return v.clone();
        }
        let movie = providers::Query { kind: "movie".into(), title: "The Matrix".into(), year: 1999, imdb: "tt0133093".into(), ..Default::default() };
        let episode = providers::Query { kind: "episode".into(), title: "Pilot".into(), series_title: "Breaking Bad".into(), series_imdb: "tt0903747".into(),
                                         series_tvdb: "81189".into(), season: 1, episode: 1, ..Default::default() };
        let quotas = STATS.snapshot()["quotas"].clone();
        let v: Vec<Value> = std::thread::scope(|s| {
            let running: Vec<_> = providers::PROVIDERS.iter().map(|p| {
                let (movie, episode, quotas) = (&movie, &episode, &quotas);
                s.spawn(move || {
                    let name = p.name();
                    let id = name.to_lowercase();
                    let keyed = config::FIELDS.iter().any(|f| f.0 == format!("{id}_api_key"));
                    let row = |state: &str, msg: &str| json!({"name": name, "state": state, "message": msg});
                    if !config::flag(&format!("use_{id}")) {
                        return row("off", "Switched off");
                    }
                    if !p.enabled() {
                        return row("nokey", "No API key yet, so this source isn't used");
                    }
                    let q = if name == "Gestdown" { episode } else { movie };
                    let res = p.search(q, &config::language(), "").map(|v| v.len()).map_err(|e| {
                        // the address in a network error holds the key
                        match e.downcast_ref::<reqwest::Error>() {
                            Some(r) if r.is_timeout() => "it didn't answer in time".to_string(),
                            Some(r) if r.status().is_some() => format!("HTTP {}", r.status().unwrap().as_u16()),
                            Some(_) => "no connection".to_string(),
                            None => e.to_string(),
                        }
                    });
                    let (state, msg) = read_answer(&res, keyed);
                    // a search can work while today's downloads are used up
                    if state == "unsure" || state == "works" {
                        let quota = &quotas[name];
                        let still = quota["reset"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t > chrono::Utc::now()).unwrap_or(false);
                        if quota["exhausted"] == true && still {
                            return row("limit", "Searching works, but today's downloads are used up");
                        }
                    }
                    row(state, &msg)
                })
            }).collect();
            running.into_iter().map(|h| h.join().unwrap_or_else(|_| json!({"name": "?", "state": "down", "message": "The check itself failed"}))).collect()
        });
        let v = json!({"sources": v});
        *last = Some((std::time::Instant::now(), settings, v.clone()));
        v
    })
    .await)
}

async fn update_check() -> Json<Value> {
    Json(blocking(updates::check).await)
}

/// Close and start again (also how a new captionarr.exe put in the folder takes over). A job that is running starts over.
async fn restart() -> Res {
    updates::restart().map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({"ok": true, "message": "Restarting — this page comes back in a few seconds"})).into_response())
}

async fn update_install() -> Res {
    // (a video that is being worked on starts over afterwards, like with a restart)
    blocking(updates::install).await.map_err(|e| err(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({"ok": true, "message": "Installing the update — Captionarr restarts in a few seconds"})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Item;
    use crate::probe::SubStream;

    #[test]
    fn only_home_names_without_a_sign_in() {
        for h in ["localhost:5895", "192.168.1.20:5895", "[::1]:5895", "mypc:5895", "mypc.local", "MYPC.lan:5895"] {
            assert!(home_host(h), "{h}");
        }
        for h in ["evil.example.com:5895", "192.168.1.1.evil.com", "captionarr.net"] {
            assert!(!home_host(h), "{h}");
        }
    }

    #[test]
    fn filters() {
        let none = HashSet::new();
        let pgs = SubStream { index: 2, codec: "hdmv_pgs_subtitle".into(), kind: "image".into(), lang: "eng".into(), title: String::new(), forced: false, sdh: false, commentary: false };
        let it = Item { id: "a".into(), path: Some("/x/a.mkv".into()), ..Default::default() };
        let ok = |i: &Item, f: &str| matches(f, i, "en", &none);
        assert!(ok(&it, "missing") && !ok(&it, "has") && !ok(&it, "notsynced") && !ok(&it, "picture"));
        let pic = Item { embedded: Some(vec![pgs.clone()]), ..it.clone() };
        assert!(ok(&pic, "picture") && ok(&pic, "missing"));
        let both = Item { embedded: Some(vec![pgs, SubStream { index: 3, codec: "subrip".into(), kind: "text".into(), lang: "eng".into(), title: String::new(), forced: false, sdh: false, commentary: false }]), ..it.clone() };
        assert!(!ok(&both, "picture"));
        let sub = Item { subs: vec!["a.en.srt".into()], ..it.clone() };
        assert!(ok(&sub, "has") && ok(&sub, "notsynced") && !ok(&sub, "missing"));
        let done = Item { synced: Some(json!({"how": "checked", "time": "2026-12-24 20:00", "changed": false,
            "info": "left as is — a +40s shift only moved speech match 45% → 49%, too little to trust"})), ..sub.clone() };
        assert!(ok(&done, "look") && !ok(&done, "notsynced"));
        let replaced = Item { synced: Some(json!({"how": "synced", "time": "2026-12-24 20:00", "changed": true, "info": ""})), ..sub };
        assert!(ok(&replaced, "notsynced") && !ok(&replaced, "look"));
        assert!(ok(&Item::default(), "unmapped") && !ok(&Item::default(), "missing"));
    }

    #[test]
    fn fixing_leaves_what_is_fine_alone() {
        let base = Item { path: Some("/x/a.mkv".into()), ..Default::default() };
        let sub = |n: &str, how: &str, info: &str| Item { subs: vec![n.into()], synced: Some(json!({"how": how, "time": "2026-12-24 20:00", "changed": false, "info": info})), ..base.clone() };
        assert_eq!((letter(&base), need(&base)), ('m', Need::Job("auto")));
        assert_eq!(need(&sub("a.en.srt", "picture", "read from the picture subtitle")), Need::Fine);
        assert_eq!(need(&sub("a.en.srt", "synced", "shifted +2.00s, speech match 30% → 67%")), Need::Fine);
        assert_eq!(need(&sub("a.en.srt", "synced", "shifted +2.00s, speech match 12% → 41% ⚠ low — check it")), Need::Look);
        assert_eq!(need(&sub("a.en.srt", "marked", "marked as synced by hand")), Need::Fine);
        assert_eq!(need(&Item { subs: vec!["a.en.srt".into()], ..base.clone() }), Need::Job("auto"), "never synced");
        let failed = Item { last: Some(json!({"ok": false, "message": "No subtitle found on any source", "time": "12-25 10:00"})), ..base.clone() };
        assert_eq!((letter(&failed), need(&failed)), ('f', Need::Job("auto")));
        assert_eq!(need(&Item::default()), Need::Away);
    }

    #[test]
    fn parts_of_a_clip() {
        assert_eq!(part_of("bytes=0-1", 100), Some((0, 1)));
        assert_eq!(part_of("bytes=50-", 100), Some((50, 99)));
        assert_eq!(part_of("bytes=-10", 100), Some((90, 99)));
        assert_eq!(part_of("bytes=0-999", 100), Some((0, 99)));
        assert_eq!(part_of("bytes=100-", 100), None);
        assert_eq!(part_of("bytes=0-", 0), None);
    }

    #[test]
    fn a_run_is_its_latest_jobs() {
        let j = |t: &str, show: &str, st: &str| json!({"status": st, "finished": t, "series": show, "seconds": 3, "message": "Synced: a.en.srt (shifted +1s)"});
        let all = [j("12-30 10:00:00", "Old", "failed"), j("01-01 00:10:00", "New", "done"), j("12-31 23:59:00", "New", "done")];
        let t = tally_of_run(&all, 2);
        assert_eq!((t["show"].as_str(), t["total"].as_u64(), t["parts"][0]["n"].as_u64()), (Some("New"), Some(2), Some(2)));
        assert_eq!(t["parts"].as_array().unwrap().len(), 1, "the older failure isn't part of this run");
    }

    #[test]
    fn a_doubt_is_about_one_sync() {
        let (id, d) = doubt_from(json!({"item_id": "doubt-test", "time": "2026-12-24 20:00", "reasons": ["moved +126s going only by the sound", "only a 45% match"]})).unwrap();
        assert_eq!(d.why, "Moved +126s going only by the sound; only a 45% match");
        *DOUBTS.lock() = Some(HashMap::from([(id.clone(), d)]));
        let y = |t: &str| json!({"how": "synced", "info": "shifted +126.0s, speech match 40% → 66%", "time": t, "changed": false});
        let state = |t: &str| outcome_of(&id, None, Some(&y(t))).unwrap().state;
        assert_eq!(state("2026-12-24 20:00"), outcome::State::Look);
        assert_eq!(state("2026-12-25 09:00"), outcome::State::Good, "synced again since");
    }

    #[test]
    fn source_answers() {
        assert_eq!(read_answer(&Ok(12), true).0, "works");
        assert_eq!(read_answer(&Ok(0), true).0, "unsure");
        assert_eq!(read_answer(&Err("HTTP 401".into()), true).0, "key");
        assert_eq!(read_answer(&Err("HTTP 429".into()), true).0, "limit");
        assert_eq!(read_answer(&Err("HTTP 403".into()), false).0, "down");
        assert_eq!(read_answer(&Err("HTTP 503".into()), false).0, "down");
        assert_eq!(read_answer(&Err("no connection".into()), false).0, "down");
    }

    #[test]
    fn closed_seasons_come_without_their_episodes() {
        let j = |s: &str, warn: bool| json!({"status": s, "warn": warn, "message": "Synced: a.en.srt (shifted +1s)"});
        let season = |n: i64, jobs: Vec<Value>| json!({"season": n, "count": jobs.len(), "jobs": jobs});
        let mut p = json!({"grouped": true, "items": [{"group": "s1", "movie": false, "count": 3, "jobs": [j("done", true), j("failed", false), j("done", false)],
            "seasons": [season(1, vec![j("done", true), j("failed", false)]), season(2, vec![j("done", false)])]}]});
        slim_page(&mut p, &HashSet::from(["s1|2"]));
        let g = &p["items"][0];
        assert_eq!((g["warn"].as_i64(), g["failed"].as_i64()), (Some(1), Some(1)));
        assert_eq!(g["jobs"].as_array().unwrap().len() + g["seasons"][0]["jobs"].as_array().unwrap().len(), 0);
        assert_eq!(g["seasons"][1]["jobs"][0]["outcome"]["state"], "good");
    }
}

//! Captionarr: find, sync and clean up subtitles for a Jellyfin library.
//! Runs a small web server (default port 5895) and, on Windows, a tray icon.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod answers;
mod autofind;
mod auth;
mod clip;
mod config;
mod deep;
mod engine;
mod glyphs;
mod history;
mod jellyfin;
mod jobs;
mod library;
mod mixed;
mod live;
mod ocr;
mod outcome;
mod paths;
mod pgs;
mod playback;
mod probe;
mod providers;
mod setup;
mod stats;
mod newcomers;
mod strip;
mod subs;
mod sync;
mod tools;
mod tosrt;
#[cfg(windows)]
mod tray;
mod updates;
mod web;
mod wordalign;
mod words;

use std::net::SocketAddr;
use std::time::Duration;

fn port() -> u16 {
    config::get("port").trim().parse().unwrap_or(5895)
}

pub fn local_url() -> String {
    format!("http://localhost:{}", port())
}

/// When this program was built (set by build.rs).
pub const BUILT: &str = env!("CAPTIONARR_BUILD_DATE");

/// Goes up with every build, so a newer program can tell that an older one is running.
pub fn build_number() -> u64 {
    env!("CAPTIONARR_BUILD_NUMBER").parse().unwrap_or(0)
}

/// Addresses other devices on the home network can open, most likely one first. Nothing is sent: asking which
/// of this computer's own addresses would be used to reach another one is enough.
pub fn lan_urls() -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for target in ["8.8.8.8:80", "192.168.1.1:80", "10.0.0.1:80", "172.16.0.1:80"] {
        let ip = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect(target).and_then(|()| s.local_addr())).map(|a| a.ip());
        if let Ok(std::net::IpAddr::V4(ip)) = ip {
            let url = format!("http://{ip}:{}", port());
            if ip.is_private() && !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

/// Is the program on our port Captionarr? (its /health says so) Returns its build number; 0 for one too old to say.
fn captionarr_answers() -> Option<u64> {
    reqwest::blocking::Client::builder().timeout(Duration::from_secs(3)).build().ok()
        .and_then(|c| c.get(format!("{}/health", local_url())).send().ok())
        .and_then(|r| r.json::<serde_json::Value>().ok())
        .filter(|v| v["ok"] == true)
        .map(|v| v["build"].as_u64().unwrap_or(0))
}

/// Close the older Captionarr that holds our port, with the helper programs it started. The queue is on disk, so this
/// copy carries on with it. Only a program named like Captionarr is ever closed.
fn close_older_copy() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let run = |p: &str, a: &[&str]| tools::command(p).args(a).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let Some(pid) = listener_pid(&run("netstat", &["-ano", "-p", "TCP"]), port()) else { return false };
    let who = run("tasklist", &["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]);
    if pid == std::process::id() || !who.trim_start().to_lowercase().starts_with("\"captionarr") {
        tracing::warn!("an older Captionarr is running, but it couldn't be told which program that is");
        return false;
    }
    tracing::info!("closing the older Captionarr (process {pid}) and taking over");
    let done = tools::command("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).status().map(|s| s.success()).unwrap_or(false);
    done
}

/// The process listening on a port, from `netstat -ano`. (The state's name depends on the language of Windows; a
/// listener is the line whose other end is port 0.)
fn listener_pid(netstat: &str, port: u16) -> Option<u32> {
    netstat.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() >= 5 && f[1].ends_with(&format!(":{port}")) && f[2].ends_with(":0")).then(|| f[f.len() - 1].parse().ok()).flatten()
    })
}

/// Captionarr is already running: show its window. False when it has none (then the browser is opened).
fn show_running_copy() -> bool {
    reqwest::blocking::Client::builder().timeout(Duration::from_secs(3)).build().ok()
        .and_then(|c| c.post(format!("{}/show-window", local_url())).send().ok())
        .and_then(|r| r.json::<serde_json::Value>().ok())
        .map(|v| v["shown"] == true)
        .unwrap_or(false)
}

fn init_logging() {
    let path = paths::file("captionarr.log");
    // start a new log when it gets big, keeping the previous one
    if std::fs::metadata(&path).map(|m| m.len() > 5 << 20).unwrap_or(false) {
        let _ = std::fs::rename(&path, paths::file("captionarr.old.log"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path);
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    match file {
        Ok(f) if cfg!(windows) => tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::sync::Mutex::new(f)).init(),
        _ => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }
}

fn start_background_work() {
    // one-time import of the Docker version's sync history: put its config\jobs.json next to the program
    // as import-jobs.json
    let imp = paths::exe_dir().join("import-jobs.json");
    if imp.exists() {
        let n = history::HISTORY.import_docker_jobs(&imp);
        tracing::info!("imported {n} synced titles from {}", imp.display());
        let _ = std::fs::rename(&imp, imp.with_extension("json.imported"));
    }
    std::thread::spawn(|| {
        while let Err(e) = setup::ensure_ffmpeg() {
            tracing::warn!("{e}");
            if !cfg!(windows) {
                break;
            }
            std::thread::sleep(Duration::from_secs(120)); // no internet yet, maybe
        }
    });
    jobs::JOBS.start_worker();
    autofind::start();
    newcomers::start();
    library::LIBRARY.refresh_async();
    std::thread::spawn(|| loop {
        // re-read the library every 6 hours so new movies and episodes show up
        std::thread::sleep(Duration::from_secs(6 * 3600));
        library::LIBRARY.refresh_async();
    });
    updates::start_background();
}

async fn serve(listener: tokio::net::TcpListener) {
    let app = web::router().into_make_service_with_connect_info::<SocketAddr>();
    if let Err(e) = axum::serve(listener, app).await {
        tracing::error!("web server stopped: {e}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|a| a == "hash-password").unwrap_or(false) {
        let pw = args.get(2).cloned().unwrap_or_else(|| {
            eprint!("Password: ");
            let mut s = String::new();
            let _ = std::io::stdin().read_line(&mut s);
            s.trim_end_matches(['\r', '\n']).to_string()
        });
        println!("Put this line in .env (and remove CAPTIONARR_PASSWORD):\nCAPTIONARR_PASSWORD_HASH={}", auth::make_hash(&pw));
        return;
    }
    if args.get(1).map(|a| a == "--version").unwrap_or(false) {
        println!("Captionarr {} ({BUILT})", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.get(1).map(|a| a == "check-sync").unwrap_or(false) && args.len() >= 4 {
        // diagnostics: captionarr check-sync VIDEO SUBTITLE [OUT] — quick sync of one file, printed
        std::process::exit(check_sync(&args[2], &args[3], args.get(4)));
    }
    if args.len() == 3 && args[1] == "to-srt" {
        match subs::read_file(std::path::Path::new(&args[2])).map_err(|e| e.to_string()).and_then(|f| tosrt::convert(&f)) {
            Ok((t, r)) => { eprintln!("{r:?}"); print!("{t}"); std::process::exit(0) }
            Err(e) => { eprintln!("{e}"); std::process::exit(1) }
        }
    }
    if args.get(1).map(|a| a == "ocr").unwrap_or(false) && args.len() >= 3 {
        // diagnostics: captionarr ocr FILE.sup — convert a Blu-ray picture subtitle and print the SRT + report
        let data = std::fs::read(&args[2]).unwrap_or_default();
        match ocr::convert(&data, &|| None, &|s| eprintln!("{s}"), &|| false) {
            Ok((srt, r)) => {
                print!("{srt}");
                eprintln!("OK: {} lines; fixed {:?}; names {:?}", r.lines, r.fixed, r.names);
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("REJECTED: {e}");
                std::process::exit(1);
            }
        }
    }
    config::load_env();
    init_logging();
    tools::lower_own_priority();
    tracing::info!("Captionarr {} ({BUILT}) starting, data folder {}", env!("CARGO_PKG_VERSION"), paths::data_dir().display());
    if auth::enabled() {
        tracing::info!("sign-in required (user {})", auth::username());
    } else {
        tracing::warn!("NO LOGIN: anyone who can reach this port can use Captionarr. Set CAPTIONARR_USERNAME and CAPTIONARR_PASSWORD in .env to require one.");
    }

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    let addr = SocketAddr::from(([0, 0, 0, 0], port()));
    // right after an update the old copy may still be closing: give it a moment to let go of the port
    let after_update = args.iter().any(|a| a == "--after-update");
    let mut patience = Duration::from_secs(if after_update { 20 } else { 0 });
    let mut tried = false;
    let t0 = std::time::Instant::now();
    let listener = loop {
        match rt.block_on(tokio::net::TcpListener::bind(addr)) {
            Ok(l) => break l,
            Err(_) if t0.elapsed() < patience => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => {
                let running = captionarr_answers();
                if !tried && running.map(|b| b < build_number()).unwrap_or(false) {
                    tried = true;
                    if close_older_copy() {
                        patience = t0.elapsed() + Duration::from_secs(15);
                        continue;
                    }
                }
                if running.is_some() {
                    tracing::info!("Captionarr is already running — showing that one");
                    if !show_running_copy() {
                        let _ = open::that(local_url());
                    }
                } else {
                    tracing::error!("can't use port {}: {e}. Another program is using it. Close that program, or give Captionarr \
                                     another port with a line like CAPTIONARR_PORT=5896 in the .env file next to the program.", port());
                    let _ = open::that(paths::file("captionarr.log")); // the only place that can tell the user why nothing opens
                }
                return;
            }
        }
    };
    start_background_work();
    tracing::info!("open on this computer: {}", local_url());
    match lan_urls() {
        v if v.is_empty() => tracing::info!("no home-network address found, so phones can't open Captionarr right now"),
        v => tracing::info!("open on your phone (same Wi-Fi): {}", v.join(" or ")),
    }
    #[allow(unused_variables)]
    let no_tray = args.iter().any(|a| a == "--no-tray");
    let minimized = args.iter().any(|a| a == "--minimized");

    #[cfg(not(windows))]
    let _ = minimized;
    #[cfg(windows)]
    if !no_tray {
        std::thread::spawn(move || rt.block_on(serve(listener)));
        tray::run(minimized); // the app window + tray icon; ends when the user picks Quit
        return;
    }
    rt.block_on(async move {
        tokio::select! {
            _ = serve(listener) => {}
            _ = tokio::signal::ctrl_c() => tracing::info!("stopping"),
        }
    });
}

fn check_sync(video: &str, sub: &str, out: Option<&String>) -> i32 {
    let t0 = std::time::Instant::now();
    let speech = match engine::speech(video, "en", &|_| {}) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let file = match subs::read_file(std::path::Path::new(sub)) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let spans = file.spans();
    let t_vad = t0.elapsed().as_secs_f64();
    let (shift, ratio) = engine::best_shift(&speech, &spans, 180_000);
    let mut single = file.clone();
    single.scale(ratio);
    single.shift(shift);
    let shifts = engine::split_shifts(&speech, &spans);
    let split = engine::apply_split(&file, &shifts);
    println!("lines {} | speech {:.0}% of audio | audio read in {:.1}s, total {:.1}s",
             spans.len(), 100.0 * speech.iter().map(|&x| x as f64).sum::<f64>() / speech.len() as f64, t_vad, t0.elapsed().as_secs_f64());
    println!("before {:.1}% | single shift {:+.2}s ratio {:.4} -> {:.1}% | split {} sections -> {:.1}% (overlaps {} -> {})",
             engine::match_pct(&speech, &spans), shift as f64 / 1000.0, ratio, engine::match_pct(&speech, &single.spans()),
             engine::sections(&shifts).len(), engine::match_pct(&speech, &split.spans()), file.overlaps(), split.overlaps());
    if let Some(o) = out {
        let _ = std::fs::write(o, single.write(&|_| true));
    }
    0
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_listener() {
        let t = "\r\n  Proto  Local Address          Foreign Address        State           PID\r\n  TCP    127.0.0.1:52110        127.0.0.1:5896         ESTABLISHED     77\r\n  TCP    0.0.0.0:15896          0.0.0.0:0              LISTENING       5\r\n  TCP    127.0.0.1:5896         127.0.0.1:52110        ESTABLISHED     34096\r\n  TCP    0.0.0.0:5896           0.0.0.0:0              ABHÖREN         34096\r\n";
        assert_eq!(super::listener_pid(t, 5896), Some(34096));
        assert_eq!(super::listener_pid(t, 80), None);
    }
}

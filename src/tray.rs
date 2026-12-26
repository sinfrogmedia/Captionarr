//! Windows: the app window (the Captionarr page in its own window, using Windows' built-in WebView2) and the
//! tray icon. The web server keeps running for phones and other computers; closing the window only hides
//! Captionarr to the tray.
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, TrayIconBuilder, TrayIconEvent};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};

/// Set (from the web server) to bring the window up, e.g. when Captionarr is started a second time.
pub static SHOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// False when running without the tray (--no-tray): there is no window to show then.
pub static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn autostart_enabled() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>("Captionarr"))
        .is_ok()
}

fn set_autostart(on: bool) {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    if let Ok((key, _)) = hkcu.create_subkey(RUN_KEY) {
        if on {
            if let Ok(exe) = std::env::current_exe() {
                // started with Windows: stay in the tray instead of opening the window
                let _ = key.set_value("Captionarr", &format!("\"{}\" --minimized", exe.display()));
            }
        } else {
            let _ = key.delete_value("Captionarr");
        }
    }
}

fn rgba(size: u32) -> (Vec<u8>, u32, u32) {
    let img = image::load_from_memory(include_bytes!("../ui/icon-192.png"))
        .expect("icon")
        .resize(size, size, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (w, h) = img.dimensions();
    (img.into_raw(), w, h)
}

struct AppWindow {
    window: Window,
    _webview: WebView,
}

/// Where the window was last (in the data folder), so it opens there again, on the same screen.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, PartialEq)]
struct Place { x: i32, y: i32, w: u32, h: u32, max: bool }

fn place_file() -> std::path::PathBuf {
    crate::paths::file("window.json")
}

fn place_of(w: &Window, before: Option<Place>) -> Option<Place> {
    if w.is_minimized() || !w.is_visible() {
        return None;
    }
    let (p, s) = (w.outer_position().ok()?, w.inner_size());
    match before {
        // while maximized, keep the normal size for when it's made smaller again, but note the screen it's on
        Some(b) if w.is_maximized() => Some(Place { x: p.x + 16, y: p.y + 16, max: true, ..b }),
        _ => Some(Place { x: p.x, y: p.y, w: s.width, h: s.height, max: w.is_maximized() }),
    }
}

/// The saved place, if it's still on a screen that is there.
fn saved_place(target: &EventLoopWindowTarget<()>) -> Option<Place> {
    let p: Place = serde_json::from_slice(&std::fs::read(place_file()).ok()?).ok()?;
    let on = target.available_monitors().any(|m| {
        let (a, s) = (m.position(), m.size());
        p.x + 100 < a.x + s.width as i32 && p.x + p.w as i32 - 100 > a.x && p.y >= a.y - 20 && p.y + 60 < a.y + s.height as i32
    });
    (on && p.w >= 300 && p.h >= 300).then_some(p)
}

fn open_window(target: &EventLoopWindowTarget<()>, ctx: &mut WebContext) -> Option<AppWindow> {
    let (px, w, h) = rgba(64);
    let window = WindowBuilder::new()
        .with_title("Captionarr")
        .with_inner_size(LogicalSize::new(1280.0, 860.0))
        .with_min_inner_size(LogicalSize::new(380.0, 500.0))
        .with_window_icon(tao::window::Icon::from_rgba(px, w, h).ok())
        .build(target)
        .ok()?;
    if let Some(p) = saved_place(target) {
        window.set_outer_position(tao::dpi::PhysicalPosition::new(p.x, p.y));
        window.set_inner_size(tao::dpi::PhysicalSize::new(p.w, p.h));
        window.set_maximized(p.max);
    }
    let webview = WebViewBuilder::new_with_web_context(ctx)
        .with_url(crate::local_url())
        // no white flash before the page is there
        .with_background_color((21, 16, 12, 255))
        // links that open a new window (e.g. subtitle sites) go to the normal browser
        .with_new_window_req_handler(|url, _| {
            let _ = open::that(url);
            NewWindowResponse::Deny
        })
        .build(&window);
    match webview {
        Ok(webview) => Some(AppWindow { window, _webview: webview }),
        Err(e) => {
            // no WebView2 on this PC (very old Windows 10): fall back to the browser
            tracing::warn!("couldn't open the app window ({e}) — opening the browser instead");
            let _ = open::that(crate::local_url());
            None
        }
    }
}

fn phone_label() -> String {
    match crate::lan_urls().first() {
        Some(u) => format!("On your phone: {}", u.trim_start_matches("http://")),
        None => "On your phone: not connected to a network".into(),
    }
}

pub fn run(start_minimized: bool) {
    let event_loop = EventLoopBuilder::new().build();
    let open = MenuItem::new("Open Captionarr", true, None);
    let browser = MenuItem::new("Open in browser", true, None);
    let phone = MenuItem::new(phone_label(), true, None);
    let start = CheckMenuItem::new("Start with Windows", true, autostart_enabled(), None);
    let folder = MenuItem::new("Open data folder", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    let _ = menu.append_items(&[&open, &browser, &phone, &PredefinedMenuItem::separator(), &start, &folder, &PredefinedMenuItem::separator(), &quit]);
    let (px, w, h) = rgba(64);
    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(format!("Captionarr {} — {}", env!("CARGO_PKG_VERSION"), crate::local_url()))
        .with_icon(tray_icon::Icon::from_rgba(px, w, h).expect("icon"))
        .with_menu_on_left_click(false)
        .build()
        .expect("tray icon");
    let ids = (open.id().clone(), browser.id().clone(), start.id().clone(), folder.id().clone(), quit.id().clone(), phone.id().clone());
    // the window keeps its own sign-in cookie and settings in the data folder
    let mut ctx = WebContext::new(Some(crate::paths::sub("webview")));
    let mut app: Option<AppWindow> = None;
    let mut first = !start_minimized;
    let mut looked = std::time::Instant::now();
    let mut label = phone_label();
    let mut place: Option<Place> = std::fs::read(place_file()).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let mut placed = std::time::Instant::now();
    ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);

    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(150));
        let mut show = std::mem::take(&mut first) | SHOW.swap(false, std::sync::atomic::Ordering::Relaxed);
        // the router may give this computer another address: keep the menu right
        if looked.elapsed() > std::time::Duration::from_secs(60) {
            looked = std::time::Instant::now();
            let now = phone_label();
            if now != label {
                phone.set_text(&now);
                label = now;
            }
        }
        if placed.elapsed() > std::time::Duration::from_secs(2) {
            placed = std::time::Instant::now();
            let now = app.as_ref().and_then(|a| place_of(&a.window, place));
            if now.is_some() && now != place {
                place = now;
                let _ = crate::paths::write_atomic(&place_file(), &serde_json::to_vec(&place).unwrap_or_default());
            }
        }
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, window_id, .. } = event {
            if app.as_ref().map(|a| a.window.id() == window_id).unwrap_or(false) {
                app = None; // back to the tray; the server keeps running
            }
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if ev.id == ids.0 {
                show = true;
            } else if ev.id == ids.1 {
                let _ = open::that(crate::local_url());
            } else if ev.id == ids.2 {
                set_autostart(start.is_checked());
            } else if ev.id == ids.3 {
                let _ = open::that(crate::paths::data_dir());
            } else if ev.id == ids.5 {
                // opens it here too: a quick check that the address works
                let _ = open::that(crate::lan_urls().first().cloned().unwrap_or_else(crate::local_url));
            } else if ev.id == ids.4 {
                *flow = ControlFlow::Exit;
                crate::jobs::wind_down();
                std::process::exit(0);
            }
        }
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } = ev {
                show = true;
            }
        }
        if show {
            match &app {
                Some(a) => {
                    a.window.set_visible(true);
                    a.window.set_minimized(false);
                    a.window.set_focus();
                }
                None => app = open_window(target, &mut ctx),
            }
        }
    });
}

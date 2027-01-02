//! `noesys app`: Noesys as a desktop app, like Claude Desktop. The web UI server
//! runs inside the process on 127.0.0.1 and a native window (WebView2 on
//! Windows) shows it. Closing the window quits the app. `noesys app --install`
//! adds Start Menu and desktop shortcuts. Without WebView2, on Linux and macOS,
//! the user's browser shows it, and its page has a Quit.

use crate::config::{self, Config};
use crate::router::Router;
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The app's own port, apart from `noesys serve`, so both can run at once.
pub const APP_PORT: u16 = 4142;

fn data_dir() -> PathBuf {
    config::home_dir().join("desktop")
}

/// Set where a browser shows the app: there, closing the page doesn't end it.
static CAN_QUIT: AtomicBool = AtomicBool::new(false);

/// May the page end this Noesys?
pub fn can_quit() -> bool {
    CAN_QUIT.load(Ordering::Relaxed)
}

/// End the app, once the page that asked for it has its answer.
pub fn quit() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        // Exiting doesn't run destructors: end the commands and MCP servers by hand.
        crate::tools::kill_all();
        std::process::exit(0);
    });
}

/// Held for as long as this data folder's app runs, so None means it is open
/// already. The system frees it when the app ends, however that happens.
fn lock(dir: &std::path::Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("app.lock")).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Bind the app's server. If this user's app is running, reuse its server (a
/// second window). Another user's Noesys or another program on the port is never
/// shown: then take any free port.
async fn listen(dir: &std::path::Path, preferred: u16) -> Result<(Option<tokio::net::TcpListener>, u16, Option<std::fs::File>)> {
    std::fs::create_dir_all(dir)?;
    let lock = lock(dir);
    let port_file = dir.join("port");
    if lock.is_none() {
        if let Some(port) = std::fs::read_to_string(&port_file).ok().and_then(|p| p.parse::<u16>().ok()) {
            let ours = async {
                let client = reqwest::Client::builder().no_proxy().build().ok()?;
                let r = client.get(format!("http://127.0.0.1:{port}/health")).timeout(std::time::Duration::from_secs(2)).send().await.ok()?;
                let v: serde_json::Value = r.json().await.ok()?;
                (v["app"] == "noesys").then_some(())
            };
            if ours.await.is_some() {
                return Ok((None, port, None));
            }
        }
    }
    let l = match tokio::net::TcpListener::bind(("127.0.0.1", preferred)).await {
        Ok(l) => l,
        Err(_) => tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?,
    };
    let port = l.local_addr()?.port();
    if lock.is_some() {
        std::fs::write(port_file, port.to_string())?;
    }
    Ok((Some(l), port, lock))
}

#[cfg(test)]
#[tokio::test]
async fn a_stranger_on_the_port_is_not_shown() {
    let dir = std::env::temp_dir().join(format!("noesys-test-app-{}", std::process::id()));
    // Somebody else's Noesys holds the preferred port and says it is Noesys.
    let other = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let taken = other.local_addr().unwrap().port();
    let health = axum::Router::new().route("/health", axum::routing::get(|| async { r#"{"app":"noesys"}"# }));
    tokio::spawn(async move { axum::serve(other, health).await });
    let (first, port, lock) = listen(&dir, taken).await.unwrap();
    assert!(first.is_some() && lock.is_some() && port != taken);
    // Our own app is shown again, on whatever port it got.
    let health = axum::Router::new().route("/health", axum::routing::get(|| async { r#"{"app":"noesys"}"# }));
    tokio::spawn(async move { axum::serve(first.unwrap(), health).await });
    let (second, again, _) = listen(&dir, taken).await.unwrap();
    assert!(second.is_none() && again == port);
    drop(lock);
    std::fs::remove_dir_all(dir).unwrap();
}

pub async fn run(config: Arc<Config>, router: Arc<Router>, cwd: PathBuf, explicit_config: Option<PathBuf>) -> Result<()> {
    let (listener, port, lock) = listen(&data_dir(), APP_PORT).await?;
    let url = format!("http://127.0.0.1:{port}/");
    if !cfg!(windows) && listener.is_none() {
        println!("Noesys is open already, at {url}");
        open_external(&url);
        return Ok(());
    }
    if let Some(listener) = listener {
        CAN_QUIT.store(!cfg!(windows), Ordering::Relaxed);
        let app = crate::server::build_app(config.clone(), router, cwd, explicit_config);
        crate::planner::reminders::start();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).tcp_nodelay(true).await {
                eprintln!("server stopped: {e}");
            }
        });
    }
    window::open(&url, config.serve.api_key.clone(), lock.is_some())
}

/// Is `url` a page of `origin` (scheme, host and port)? A plain prefix test would
/// also accept `http://127.0.0.1:41420` and `http://127.0.0.1:4142@evil.example`.
#[cfg_attr(not(windows), allow(dead_code))]
fn same_origin(url: &str, origin: &str) -> bool {
    url.strip_prefix(origin).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
}

#[cfg(test)]
#[test]
fn only_our_own_pages_stay_in_the_window() {
    let o = "http://127.0.0.1:4142";
    assert!(same_origin("http://127.0.0.1:4142/#/c/x", o) && same_origin(o, o));
    assert!(!same_origin("http://127.0.0.1:41420/", o));
    assert!(!same_origin("http://127.0.0.1:4142@evil.example/", o));
}

#[cfg(windows)]
mod window {
    use super::*;
    use serde::{Deserialize, Serialize};
    use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows};
    use tao::window::{Icon, Window, WindowBuilder};
    use crate::browser::{self, view};
    use std::rc::Rc;
    use wry::http::Request;
    use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

    /// Commands sent from the page's custom title bar through
    /// `window.ipc.postMessage(...)`; applied on the event loop, where the
    /// window handle lives.
    enum Chrome {
        Minimize,
        ToggleMaximize,
        Close,
        Drag,
        /// A reminder was clicked: come to the front and show this page ("#/planner").
        Show(String),
        /// Something for the built-in browser, and something from one of its tabs.
        Browser(browser::Ask),
        Tab(view::Told),
    }

    #[derive(Serialize, Deserialize)]
    struct Placement {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        maximized: bool,
    }

    fn placement_path() -> PathBuf {
        data_dir().join("window.json")
    }

    fn load_placement() -> Option<Placement> {
        std::fs::read_to_string(placement_path()).ok().and_then(|s| serde_json::from_str(&s).ok())
    }

    /// Remember where the window was, so the next launch opens in the same place.
    /// While maximized, keep the last restored geometry and only record the state.
    fn save_placement(window: &Window) {
        if window.is_minimized() {
            return;
        }
        let maximized = window.is_maximized();
        let p = if maximized {
            let prev = load_placement();
            let (x, y, width, height) = prev.map_or((0, 0, 1280, 840), |p| (p.x, p.y, p.width, p.height));
            Placement { x, y, width, height, maximized: true }
        } else {
            let pos = window.outer_position().unwrap_or(PhysicalPosition::new(0, 0));
            let size = window.inner_size();
            Placement { x: pos.x, y: pos.y, width: size.width, height: size.height, maximized: false }
        };
        let _ = std::fs::write(placement_path(), serde_json::to_vec(&p).unwrap_or_default());
    }

    /// Would a window there show enough of its top edge to be dragged? The screen
    /// it was on may be gone. Screens are (x, y, width, height).
    fn reachable(p: &Placement, screens: &[(i32, i32, u32, u32)]) -> bool {
        screens.iter().any(|&(x, y, width, height)| {
            let shared = p.x.saturating_add(p.width as i32).min(x + width as i32) - p.x.max(x);
            shared >= 100 && p.y >= y - 20 && p.y < y + height as i32 - 40
        })
    }

    #[cfg(test)]
    #[test]
    fn a_window_from_a_screen_that_is_gone_comes_back() {
        let screen = [(0, 0, 1920, 1080)];
        let at = |x, y| reachable(&Placement { x, y, width: 1280, height: 840, maximized: false }, &screen);
        assert!(at(100, 100) && at(-8, -8) && at(1700, 500));
        assert!(!at(2500, 100) && !at(100, 1200) && !at(-1900, 0) && !at(100, -600));
    }

    pub fn open_external(url: &str) {
        // Links to other sites open in the default browser, not inside the app.
        if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("rundll32.exe").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn();
        }
    }

    /// `first`: this window belongs to the Noesys that has the server. A second one has a
    /// browser too, but the assistant doesn't get to it, and its tabs are not kept.
    pub fn open(url: &str, token: Option<String>, first: bool) -> Result<()> {
        std::fs::create_dir_all(data_dir())?;
        let event_loop = EventLoopBuilder::<Chrome>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        let clicked = std::sync::Mutex::new(event_loop.create_proxy());
        crate::planner::reminders::on_click(move |to| {
            let _ = clicked.lock().unwrap_or_else(|e| e.into_inner()).send_event(Chrome::Show(to.to_string()));
        });
        // No native title bar: the page draws its own, inside the header. The
        // undecorated shadow keeps the Windows 11 shadow, rounded corners and
        // the resize borders, and tao keeps hit-testing the window edges.
        let mut wb = WindowBuilder::new()
            .with_title("Noesys")
            .with_decorations(false)
            .with_undecorated_shadow(true)
            .with_inner_size(LogicalSize::new(1280.0, 840.0))
            .with_min_inner_size(LogicalSize::new(420.0, 360.0))
            .with_window_icon(Icon::from_resource(1, None).ok());
        let saved = load_placement();
        let start_maximized = matches!(&saved, Some(p) if p.maximized);
        if let Some(p) = &saved {
            if p.width >= 300 && p.height >= 300 {
                wb = wb.with_inner_size(PhysicalSize::new(p.width, p.height));
                let screens: Vec<_> = event_loop.available_monitors().map(|m| (m.position().x, m.position().y, m.size().width, m.size().height)).collect();
                if reachable(p, &screens) {
                    wb = wb.with_position(PhysicalPosition::new(p.x, p.y));
                }
            }
            wb = wb.with_maximized(p.maximized);
        }
        let window = wb.build(&event_loop).context("could not open the window")?;

        // WebView2 keeps its profile (localStorage, cache) here, not next to the exe.
        let mut web_context = WebContext::new(Some(data_dir().join("webview")));
        let origin = url.trim_end_matches('/').to_string();
        let nav_origin = origin.clone();
        let mut init = format!("window.__NOESYS_DESKTOP__ = window.__NOESYS_BROWSER__ = true; window.__NOESYS_WINDOW_MAXIMIZED__ = {start_maximized};");
        if let Some(t) = token {
            // The server needs serve.api_key: hand it to the page.
            init.push_str(&format!("try{{localStorage.setItem('noesys.token', {});}}catch(e){{}}", serde_json::to_string(&t)?));
        }
        let webview = WebViewBuilder::new_with_web_context(&mut web_context)
            .with_url(url)
            .with_initialization_script(&init)
            .with_devtools(cfg!(debug_assertions))
            .with_browser_accelerator_keys(false)
            .with_ipc_handler(move |req: Request<String>| {
                let cmd = match req.body().trim() {
                    "minimize" => Chrome::Minimize,
                    "toggle-maximize" => Chrome::ToggleMaximize,
                    "close" => Chrome::Close,
                    "drag" => Chrome::Drag,
                    other => match serde_json::from_str(other) {
                        Ok(wish) => Chrome::Browser(browser::Ask::Page(wish)),
                        Err(_) => return,
                    },
                };
                let _ = proxy.send_event(cmd);
            })
            .with_navigation_handler(move |u: String| {
                if same_origin(&u, &nav_origin) || u.starts_with("about:") || u.starts_with("data:") || u.starts_with("blob:") {
                    true
                } else {
                    open_external(&u);
                    false
                }
            })
            .with_new_window_req_handler(move |u: String, _features| {
                open_external(&u);
                wry::NewWindowResponse::Deny
            })
            .build(&window)
            .context("could not start WebView2 (install the Microsoft Edge WebView2 Runtime)")?;

        let (window, webview) = (Rc::new(window), Rc::new(webview));
        let port = url.trim_end_matches('/').rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(APP_PORT);
        let told = event_loop.create_proxy();
        let mut tabs = view::Browser::new(window.clone(), webview.clone(), port, first, Rc::new(move |t| drop(told.send_event(Chrome::Tab(t)))));
        let asked = event_loop.create_proxy();
        browser::open_door(move |ask| drop(asked.send_event(Chrome::Browser(ask))));
        tokio::spawn(async {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                let _ = browser::ask(browser::Ask::Tick);
            }
        });

        let mut maximized = start_maximized;
        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            match event {
                Event::UserEvent(Chrome::Browser(ask)) => tabs.ask(ask),
                Event::UserEvent(Chrome::Tab(told)) => tabs.told(told),
                Event::WindowEvent { event: WindowEvent::Moved(_), .. } => tabs.moved(),
                Event::UserEvent(Chrome::Minimize) => window.set_minimized(true),
                Event::UserEvent(Chrome::ToggleMaximize) => window.set_maximized(!window.is_maximized()),
                Event::UserEvent(Chrome::Drag) => {
                    let _ = window.drag_window();
                }
                Event::UserEvent(Chrome::Show(to)) => {
                    // It is in the app's page, whatever had the keyboard before.
                    tabs.focus_page();
                    window.set_minimized(false);
                    window.set_focus();
                    let _ = webview.evaluate_script(&format!("location.hash = {};", serde_json::Value::from(to)));
                }
                Event::UserEvent(Chrome::Close)
                | Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                    save_placement(&window);
                    tabs.end();
                    // Exiting doesn't run destructors: end the commands and MCP servers by hand.
                    crate::tools::kill_all();
                    *control_flow = ControlFlow::Exit;
                }
                // Maximizing can also come from the OS (snap, Win+Up, taskbar
                // button): keep the page's Maximize/Restore icon in sync.
                Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                    tabs.resized();
                    let now = window.is_maximized();
                    if now != maximized {
                        maximized = now;
                        let _ = webview.evaluate_script(&format!(
                            "window.__noesysWindowState && window.__noesysWindowState({now});"
                        ));
                    }
                }
                _ => {}
            }
        });
    }
}

/// Elsewhere the user's browser shows the app.
#[cfg(not(windows))]
mod window {
    use super::*;

    pub fn open_external(url: &str) {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let mut cmd = std::process::Command::new(program);
        // A group of its own: Ctrl+C in the terminal ends Noesys, not the browser.
        cmd.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        if let Ok(mut child) = cmd.spawn() {
            std::thread::spawn(move || child.wait());
        }
    }

    pub fn open(url: &str, _token: Option<String>, _first: bool) -> Result<()> {
        println!("Noesys is open at {url} (Ctrl+C here quits it)");
        open_external(url);
        loop {
            std::thread::park();
        }
    }
}

pub use window::open_external;

/// Show a fatal error: the app has no console to print it to.
pub fn report_error(msg: &str) {
    let _ = std::fs::create_dir_all(data_dir());
    let log = data_dir().join("error.log");
    let _ = std::fs::write(&log, msg);
    // Started from the menu: the user's text editor shows it.
    #[cfg(not(windows))]
    if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        open_external(&log.to_string_lossy());
    }
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
        }
        let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        unsafe { MessageBoxW(0, w(&format!("Noesys could not start:\n\n{msg}")).as_ptr(), w("Noesys").as_ptr(), 0x10) };
    }
}

/// Start Menu and desktop shortcuts to noesys-desktop.exe.
pub fn install_shortcuts() -> Result<Vec<PathBuf>> {
    if !cfg!(windows) {
        bail!("shortcuts are only made on Windows");
    }
    let exe = std::env::current_exe()?;
    let launcher = exe.with_file_name("noesys-desktop.exe");
    if !launcher.is_file() {
        bail!("{} is missing; build it with build.ps1", launcher.display());
    }
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).context("APPDATA is not set")?;
    let mut links = vec![appdata.join(r"Microsoft\Windows\Start Menu\Programs\Noesys.lnk")];
    if let Some(desktop) = dirs::desktop_dir() {
        links.push(desktop.join("Noesys.lnk"));
    }
    for link in &links {
        let q = |p: &std::path::Path| p.display().to_string().replace('\'', "''");
        let script = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; $s.WorkingDirectory='{}'; $s.IconLocation='{},0'; $s.Description='Noesys'; $s.Save()",
            q(link),
            q(&launcher),
            q(&dirs::home_dir().unwrap_or_default()),
            q(&exe)
        );
        let st = std::process::Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &script]).status()?;
        if !st.success() {
            bail!("could not create {}", link.display());
        }
    }
    Ok(links)
}

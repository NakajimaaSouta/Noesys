//! `lumen app`: Lumen as a desktop app, like Claude Desktop. The web UI server
//! runs inside the process on 127.0.0.1 and a native window (WebView2 on
//! Windows) shows it. Closing the window quits the app. `lumen app --install`
//! adds Start Menu and desktop shortcuts.

use crate::config::{self, Config};
use crate::router::Router;
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::sync::Arc;

/// The app's own port, apart from `lumen serve`, so both can run at once.
pub const APP_PORT: u16 = 4142;

fn data_dir() -> PathBuf {
    config::home_dir().join("desktop")
}

/// Bind the app's server. If another Lumen app already serves the port, reuse it
/// (a second window); if something else holds it, take any free port.
async fn listen() -> Result<(Option<tokio::net::TcpListener>, u16)> {
    match tokio::net::TcpListener::bind(("127.0.0.1", APP_PORT)).await {
        Ok(l) => Ok((Some(l), APP_PORT)),
        Err(_) => {
            let url = format!("http://127.0.0.1:{APP_PORT}/health");
            let ours = async {
                let r = reqwest::Client::new().get(&url).timeout(std::time::Duration::from_secs(2)).send().await.ok()?;
                let v: serde_json::Value = r.json().await.ok()?;
                (v["app"] == "lumen").then_some(())
            };
            if ours.await.is_some() {
                return Ok((None, APP_PORT));
            }
            let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
            let port = l.local_addr()?.port();
            Ok((Some(l), port))
        }
    }
}

pub async fn run(config: Arc<Config>, router: Arc<Router>, cwd: PathBuf, explicit_config: Option<PathBuf>) -> Result<()> {
    let (listener, port) = listen().await?;
    if let Some(listener) = listener {
        let app = crate::server::build_app(config.clone(), router, cwd, explicit_config);
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                eprintln!("server stopped: {e}");
            }
        });
    }
    let url = format!("http://127.0.0.1:{port}/");
    window::open(&url, config.serve.api_key.clone())
}

/// Is `url` a page of `origin` (scheme, host and port)? A plain prefix test would
/// also accept `http://127.0.0.1:41420` and `http://127.0.0.1:4142@evil.example`.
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
    use wry::http::Request;
    use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

    /// Commands sent from the page's custom title bar through
    /// `window.ipc.postMessage(...)`; applied on the event loop, where the
    /// window handle lives.
    #[derive(Debug, Clone, Copy)]
    enum Chrome {
        Minimize,
        ToggleMaximize,
        Close,
        Drag,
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

    fn open_external(url: &str) {
        // Links to other sites open in the default browser, not inside the app.
        if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("rundll32.exe").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn();
        }
    }

    pub fn open(url: &str, token: Option<String>) -> Result<()> {
        std::fs::create_dir_all(data_dir())?;
        let event_loop = EventLoopBuilder::<Chrome>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        // No native title bar: the page draws its own, inside the header. The
        // undecorated shadow keeps the Windows 11 shadow, rounded corners and
        // the resize borders, and tao keeps hit-testing the window edges.
        let mut wb = WindowBuilder::new()
            .with_title("Lumen")
            .with_decorations(false)
            .with_undecorated_shadow(true)
            .with_inner_size(LogicalSize::new(1280.0, 840.0))
            .with_min_inner_size(LogicalSize::new(420.0, 360.0))
            .with_window_icon(Icon::from_resource(1, None).ok());
        let saved = load_placement();
        let start_maximized = matches!(&saved, Some(p) if p.maximized);
        if let Some(p) = &saved {
            if p.width >= 300 && p.height >= 300 && p.x > -10_000 && p.y > -10_000 {
                wb = wb.with_inner_size(PhysicalSize::new(p.width, p.height)).with_position(PhysicalPosition::new(p.x, p.y));
            }
            wb = wb.with_maximized(p.maximized);
        }
        let window = wb.build(&event_loop).context("could not open the window")?;

        // WebView2 keeps its profile (localStorage, cache) here, not next to the exe.
        let mut web_context = WebContext::new(Some(data_dir().join("webview")));
        let origin = url.trim_end_matches('/').to_string();
        let nav_origin = origin.clone();
        let mut init = format!("window.__LUMEN_DESKTOP__ = true; window.__LUMEN_WINDOW_MAXIMIZED__ = {start_maximized};");
        if let Some(t) = token {
            // The server needs serve.api_key: hand it to the page.
            init.push_str(&format!("try{{localStorage.setItem('lumen.token', {});}}catch(e){{}}", serde_json::to_string(&t)?));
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
                    _ => return,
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

        let mut maximized = start_maximized;
        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            let _keep = &webview;
            match event {
                Event::UserEvent(Chrome::Minimize) => window.set_minimized(true),
                Event::UserEvent(Chrome::ToggleMaximize) => window.set_maximized(!window.is_maximized()),
                Event::UserEvent(Chrome::Drag) => {
                    let _ = window.drag_window();
                }
                Event::UserEvent(Chrome::Close)
                | Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                    save_placement(&window);
                    // Exiting doesn't run destructors: end the commands and MCP servers by hand.
                    crate::tools::kill_all();
                    *control_flow = ControlFlow::Exit;
                }
                // Maximizing can also come from the OS (snap, Win+Up, taskbar
                // button): keep the page's Maximize/Restore icon in sync.
                Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                    let now = window.is_maximized();
                    if now != maximized {
                        maximized = now;
                        let _ = webview.evaluate_script(&format!(
                            "window.__lumenWindowState && window.__lumenWindowState({now});"
                        ));
                    }
                }
                _ => {}
            }
        });
    }
}

#[cfg(not(windows))]
mod window {
    use super::*;

    pub fn open(url: &str, _token: Option<String>) -> Result<()> {
        println!("The desktop window is only built for Windows so far. Open {url} in a browser.");
        loop {
            std::thread::park();
        }
    }
}

/// Show a fatal error: the app has no console to print it to.
pub fn report_error(msg: &str) {
    let _ = std::fs::create_dir_all(data_dir());
    let _ = std::fs::write(data_dir().join("error.log"), msg);
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
        }
        let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        unsafe { MessageBoxW(0, w(&format!("Lumen could not start:\n\n{msg}")).as_ptr(), w("Lumen").as_ptr(), 0x10) };
    }
}

/// Start Menu and desktop shortcuts to lumen-desktop.exe.
pub fn install_shortcuts() -> Result<Vec<PathBuf>> {
    if !cfg!(windows) {
        bail!("shortcuts are only made on Windows");
    }
    let exe = std::env::current_exe()?;
    let launcher = exe.with_file_name("lumen-desktop.exe");
    if !launcher.is_file() {
        bail!("{} is missing; build it with build.ps1", launcher.display());
    }
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).context("APPDATA is not set")?;
    let mut links = vec![appdata.join(r"Microsoft\Windows\Start Menu\Programs\Lumen.lnk")];
    if let Some(desktop) = dirs::desktop_dir() {
        links.push(desktop.join("Lumen.lnk"));
    }
    for link in &links {
        let q = |p: &std::path::Path| p.display().to_string().replace('\'', "''");
        let script = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; $s.WorkingDirectory='{}'; $s.IconLocation='{},0'; $s.Description='Lumen'; $s.Save()",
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

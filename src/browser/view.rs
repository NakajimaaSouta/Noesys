//! The tabs: a WebView2 for each, in a small window of its own inside the app's window.
//!
//! The page (webui/browser) leaves room for the tab and says where that is. Web pages have
//! no way to Noesys: their views get no messages, no objects and no script of ours, and
//! they live in a folder of their own, apart from the app's view.
//!
//! All of this runs on the window's thread. WebView2 calls back whenever it likes, also in
//! the middle of a call of ours. So what it says is only noted (`Told`) and comes back
//! through the event loop, one after the other.

use super::address::{self, Rules};
use super::{reader, store, Answer, Ask, Event, Tab};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Fullscreen, Window};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::core::{w, Interface, Result as Win, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetFocus, GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_MBUTTON, VK_MENU, VK_OEM_3, VK_SHIFT};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use wry::WebViewExtWindows;

/// What a view had to say. Plain data only: what isn't plain waits in `Arrived`.
#[derive(Debug)]
pub enum Told {
    Arrived,
    /// Its address, title, sound or history is different.
    Changed(u32),
    /// The address changed, but not the page, as web apps do it.
    Moved(u32),
    Started { tab: u32, nav: u64, url: String },
    /// It isn't opened, and why.
    Refused { tab: u32, nav: u64, url: String, why: String },
    /// The new page replaces the old one.
    Drawn(u32),
    Ended { tab: u32, nav: u64, error: Option<i32>, status: i32 },
    IconChanged(u32),
    Icon(u32, Vec<u8>),
    Zoomed(u32),
    Fills(u32, bool),
    Closes(u32),
    /// The program behind it ended; `all`: behind every tab.
    Died { tab: u32, all: bool },
    Key(u32, &'static str),
    /// A tab has the keyboard.
    Focused(u32),
    /// The app's page has it.
    FocusedPage,
    /// The window has it, and nobody in it: it came back to the front, or the tab with the keyboard
    /// was put away.
    Keyboard,
    Downloads(u32),
    Picked(u32, Pick),
    /// What sites stored was deleted, or why it wasn't.
    Cleared(u32, Option<String>),
    Noted(u32, Event),
}

/// What was chosen in the menu of the right mouse button.
#[derive(Clone, Debug)]
pub enum Pick {
    Open(String),
    Search(String),
    Quote(String),
    Page,
}

/// What the page can ask for.
#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
enum Wish {
    /// The page was loaded and knows nothing yet.
    Hello,
    /// Where there is room for a tab. None: something else is shown there.
    Room { room: Option<Room> },
    Look { dark: bool, color: [u8; 3] },
    /// A new tab, with the start page unless there is something to open.
    New { #[serde(default)] text: String, #[serde(default)] behind: bool },
    /// Something was typed or chosen for a tab.
    Go { tab: u32, text: String },
    Select { tab: u32 },
    /// `sure`: also when something on the page isn't saved.
    Close { tab: u32, #[serde(default)] sure: bool },
    /// Something on the page isn't saved: the user has to say whether the tab may be closed.
    Unsaved { tab: u32 },
    /// Close all tabs but this one.
    Only { tab: u32 },
    Move { tab: u32, to: usize },
    Copy { tab: u32 },
    Reopen,
    Back { tab: u32 },
    Forward { tab: u32 },
    Reload { tab: u32, #[serde(default)] fresh: bool },
    Stop { tab: u32 },
    Mute { tab: u32, on: bool },
    Zoom { tab: u32, percent: u32 },
    Find { tab: u32 },
    Print { tab: u32 },
    Tools { tab: u32 },
    Downloads { tab: u32 },
    /// The keyboard goes to the page in the tab.
    Focus,
    /// The app's own page has the keyboard.
    Focused,
    /// A still picture of the tab, to show while a dialog lies over it.
    Freeze { tab: u32 },
    /// The page as a text or a picture, for the chat.
    Take { tab: u32, what: String, n: u32 },
    /// The assistant may no longer use the user's tab.
    Unlend { tab: u32 },
    /// Delete what sites stored since then (milliseconds).
    Clear { since: i64, n: u32 },
    /// The settings have changed.
    Settings,
}

/// Where the page left room for the tab, in pixels of the screen, and the rectangles in it
/// (x, y, width, height, radius) that something of the page lies over.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Room {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    #[serde(default)]
    holes: Vec<[i32; 5]>,
}

/// A tab in the file with the tabs of the last time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Kept {
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    active: bool,
}

/// Where a view is.
#[derive(Clone, PartialEq)]
enum At {
    /// In the room that the page left.
    Front(Room),
    /// Under the app's page. It is drawn as if it could be seen.
    Behind(i32, i32),
    /// All over the window: a video.
    All(i32, i32),
    Nowhere,
}

struct View {
    hwnd: HWND,
    controller: ICoreWebView2Controller,
    web: ICoreWebView2,
    at: At,
    /// What is listened to by the DevTools. They must be kept for that.
    ears: Vec<ICoreWebView2DevToolsProtocolEventReceiver>,
    /// The console is one of them.
    listens: bool,
}

/// What a view does as soon as it is there.
enum Then {
    Go(String),
    Window(Wanted),
    Call(&'static str, Value, Answer<Value>),
    Listen(Answer<()>),
    Clear(i64),
}

/// A page wants another window. It waits until it gets one.
struct Wanted {
    from: u32,
    url: String,
    by_user: bool,
    behind: bool,
    args: ICoreWebView2NewWindowRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

#[derive(Default)]
struct Arrived {
    env: Option<Win<ICoreWebView2Environment>>,
    views: Vec<(u32, HWND, Win<ICoreWebView2Controller>)>,
    windows: Vec<Wanted>,
}

/// How the assistant wants dialogs answered: yes or no, and the text for a prompt.
type Dialogs = Rc<RefCell<(bool, Option<String>)>>;

#[derive(Default)]
struct Page {
    tab: Tab,
    rules: Rules,
    view: Option<View>,
    /// A view is being made.
    coming: bool,
    then: Vec<Then>,
    icon: Option<String>,
    /// The same address with http, for when https has no answer.
    or: Option<String>,
    /// The page that was asked for, and that has not begun to load yet.
    wanted: Option<String>,
    /// The one that is loading or there; 0 when it has not begun yet.
    nav: u64,
    /// How many calls of the assistant are at work in it.
    hands: u32,
    dialogs: Dialogs,
    events: Vec<Event>,
    /// When it was last in front.
    seen: Option<Instant>,
    asleep: bool,
}

impl Page {
    /// Only the assistant uses it: no history, and by default cookies of its own.
    fn of_assistant(&self) -> bool {
        self.tab.chat.is_some() && !self.tab.lent
    }

    fn note(&mut self, event: Event) {
        self.events.push(event);
        if self.events.len() > 400 {
            self.events.drain(..100);
        }
    }
}

enum Env {
    Missing,
    Coming,
    There(ICoreWebView2Environment),
}

type Tell = Rc<dyn Fn(Told)>;

pub struct Browser {
    window: Rc<Window>,
    /// The app's own page.
    page: Rc<wry::WebView>,
    tell: Tell,
    arrived: Rc<RefCell<Arrived>>,
    runtime: tokio::runtime::Handle,
    /// The port of this Noesys.
    own: u16,
    env: Env,
    tabs: Vec<Page>,
    active: Option<u32>,
    last_id: u32,
    room: Option<Room>,
    /// For a tab that nobody looks at.
    size: (i32, i32),
    full: Option<u32>,
    was_maximized: bool,
    closed: Vec<(usize, Kept)>,
    dark: bool,
    /// The tab that has the keyboard.
    focus: Option<u32>,
    /// The tab that gets it as soon as it can be seen.
    promised: Option<u32>,
    /// What the page was told last.
    told: Value,
    keep: Option<Later>,
    /// What the helpers still have to delete: for which request, and how many are at it.
    clearing: (u32, u32),
}

/// Tabs without a place, which delete what sites stored: one for the user's cookies, one for
/// the assistant's.
const HELPERS: [u32; 2] = [0, u32::MAX];
/// The cookies of the assistant's tabs.
const ASSISTANT: PCWSTR = w!("assistant");
/// A tab that nobody looked at for so long sleeps until somebody does.
const SLEEPS_AFTER: Duration = Duration::from_secs(15 * 60);

// ---------------------------------------------------------------- small helpers

macro_rules! on {
    ($it:expr, $add:ident, $handler:ident, $what:expr) => {{
        let mut token = 0i64;
        $it.$add(&$handler::create(Box::new($what)), &mut token)?;
    }};
}

fn text(get: impl FnOnce(*mut PWSTR) -> Win<()>) -> String {
    let mut s = PWSTR::null();
    match get(&mut s) {
        Ok(()) => take_pwstr(s),
        Err(_) => String::new(),
    }
}

fn yes(get: impl FnOnce(*mut BOOL) -> Win<()>) -> bool {
    let mut b = BOOL(0);
    get(&mut b).is_ok() && b.as_bool()
}

fn words(e: windows::core::Error) -> String {
    format!("{} ({:#010x})", e.message(), e.code().0)
}

/// A file that is written a moment after its last change.
struct Later {
    path: PathBuf,
    data: Arc<Mutex<Option<Vec<u8>>>>,
    last: Vec<u8>,
}

impl Later {
    fn put(&mut self, data: Vec<u8>) {
        if self.last == data {
            return;
        }
        self.last = data.clone();
        if super::held(&self.data).replace(data).is_none() {
            let (path, data) = (self.path.clone(), self.data.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(1));
                write(&path, &data);
            });
        }
    }
}

fn write(path: &std::path::Path, data: &Mutex<Option<Vec<u8>>>) {
    let mut data = super::held(data);
    if let Some(Err(e)) = data.take().map(|d| crate::config::write_file(path, d)) {
        eprintln!("the open tabs could not be saved: {e:#}");
    }
}

/// What a window shows before its page does.
static BLANK: AtomicU32 = AtomicU32::new(0x00ff_ffff);

const CLASS: PCWSTR = w!("NoesysTab");

extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_ERASEBKGND {
            let mut all = RECT::default();
            let _ = GetClientRect(hwnd, &mut all);
            let brush = CreateSolidBrush(COLORREF(BLANK.load(Ordering::Relaxed)));
            FillRect(HDC(wp.0 as _), &all, brush);
            let _ = DeleteObject(brush.into());
            return LRESULT(1);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn make_window(parent: HWND) -> Win<HWND> {
    static ONCE: std::sync::Once = std::sync::Once::new();
    unsafe {
        let module = GetModuleHandleW(None)?;
        ONCE.call_once(|| {
            let class = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(procedure), hInstance: module.into(), lpszClassName: CLASS, ..Default::default() };
            RegisterClassExW(&class);
        });
        CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, None, WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS, 0, 0, 100, 100, Some(parent), None, Some(module.into()), None)
    }
}

/// Stands before the app's window. When that comes back to the front, Windows gives the keyboard
/// to the window itself, and wry passes it on to the app's page, also when the user was typing in a
/// tab. So say that it is there instead. After a click, it goes where they clicked.
unsafe extern "system" fn comes_back(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, tell: usize) -> LRESULT {
    static CLICKED: AtomicBool = AtomicBool::new(false);
    if msg == WM_ACTIVATE {
        CLICKED.store(wp.0 as u32 & 0xffff == WA_CLICKACTIVE, Ordering::Relaxed);
    }
    if msg == WM_SETFOCUS && !CLICKED.swap(false, Ordering::Relaxed) {
        (*(tell as *const Tell))(Told::Keyboard);
        return LRESULT(0);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

/// Hear who has the keyboard: the app's page, or the window itself.
fn hear_keyboard(window: &Window, page: &wry::WebView, tell: &Tell) -> Win<()> {
    let it = tell.clone();
    unsafe {
        on!(page.controller(), add_GotFocus, FocusChangedEventHandler, move |_, _| {
            it(Told::FocusedPage);
            Ok(())
        });
        // The window is there until the program ends, and so is what it tells it with.
        let tell = Box::leak(Box::new(tell.clone())) as *const Tell as usize;
        SetWindowSubclass(HWND(window.hwnd() as _), Some(comes_back), 1, tell).ok()
    }
}

/// Cut the holes out of the window, through which the app's page is seen and clicked.
fn shape(hwnd: HWND, room: &Room) {
    unsafe {
        if room.holes.is_empty() {
            SetWindowRgn(hwnd, None, true);
            return;
        }
        let all = CreateRectRgn(0, 0, room.w, room.h);
        for &[x, y, w, h, r] in &room.holes {
            let hole = CreateRoundRectRgn(x, y, x + w + 1, y + h + 1, 2 * r, 2 * r);
            CombineRgn(Some(all), Some(all), Some(hole), RGN_DIFF);
            let _ = DeleteObject(hole.into());
        }
        // From now on the region belongs to the system.
        SetWindowRgn(hwnd, Some(all), true);
    }
}

/// What the window shows now, as the address of an image: a BMP, which needs no time to make.
/// A picture by the DevTools can take a second or two, and a dialog doesn't wait for that.
fn photo(hwnd: HWND) -> Option<String> {
    /// So many pixels are enough under a dialog, and a large window is there as quickly.
    const MOST: f64 = 1_500_000.0;
    let mut all = RECT::default();
    unsafe { GetClientRect(hwnd, &mut all) }.ok()?;
    let less = |n: i32| (f64::from(n) * (MOST / (f64::from(all.right) * f64::from(all.bottom))).sqrt().min(1.0)) as i32;
    let (w, h) = (less(all.right), less(all.bottom));
    if w < 1 || h < 1 {
        return None;
    }
    // Three bytes for a pixel, and rows that end at a multiple of four.
    let size = ((w * 3 + 3) / 4 * 4 * h) as usize;
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: h, biPlanes: 1, biBitCount: 24, biSizeImage: size as u32, ..Default::default() };
    let mut pixels = vec![0u8; size];
    let done = unsafe {
        let screen = GetDC(None);
        let (from, to) = (CreateCompatibleDC(Some(screen)), CreateCompatibleDC(Some(screen)));
        let (large, small) = (CreateCompatibleBitmap(screen, all.right, all.bottom), CreateCompatibleBitmap(screen, w, h));
        let (before, other) = (SelectObject(from, large.into()), SelectObject(to, small.into()));
        SetStretchBltMode(to, HALFTONE);
        let drawn = PrintWindow(hwnd, from, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() && StretchBlt(to, 0, 0, w, h, Some(from), 0, 0, all.right, all.bottom, SRCCOPY).as_bool();
        SelectObject(from, before);
        SelectObject(to, other);
        let read = drawn && GetDIBits(screen, small, 0, h as u32, Some(pixels.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS) == h;
        let _ = (DeleteObject(large.into()), DeleteObject(small.into()), DeleteDC(from), DeleteDC(to));
        ReleaseDC(None, screen);
        read
    };
    // Nothing but black: this computer can't do it.
    if !done || pixels.iter().all(|b| *b == 0) {
        return None;
    }
    let mut file = Vec::with_capacity(54 + size);
    file.extend_from_slice(b"BM");
    for n in [54 + size as u32, 0, 54, 40, w as u32, h as u32, 1 | 24 << 16, 0, size as u32, 0, 0, 0, 0] {
        file.extend_from_slice(&n.to_le_bytes());
    }
    file.extend_from_slice(&pixels);
    Some(format!("data:image/bmp;base64,{}", base64::engine::general_purpose::STANDARD.encode(file)))
}

impl View {
    /// The user can see it, and type in it.
    fn seen(&self) -> bool {
        matches!(self.at, At::Front(_) | At::All(..))
    }

    fn put(&mut self, at: At) {
        if self.at == at {
            return;
        }
        unsafe {
            let (z, x, y, w, h) = match &at {
                At::Front(r) => (HWND_TOP, r.x, r.y, r.w, r.h),
                At::All(w, h) => (HWND_TOP, 0, 0, *w, *h),
                At::Behind(w, h) => (HWND_BOTTOM, 0, 0, *w, *h),
                At::Nowhere => {
                    let _ = self.controller.SetIsVisible(false);
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                    self.at = at;
                    return;
                }
            };
            let none = Room { x: 0, y: 0, w, h, holes: Vec::new() };
            match (&at, &self.at) {
                (At::Front(new), At::Front(old)) if new.holes == old.holes && (new.holes.is_empty() || (new.w, new.h) == (old.w, old.h)) => {}
                (At::Front(new), _) => shape(self.hwnd, new),
                (_, At::Front(old)) if !old.holes.is_empty() => shape(self.hwnd, &none),
                _ => {}
            }
            let _ = SetWindowPos(self.hwnd, Some(z), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = self.controller.SetBounds(RECT { left: 0, top: 0, right: w, bottom: h });
            if !matches!(self.at, At::Front(_) | At::Behind(..) | At::All(..)) {
                let _ = self.controller.SetIsVisible(true);
            }
        }
        self.at = at;
    }

    fn close(self) {
        unsafe {
            let _ = self.controller.Close();
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn call(&self, method: &str, params: &Value, answer: Answer<Value>) {
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |e, said: String| {
            let value: Value = serde_json::from_str(&said).unwrap_or(Value::Null);
            let _ = answer.send(match e {
                Ok(()) => Ok(value),
                Err(e) => Err(value["message"].as_str().map(str::to_string).unwrap_or_else(|| words(e))),
            });
            Ok(())
        }));
        unsafe {
            // The handler, and with it the answer, is dropped when this fails.
            let _ = self.web.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(params.to_string()), &done);
        }
    }

    /// Note an event of the DevTools, as `read` understands it.
    fn hear(&mut self, id: u32, name: &str, read: fn(&Value) -> Option<Event>, tell: &Tell) -> Win<()> {
        let tell = tell.clone();
        unsafe {
            let ear = self.web.GetDevToolsProtocolEventReceiver(&HSTRING::from(name))?;
            on!(ear, add_DevToolsProtocolEventReceived, DevToolsProtocolEventReceivedEventHandler, move |_, args: Option<ICoreWebView2DevToolsProtocolEventReceivedEventArgs>| {
                let params = args.map(|a| text(|p| a.ParameterObjectAsJson(p))).unwrap_or_default();
                if let Some(event) = serde_json::from_str(&params).ok().and_then(|p| read(&p)) {
                    tell(Told::Noted(id, event));
                }
                Ok(())
            });
            self.ears.push(ear);
        }
        Ok(())
    }

    /// Keep what the page writes to its console, also what it wrote before.
    fn listen(&mut self, id: u32, tell: &Tell) -> Win<()> {
        if std::mem::replace(&mut self.listens, true) {
            return Ok(());
        }
        for (name, read) in [("Runtime.consoleAPICalled", said as fn(&Value) -> Option<Event>), ("Runtime.exceptionThrown", thrown), ("Log.entryAdded", logged)] {
            self.hear(id, name, read, tell)?;
        }
        for method in ["Runtime.enable", "Log.enable"] {
            self.call(method, &json!({}), tokio::sync::oneshot::channel().0);
        }
        Ok(())
    }
}

/// A call of console.log and the like.
fn said(p: &Value) -> Option<Event> {
    let word = |a: &Value| match &a["value"] {
        Value::String(s) => s.clone(),
        Value::Null => a["description"].as_str().or(a["unserializableValue"].as_str()).or(a["subtype"].as_str()).unwrap_or("undefined").to_string(),
        v => v.to_string(),
    };
    let kind = match p["type"].as_str()? {
        "error" | "assert" => "error",
        "warning" => "warning",
        "clear" | "endGroup" => return None,
        _ => "log",
    };
    Some(Event::Console(kind, p["args"].as_array()?.iter().map(word).collect::<Vec<_>>().join(" ")))
}

/// An error that nobody caught.
fn thrown(p: &Value) -> Option<Event> {
    let d = &p["exceptionDetails"];
    let what = d["exception"]["description"].as_str().or(d["text"].as_str())?;
    let place = d["url"].as_str().filter(|u| !u.is_empty() && !what.contains(*u)).map(|u| format!(" ({u}:{})", d["lineNumber"].as_i64().unwrap_or(0) + 1));
    Some(Event::Console("error", what.to_string() + &place.unwrap_or_default()))
}

/// What the browser itself says about the page, such as a file that wasn't there.
fn logged(p: &Value) -> Option<Event> {
    let e = &p["entry"];
    let kind = match e["level"].as_str()? {
        "error" => "error",
        "warning" => "warning",
        _ => return None,
    };
    // The browser looks for an icon by itself. That there is none is no fault of the page.
    if e["url"].as_str().is_some_and(|u| u.ends_with("/favicon.ico")) {
        return None;
    }
    let place = e["url"].as_str().filter(|u| !u.is_empty()).map(|u| format!(" ({u})"));
    Some(Event::Console(kind, e["text"].as_str()?.to_string() + &place.unwrap_or_default()))
}

/// Why a page didn't come, in words that say what to do about it.
fn reason(status: i32) -> &'static str {
    match COREWEBVIEW2_WEB_ERROR_STATUS(status) {
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => "there is no site with this name",
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT | COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE => "nothing answers at this address",
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => "the site took too long to answer",
        COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET | COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => "the connection was cut",
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED
        | COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID => "the site's certificate is not valid",
        COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED => "it was sent from one address to the next without end",
        COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED => "loading was stopped",
        _ => "the browser can't open it",
    }
}

/// Is it worth trying the same address with http? Not when it was aborted: then it is a file,
/// which is downloaded.
fn no_answer(status: i32) -> bool {
    matches!(
        COREWEBVIEW2_WEB_ERROR_STATUS(status),
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT
            | COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE
            | COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT
            | COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET
            | COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN
            | COREWEBVIEW2_WEB_ERROR_STATUS_UNEXPECTED_ERROR
    )
}

/// The keys that belong to the browser and not to the page in the tab.
fn shortcut(key: u32, ctrl: bool, shift: bool, alt: bool) -> Option<&'static str> {
    const F4: u32 = 0x73;
    const F6: u32 = 0x75;
    const TAB: u32 = 0x09;
    const BACKTICK: u32 = 0xc0;
    let letter = char::from_u32(key).filter(|c| c.is_ascii_alphanumeric());
    Some(match (ctrl, shift, alt, letter) {
        (true, false, false, Some('T')) => "new",
        (true, false, false, Some('W')) => "close",
        (true, true, false, Some('T')) => "reopen",
        (true, false, false, Some('L')) | (false, false, true, Some('D')) => "address",
        (true, false, false, Some('D')) => "star",
        (true, false, false, Some('H')) => "history",
        (true, false, false, Some('J')) => "downloads",
        (true, true, false, Some('B')) => "toggle",
        // The user's own zoom becomes the usual one, so the view's own Ctrl+0 would stay there.
        (true, false, false, Some('0')) => "unzoom",
        (true, false, false, Some(n @ '1'..='9')) => ["1", "2", "3", "4", "5", "6", "7", "8", "last"][n as usize - '1' as usize],
        _ => match (ctrl, shift, alt, key) {
            (true, false, false, TAB | 0x22) => "next",
            (true, true, false, TAB) | (true, false, false, 0x21) => "previous",
            (true, false, false, F4) => "close",
            (true, false, false, BACKTICK) => "terminal",
            (false, false, false, F6) => "address",
            (true, false, false, 0x60) => "unzoom", // on the number pad
            _ => return None,
        },
    })
}

fn bytes_of(stream: &IStream) -> Vec<u8> {
    let (mut all, mut some) = (Vec::new(), [0u8; 4096]);
    unsafe {
        let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        loop {
            let mut read = 0;
            let _ = stream.Read(some.as_mut_ptr() as _, some.len() as u32, Some(&mut read));
            if read == 0 || all.len() > 1024 * 1024 {
                return all;
            }
            all.extend_from_slice(&some[..read as usize]);
        }
    }
}

// ---------------------------------------------------------------- a view

/// Listen to everything that matters in a view.
#[allow(clippy::too_many_arguments)]
fn connect(id: u32, controller: &ICoreWebView2Controller, web: &ICoreWebView2, env: &ICoreWebView2Environment, rules: &Rules, dialogs: &Dialogs, tell: &Tell, arrived: &Rc<RefCell<Arrived>>) -> Win<()> {
    let say = |what: fn(u32) -> Told| {
        let tell = tell.clone();
        move || tell(what(id))
    };
    unsafe {
        let (rules_here, tell_here) = (rules.clone(), tell.clone());
        on!(web, add_NavigationStarting, NavigationStartingEventHandler, move |_, args: Option<ICoreWebView2NavigationStartingEventArgs>| {
            let Some(args) = args else { return Ok(()) };
            let url = text(|p| args.Uri(p));
            let why = rules_here.refuse(&url);
            if why.is_some() {
                args.SetCancel(true)?;
            }
            let mut nav = 0;
            args.NavigationId(&mut nav)?;
            tell_here(match why {
                Some(why) => Told::Refused { tab: id, nav, url, why },
                None => Told::Started { tab: id, nav, url },
            });
            Ok(())
        });
        let rules_here = rules.clone();
        on!(web, add_FrameNavigationStarting, NavigationStartingEventHandler, move |_, args: Option<ICoreWebView2NavigationStartingEventArgs>| {
            if let Some(args) = args.filter(|a| rules_here.refuse(&text(|p| a.Uri(p))).is_some()) {
                args.SetCancel(true)?;
            }
            Ok(())
        });
        let it = say(Told::Drawn);
        on!(web, add_ContentLoading, ContentLoadingEventHandler, move |_, _| {
            it();
            Ok(())
        });
        let tell_here = tell.clone();
        on!(web, add_SourceChanged, SourceChangedEventHandler, move |_, args: Option<ICoreWebView2SourceChangedEventArgs>| {
            let new = args.is_none_or(|a| yes(|p| a.IsNewDocument(p)));
            tell_here(if new { Told::Changed(id) } else { Told::Moved(id) });
            Ok(())
        });
        let it = say(Told::Changed);
        on!(web, add_HistoryChanged, HistoryChangedEventHandler, move |_, _| {
            it();
            Ok(())
        });
        let it = say(Told::Changed);
        on!(web, add_DocumentTitleChanged, DocumentTitleChangedEventHandler, move |_, _| {
            it();
            Ok(())
        });
        let tell_here = tell.clone();
        on!(web, add_NavigationCompleted, NavigationCompletedEventHandler, move |_, args: Option<ICoreWebView2NavigationCompletedEventArgs>| {
            let Some(args) = args else { return Ok(()) };
            let (mut nav, mut error, mut status) = (0, COREWEBVIEW2_WEB_ERROR_STATUS(0), 0);
            args.NavigationId(&mut nav)?;
            args.WebErrorStatus(&mut error)?;
            if let Ok(args) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                let _ = args.HttpStatusCode(&mut status);
            }
            let failed = !yes(|p| args.IsSuccess(p)) && status == 0;
            tell_here(Told::Ended { tab: id, nav, error: failed.then_some(error.0), status });
            Ok(())
        });
        let (tell_here, arrived) = (tell.clone(), arrived.clone());
        on!(web, add_NewWindowRequested, NewWindowRequestedEventHandler, move |_, args: Option<ICoreWebView2NewWindowRequestedEventArgs>| {
            let Some(args) = args else { return Ok(()) };
            let held = |key: VIRTUAL_KEY| GetAsyncKeyState(key.0 as i32) != 0;
            let wanted = Wanted {
                from: id,
                url: text(|p| args.Uri(p)),
                by_user: yes(|p| args.IsUserInitiated(p)),
                // The middle button is up again by now, but it counts as pressed since the last look.
                behind: held(VK_MBUTTON) || GetAsyncKeyState(VK_CONTROL.0 as i32) < 0,
                deferral: args.GetDeferral()?,
                args,
            };
            arrived.borrow_mut().windows.push(wanted);
            tell_here(Told::Arrived);
            Ok(())
        });
        let it = say(Told::Closes);
        on!(web, add_WindowCloseRequested, WindowCloseRequestedEventHandler, move |_, _| {
            it();
            Ok(())
        });
        let tell_here = tell.clone();
        on!(web, add_ContainsFullScreenElementChanged, ContainsFullScreenElementChangedEventHandler, move |web: Option<ICoreWebView2>, _| {
            tell_here(Told::Fills(id, web.is_some_and(|w| yes(|p| w.ContainsFullScreenElement(p)))));
            Ok(())
        });
        let tell_here = tell.clone();
        on!(web, add_ProcessFailed, ProcessFailedEventHandler, move |_, args: Option<ICoreWebView2ProcessFailedEventArgs>| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(-1);
            if let Some(args) = args {
                args.ProcessFailedKind(&mut kind)?;
            }
            if matches!(kind, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED) {
                tell_here(Told::Died { tab: id, all: kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED });
            }
            Ok(())
        });
        let (tell_here, dialogs) = (tell.clone(), dialogs.clone());
        // Only the assistant's tabs ask for this (see `furnish`).
        on!(web, add_ScriptDialogOpening, ScriptDialogOpeningEventHandler, move |_, args: Option<ICoreWebView2ScriptDialogOpeningEventArgs>| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND(0);
            args.Kind(&mut kind)?;
            let (accept, answer) = dialogs.borrow().clone();
            let (kind, accept) = match kind {
                COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM => ("question", accept),
                COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT => ("prompt", accept),
                // "Leave this page?": whoever goes on wants that.
                COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD => return args.Accept(),
                _ => ("message", true),
            };
            if let Some(answer) = answer.filter(|_| kind == "prompt" && accept) {
                args.SetResultText(&HSTRING::from(answer))?;
            }
            if accept {
                args.Accept()?;
            }
            tell_here(Told::Noted(id, Event::Dialog(kind, text(|p| args.Message(p)), accept)));
            Ok(())
        });
        // Nobody would answer for the assistant when a page asks for the camera or the place,
        // or wants to start another program.
        let mine = rules.root.is_some();
        on!(web, add_PermissionRequested, PermissionRequestedEventHandler, move |_, args: Option<ICoreWebView2PermissionRequestedEventArgs>| {
            match args.filter(|_| mine) {
                Some(args) => args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY),
                None => Ok(()),
            }
        });
        if let Ok(web) = web.cast::<ICoreWebView2_18>() {
            on!(web, add_LaunchingExternalUriScheme, LaunchingExternalUriSchemeEventHandler, move |_, args: Option<ICoreWebView2LaunchingExternalUriSchemeEventArgs>| {
                match args.filter(|_| mine) {
                    Some(args) => args.SetCancel(true),
                    None => Ok(()),
                }
            });
        }
        // A server on this computer that is being worked on has a certificate that nobody vouches
        // for. The user can go on nevertheless, but the assistant can't click on that page.
        if let Ok(web) = web.cast::<ICoreWebView2_14>() {
            on!(web, add_ServerCertificateErrorDetected, ServerCertificateErrorDetectedEventHandler, move |_, args: Option<ICoreWebView2ServerCertificateErrorDetectedEventArgs>| {
                match args.filter(|a| mine && reqwest::Url::parse(&text(|p| a.RequestUri(p))).is_ok_and(|u| u.host_str().is_some_and(address::is_here))) {
                    Some(args) => args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW),
                    None => Ok(()),
                }
            });
        }
        if let Ok(web) = web.cast::<ICoreWebView2_4>() {
            let tell_here = tell.clone();
            on!(web, add_DownloadStarting, DownloadStartingEventHandler, move |_, args: Option<ICoreWebView2DownloadStartingEventArgs>| {
                if let Some(args) = args.filter(|_| mine) {
                    // The assistant has commands for that, which the user sees and approves.
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                    tell_here(Told::Noted(id, Event::Download(args.DownloadOperation().map(|d| text(|p| d.Uri(p))).unwrap_or_default())));
                }
                tell_here(Told::Downloads(id));
                Ok(())
            });
        }
        if let Ok(web) = web.cast::<ICoreWebView2_8>() {
            let it = say(Told::Changed);
            on!(web, add_IsDocumentPlayingAudioChanged, IsDocumentPlayingAudioChangedEventHandler, move |_, _| {
                it();
                Ok(())
            });
            let it = say(Told::Changed);
            on!(web, add_IsMutedChanged, IsMutedChangedEventHandler, move |_, _| {
                it();
                Ok(())
            });
        }
        if let Ok(web) = web.cast::<ICoreWebView2_15>() {
            let it = say(Told::IconChanged);
            on!(web, add_FaviconChanged, FaviconChangedEventHandler, move |_, _| {
                it();
                Ok(())
            });
        }
        if let (Ok(web), Ok(env)) = (web.cast::<ICoreWebView2_11>(), env.cast::<ICoreWebView2Environment9>()) {
            let tell_here = tell.clone();
            on!(web, add_ContextMenuRequested, ContextMenuRequestedEventHandler, move |_, args: Option<ICoreWebView2ContextMenuRequestedEventArgs>| {
                // Without our entries it is still a menu.
                let _ = args.map(|args| add_entries(id, &args, &env, &tell_here));
                Ok(())
            });
        }
        let it = say(Told::Zoomed);
        on!(controller, add_ZoomFactorChanged, ZoomFactorChangedEventHandler, move |_, _| {
            it();
            Ok(())
        });
        let it = say(Told::Focused);
        on!(controller, add_GotFocus, FocusChangedEventHandler, move |_, _| {
            it();
            Ok(())
        });
        let tell_here = tell.clone();
        on!(controller, add_AcceleratorKeyPressed, AcceleratorKeyPressedEventHandler, move |_, args: Option<ICoreWebView2AcceleratorKeyPressedEventArgs>| {
            let Some(args) = args else { return Ok(()) };
            let (mut kind, mut key) = (COREWEBVIEW2_KEY_EVENT_KIND(0), 0);
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut key)?;
            let mut at = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
            args.PhysicalKeyStatus(&mut at)?;
            // The key left of the 1, whatever is printed on it.
            let key = if at.ScanCode == 0x29 { VK_OEM_3.0.into() } else { key };
            if matches!(kind, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN) {
                let down = |key: VIRTUAL_KEY| GetKeyState(key.0 as i32) < 0;
                if let Some(name) = shortcut(key, down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU)) {
                    args.SetHandled(true)?;
                    tell_here(Told::Key(id, name));
                }
            }
            Ok(())
        });
    }
    Ok(())
}

/// Our entries at the top of the menu of the right mouse button.
fn add_entries(id: u32, args: &ICoreWebView2ContextMenuRequestedEventArgs, env: &ICoreWebView2Environment9, tell: &Tell) -> Win<()> {
    unsafe {
        let (items, target) = (args.MenuItems()?, args.ContextMenuTarget()?);
        let (mut count, mut i) = (0, 0);
        items.Count(&mut count)?;
        // A new window is a tab here, and that has an entry of its own.
        while i < count {
            if text(|p| items.GetValueAtIndex(i).and_then(|item| item.Name(p))) == "openLinkInNewWindow" {
                items.RemoveValueAtIndex(i)?;
                count -= 1;
            } else {
                i += 1;
            }
        }
        let mut ours: Vec<(String, Pick)> = Vec::new();
        if yes(|p| target.HasLinkUri(p)) {
            ours.push(("Open link in new tab".into(), Pick::Open(text(|p| target.LinkUri(p)))));
        }
        let selected = text(|p| target.SelectionText(p));
        if yes(|p| target.HasSelection(p)) && !selected.trim().is_empty() {
            let short: String = selected.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(30).collect();
            // "&" would underline the next letter.
            let short = short.replace('&', "&&");
            ours.push((format!("Search the web for \u{201c}{}\u{201d}", if short.chars().count() >= 30 { short + "…" } else { short }), Pick::Search(selected.trim().to_string())));
            if !yes(|p| target.IsEditable(p)) {
                ours.push(("Add selection to the chat".into(), Pick::Quote(selected)));
            }
        } else if ours.is_empty() && !yes(|p| target.IsEditable(p)) {
            ours.push(("Add page to the chat".into(), Pick::Page));
        }
        let many = ours.len() as u32;
        for (at, (label, pick)) in ours.into_iter().enumerate() {
            let item = env.CreateContextMenuItem(&HSTRING::from(label), None::<&IStream>, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND)?;
            let tell = tell.clone();
            on!(item, add_CustomItemSelected, CustomItemSelectedEventHandler, move |_, _| {
                tell(Told::Picked(id, pick.clone()));
                Ok(())
            });
            items.InsertValueAtIndex(at as u32, &item)?;
        }
        if many > 0 {
            let line = env.CreateContextMenuItem(w!(""), None::<&IStream>, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR)?;
            items.InsertValueAtIndex(many, &line)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the browser

impl Browser {
    /// `own`: the port of this Noesys. `keeps`: this window opens the tabs of the last time.
    pub fn new(window: Rc<Window>, page: Rc<wry::WebView>, own: u16, keeps: bool, tell: Tell) -> Browser {
        let path = crate::config::home_dir().join("desktop").join("browser-tabs.json");
        if let Err(e) = hear_keyboard(&window, &page, &tell) {
            eprintln!("who has the keyboard is not heard: {}", words(e));
        }
        let mut browser = Browser {
            window,
            page,
            tell,
            arrived: Rc::default(),
            runtime: tokio::runtime::Handle::current(),
            own,
            env: Env::Missing,
            tabs: Vec::new(),
            active: None,
            last_id: 0,
            room: None,
            size: (0, 0),
            full: None,
            was_maximized: false,
            closed: Vec::new(),
            dark: false,
            focus: None,
            promised: None,
            told: Value::Null,
            keep: None,
            clearing: (0, 0),
        };
        if keeps {
            browser.restore(&path);
            browser.keep = Some(Later { path, data: Arc::default(), last: Vec::new() });
        }
        browser
    }

    /// The tabs of the last time. They load when somebody looks at them.
    fn restore(&mut self, path: &std::path::Path) {
        if !super::settings().restore {
            return;
        }
        let kept: Vec<Kept> = std::fs::read(path).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        for k in kept.into_iter().take(200) {
            let id = self.add(None);
            if k.active {
                self.active = Some(id);
            }
            if let Some(page) = self.get(id) {
                page.icon = store::icon(&k.url);
                (page.tab.url, page.tab.title) = (k.url, k.title);
            }
        }
        self.active = self.active.or(self.tabs.first().map(|p| p.tab.id));
    }

    fn get(&mut self, id: u32) -> Option<&mut Page> {
        self.tabs.iter_mut().find(|p| p.tab.id == id)
    }

    fn at(&self, id: u32) -> Option<usize> {
        self.tabs.iter().position(|p| p.tab.id == id)
    }

    /// Have the page show something.
    fn say(&self, what: Value) {
        let _ = self.page.evaluate_script(&format!("window.__noesysBrowser && window.__noesysBrowser({what});"));
    }

    fn sorry(&self, text: impl std::fmt::Display) {
        self.say(json!({"toast": text.to_string(), "error": true}));
    }

    /// An empty tab behind `after`, or at the end.
    fn add(&mut self, after: Option<u32>) -> u32 {
        self.last_id += 1;
        let id = self.last_id;
        let page = Page { tab: Tab { id, zoom: 100, opener: after, ..Tab::default() }, rules: Rules { own: self.own, root: None }, ..Page::default() };
        // Behind those that were opened from the same tab before.
        let at = after.and_then(|a| self.at(a)).map(|i| i + 1 + self.tabs[i + 1..].iter().take_while(|p| p.tab.opener == after).count());
        self.tabs.insert(at.unwrap_or(self.tabs.len()), page);
        id
    }

    // ------------------------------------------------------------ views

    /// Make a view for the tab, if it has none.
    fn need(&mut self, id: u32) {
        let Some(page) = self.get(id).filter(|p| p.view.is_none() && !p.coming) else { return };
        page.coming = true;
        match &self.env {
            Env::Missing => {
                self.env = Env::Coming;
                if let Err(e) = self.make_env() {
                    self.arrived.borrow_mut().env = Some(Err(e));
                    (self.tell)(Told::Arrived);
                }
            }
            Env::Coming => {}
            Env::There(env) => {
                let env = env.clone();
                self.make_view(id, &env);
            }
        }
    }

    fn make_env(&self) -> Win<()> {
        let dir = crate::config::home_dir().join("desktop").join("browser");
        let options = CoreWebView2EnvironmentOptions::default();
        let (arrived, tell) = (self.arrived.clone(), self.tell.clone());
        let done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |e, env| {
            arrived.borrow_mut().env = Some(e.and_then(|()| env.ok_or_else(windows::core::Error::empty)));
            tell(Told::Arrived);
            Ok(())
        }));
        unsafe { CreateCoreWebView2EnvironmentWithOptions(None, &HSTRING::from(dir.as_path()), &ICoreWebView2EnvironmentOptions::from(options), &done) }
    }

    fn make_view(&mut self, id: u32, env: &ICoreWebView2Environment) {
        // Its own cookies are deleted also while its tabs use those of the user.
        let apart = id == HELPERS[1] || self.get(id).is_some_and(|p| p.of_assistant()) && !super::settings().share;
        let parent = HWND(self.window.hwnd() as _);
        let (arrived, tell) = (self.arrived.clone(), self.tell.clone());
        let make = || unsafe {
            let hwnd = make_window(parent)?;
            let done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |e, controller| {
                arrived.borrow_mut().views.push((id, hwnd, e.and_then(|()| controller.ok_or_else(windows::core::Error::empty))));
                tell(Told::Arrived);
                Ok(())
            }));
            let env = env.cast::<ICoreWebView2Environment10>()?;
            let options = env.CreateCoreWebView2ControllerOptions()?;
            if apart {
                options.SetProfileName(ASSISTANT)?;
            }
            env.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &done)
        };
        if let Err(e) = make() {
            self.failed(id, words(e));
        }
    }

    /// The tab gets no view.
    fn failed(&mut self, id: u32, why: String) {
        let tell = self.tell.clone();
        if let Some(page) = self.get(id) {
            (page.coming, page.tab.loading, page.tab.dead) = (false, false, true);
            page.tab.failed = Some(why.clone());
            for then in std::mem::take(&mut page.then) {
                match then {
                    Then::Call(.., answer) => drop(answer.send(Err(why.clone()))),
                    Then::Listen(answer) => drop(answer.send(Err(why.clone()))),
                    Then::Window(w) => unsafe { drop(w.deferral.Complete()) },
                    Then::Clear(_) => tell(Told::Cleared(id, Some(why.clone()))),
                    Then::Go(_) => {}
                }
            }
        }
        self.sorry(format!("The browser could not start: {why}"));
    }

    fn arrive(&mut self) {
        let Arrived { env, views, windows } = std::mem::take(&mut *self.arrived.borrow_mut());
        match env {
            Some(Ok(env)) => {
                self.env = Env::There(env.clone());
                let waiting: Vec<u32> = self.tabs.iter().filter(|p| p.coming).map(|p| p.tab.id).collect();
                waiting.into_iter().for_each(|id| self.make_view(id, &env));
            }
            Some(Err(e)) => {
                self.env = Env::Missing;
                let why = words(e);
                let waiting: Vec<u32> = self.tabs.iter().filter(|p| p.coming).map(|p| p.tab.id).collect();
                waiting.into_iter().for_each(|id| self.failed(id, why.clone()));
            }
            None => {}
        }
        for (id, hwnd, controller) in views {
            match controller {
                Ok(controller) => self.furnish(id, hwnd, controller),
                Err(e) => {
                    unsafe { drop(DestroyWindow(hwnd)) };
                    self.failed(id, words(e));
                }
            }
        }
        for wanted in windows {
            self.another(wanted);
        }
    }

    /// A view is there: set it up and do what was waiting for it.
    fn furnish(&mut self, id: u32, hwnd: HWND, controller: ICoreWebView2Controller) {
        let (tell, arrived, dark) = (self.tell.clone(), self.arrived.clone(), self.dark);
        let Env::There(env) = &self.env else { return };
        let env = env.clone();
        let Some(page) = self.get(id) else {
            // The tab was closed meanwhile.
            unsafe { drop((controller.Close(), DestroyWindow(hwnd))) };
            return;
        };
        let (mine, rules, dialogs) = (page.of_assistant(), page.rules.clone(), page.dialogs.clone());
        let set_up = || unsafe {
            let web = controller.CoreWebView2()?;
            let s = web.Settings()?;
            s.SetIsWebMessageEnabled(false)?;
            s.SetAreHostObjectsAllowed(false)?;
            // A dialog would stop the page, and the assistant can't click it.
            s.SetAreDefaultScriptDialogsEnabled(!mine)?;
            connect(id, &controller, &web, &env, &rules, &dialogs, &tell, &arrived)?;
            adjust(&web, mine, dark);
            if mine {
                // Until somebody closes the window for printing, the page stands still.
                let quiet = w!("window.print = () => alert('This page would be printed now.');");
                web.AddScriptToExecuteOnDocumentCreated(quiet, &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))))?;
            }
            Ok(web)
        };
        match set_up() {
            Ok(web) => {
                let mut view = View { hwnd, controller, web, at: At::Nowhere, ears: Vec::new(), listens: false };
                let _ = view.hear(id, "Page.fileChooserOpened", |_| Some(Event::File), &tell);
                let _ = unsafe { view.controller.SetIsVisible(false) };
                page.coming = false;
                page.view = Some(view);
                self.arrange();
                let then = self.get(id).map(|p| std::mem::take(&mut p.then)).unwrap_or_default();
                then.into_iter().for_each(|t| self.now(id, t));
            }
            Err(e) => {
                unsafe { drop((controller.Close(), DestroyWindow(hwnd))) };
                self.failed(id, words(e));
            }
        }
    }

    /// Do it as soon as the tab has a view.
    fn then(&mut self, id: u32, what: Then) {
        if self.get(id).is_some_and(|p| p.view.is_some()) {
            return self.now(id, what);
        }
        if let Some(page) = self.get(id) {
            page.then.push(what);
        }
        self.need(id);
    }

    fn now(&mut self, id: u32, what: Then) {
        let tell = self.tell.clone();
        let Some(page) = self.get(id) else { return };
        let Some(view) = page.view.as_mut() else { return };
        match what {
            Then::Go(url) => {
                if let Err(e) = unsafe { view.web.Navigate(&HSTRING::from(&url)) } {
                    page.tab.loading = false;
                    let why = if e.code() == windows::Win32::Foundation::E_INVALIDARG { "this is not a valid address".into() } else { words(e) };
                    page.tab.failed = Some(why.clone());
                    self.sorry(why);
                }
            }
            Then::Window(w) => unsafe {
                let _ = w.args.SetNewWindow(&view.web);
                let _ = w.args.SetHandled(true);
                let _ = w.deferral.Complete();
            },
            Then::Call(method, params, answer) => view.call(method, &params, answer),
            Then::Listen(answer) => drop(answer.send(view.listen(id, &tell).map_err(words))),
            Then::Clear(since) => self.clear_with(id, since),
        }
    }

    /// A page asked for another window: it gets a tab.
    fn another(&mut self, wanted: Wanted) {
        let Some(from) = self.at(wanted.from).map(|i| &self.tabs[i]) else {
            unsafe { drop(wanted.deferral.Complete()) };
            return;
        };
        if !wanted.by_user {
            unsafe { drop((wanted.args.SetHandled(true), wanted.deferral.Complete())) };
            self.say(json!({"popup": {"tab": wanted.from, "url": wanted.url}}));
            return;
        }
        // What the user opens from a tab that they lent is theirs alone.
        let (chat, rules, lent) = (from.tab.chat.clone(), from.rules.clone(), from.tab.lent && from.hands > 0);
        let (mine, opener, behind) = (from.of_assistant(), wanted.from, wanted.behind);
        let id = self.add(Some(opener));
        if let Some(page) = self.get(id) {
            page.tab.url = wanted.url.clone();
            page.tab.loading = true;
            page.rules = rules;
            if mine || lent {
                (page.tab.chat, page.tab.lent) = (chat, lent);
            }
        }
        self.then(id, Then::Window(wanted));
        if !behind && self.active == Some(opener) {
            self.select(id);
        }
    }

    /// Show the tab in front where there is room, and take all others away.
    fn arrange(&mut self) {
        let size = self.window.inner_size();
        let (w, h) = (size.width as i32, size.height as i32);
        if let Some(room) = self.room.as_ref().filter(|r| r.w > 0 && r.h > 0) {
            self.size = (room.w, room.h);
        }
        let unseen = if self.size.0 > 0 { self.size } else { ((w * 6 / 10).max(600), h.max(600)) };
        let (front, full) = (self.active, self.full);
        let places: Vec<At> = self
            .tabs
            .iter()
            .map(|p| match &self.room {
                _ if full == Some(p.tab.id) => At::All(w, h),
                Some(room) if front == Some(p.tab.id) && room.w > 0 && room.h > 0 && !p.tab.dead && full.is_none() => At::Front(room.clone()),
                _ if p.hands > 0 => At::Behind(unseen.0, unseen.1),
                _ => At::Nowhere,
            })
            .collect();
        // The new one comes before the old one goes, so nothing flashes between them.
        for hidden in [false, true] {
            for (page, at) in self.tabs.iter_mut().zip(&places) {
                let Some(view) = page.view.as_mut().filter(|_| matches!(at, At::Front(_) | At::All(..)) != hidden) else { continue };
                if matches!(view.at, At::Front(_)) && !matches!(at, At::Front(_)) {
                    page.seen = Some(Instant::now());
                }
                if !matches!(at, At::Nowhere) {
                    page.asleep = false;
                }
                view.put(at.clone());
            }
        }
        if let Some(view) = self.promised.and_then(|id| self.get(id)).and_then(|p| p.view.as_ref()).filter(|v| v.seen()) {
            let _ = unsafe { view.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
            self.promised = None;
        }
    }

    // ------------------------------------------------------------ tabs

    fn select(&mut self, id: u32) {
        let Some(page) = self.get(id) else { return };
        page.seen = Some(Instant::now());
        // A tab of the last time, or one whose program ended.
        let load = Some(page.tab.url.clone()).filter(|u| page.view.is_none() && !page.coming && !page.tab.dead && !u.is_empty());
        self.active = Some(id);
        if let Some(url) = load {
            self.go(id, url);
        }
        self.arrange();
    }

    fn go(&mut self, id: u32, url: String) {
        let Some(page) = self.get(id) else { return };
        let before = page.tab.url.split('#').next().unwrap_or("").to_string();
        // Only to another place of the same page: nothing is loaded.
        let within = page.view.is_some() && url.contains('#') && url.split('#').next() == Some(&before);
        page.wanted = (!within).then(|| url.clone());
        // The page that is there may ask before it is left, and stay. So the tab changes when the
        // new one begins to load.
        if page.view.is_some() && !page.of_assistant() && !page.tab.dead && !before.is_empty() {
            return self.then(id, Then::Go(url));
        }
        if !within {
            page.nav = 0;
        }
        page.tab.loading = !within;
        (page.tab.failed, page.tab.dead, page.tab.status) = (None, false, 0);
        if page.tab.url != url {
            page.tab.url = url.clone();
            if !within {
                page.tab.title.clear();
            }
        }
        self.then(id, Then::Go(url));
    }

    /// Something was typed for the tab.
    fn typed(&mut self, id: u32, text: &str) {
        let target = address::typed(text, &super::settings().engine);
        if target.url.is_empty() {
            return;
        }
        let Some(page) = self.get(id) else { return };
        if let Some(why) = page.rules.refuse(&target.url) {
            self.sorry(format!("This address was not opened: {why}"));
            return;
        }
        page.or = target.or;
        self.go(id, target.url);
    }

    /// The user closes the tab. A page on which something isn't saved has a say first, as it has
    /// before every other way of leaving it.
    fn leave(&mut self, id: u32) {
        if !self.get(id).is_some_and(|p| p.view.is_some() && !p.of_assistant() && !p.tab.dead && !p.tab.url.is_empty()) {
            return self.close(id);
        }
        // Awake, if it was asleep.
        self.hands(id, true);
        self.runtime.spawn(async move {
            // One that doesn't answer can be closed.
            let asked = tokio::time::timeout(Duration::from_millis(800), reader::run(id, "unsaved", json!({}))).await;
            let unsaved = matches!(asked, Ok(Ok(Value::Bool(true))));
            let _ = super::ask(Ask::Page(if unsaved { json!({"do": "unsaved", "tab": id}) } else { json!({"do": "close", "tab": id, "sure": true}) }));
        });
    }

    fn close(&mut self, id: u32) {
        let Some(i) = self.at(id) else { return };
        let page = self.tabs.remove(i);
        let had_keyboard = self.focus == Some(id);
        if !page.of_assistant() && !page.tab.url.is_empty() {
            self.closed.push((i, Kept { url: page.tab.url.clone(), title: page.tab.title.clone(), active: false }));
            if self.closed.len() > 30 {
                self.closed.remove(0);
            }
        }
        if self.full == Some(id) {
            self.fill(id, false);
        }
        self.focus = self.focus.filter(|f| *f != id);
        if self.active == Some(id) {
            // Back to where it was opened from, else to its neighbour.
            let back = page.tab.opener.filter(|o| self.at(*o).is_some());
            self.active = None;
            if let Some(next) = back.or_else(|| self.tabs.get(i).or(self.tabs.last()).map(|p| p.tab.id)) {
                self.select(next);
            }
        }
        if had_keyboard {
            self.hand_over();
        }
        for then in page.then {
            if let Then::Window(w) = then {
                unsafe { drop(w.deferral.Complete()) };
            }
        }
        page.view.into_iter().for_each(View::close);
    }

    /// The keyboard goes to the page in front. An empty tab has none, and a closed browser neither.
    fn hand_over(&mut self) {
        if self.active.and_then(|id| self.get(id)).is_some_and(|p| !p.tab.url.is_empty()) {
            self.wish(Wish::Focus);
        } else {
            self.focus_page();
        }
    }

    /// The keyboard goes to whom it was with last. If that tab is gone or put away, the app's page
    /// has it, until the tab that it is promised to can be seen.
    fn give_back(&mut self) {
        if let Some(view) = self.focus.and_then(|id| self.get(id)).and_then(|p| p.view.as_ref()).filter(|v| v.seen()) {
            let _ = unsafe { view.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
        } else {
            let _ = self.page.focus();
        }
    }

    /// The app's own page gets the keyboard.
    pub fn focus_page(&mut self) {
        (self.focus, self.promised) = (None, None);
        let _ = self.page.focus();
    }

    fn reopen(&mut self) {
        let Some((at, kept)) = self.closed.pop() else { return };
        let id = self.add(None);
        if let Some(page) = self.tabs.pop() {
            self.tabs.insert(at.min(self.tabs.len()), page);
        }
        if let Some(page) = self.get(id) {
            page.icon = store::icon(&kept.url);
            (page.tab.url, page.tab.title) = (kept.url, kept.title);
        }
        self.select(id);
    }

    /// The next tab, the one before (`-1`), or the one with this number.
    fn step(&mut self, by: i32) {
        let Some(now) = self.active.and_then(|a| self.at(a)) else { return };
        let to = (now as i32 + by).rem_euclid(self.tabs.len() as i32) as usize;
        self.select(self.tabs[to].tab.id);
    }

    /// A video or the like wants the whole screen, or has enough of it.
    fn fill(&mut self, id: u32, on: bool) {
        if on && self.active == Some(id) && self.room.is_some() {
            self.was_maximized = self.window.is_maximized();
            self.full = Some(id);
            self.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
        } else if !on && self.full == Some(id) {
            self.full = None;
            self.window.set_fullscreen(None);
            if self.was_maximized {
                self.window.set_maximized(true);
            }
        }
    }

    // ------------------------------------------------------------ what the page wants

    fn wish(&mut self, wish: Wish) {
        let run = |this: &mut Browser, id: u32, f: &dyn Fn(&View) -> Win<()>| {
            if let Some(Err(e)) = this.get(id).and_then(|p| p.view.as_ref()).map(f) {
                this.sorry(words(e));
            }
        };
        match wish {
            Wish::Hello => {
                self.told = Value::Null;
                for page in self.tabs.iter().filter(|p| p.icon.is_some()) {
                    self.say(json!({"icon": {"tab": page.tab.id, "src": page.icon}}));
                }
            }
            Wish::Room { room } => {
                self.room = room;
                // The pane was opened with the tabs of the last time.
                if let Some(active) = self.active.filter(|_| self.room.is_some()) {
                    self.select(active);
                }
                self.arrange();
            }
            Wish::Look { dark, color: [r, g, b] } => {
                BLANK.store(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16, Ordering::Relaxed);
                self.dark = dark;
                self.adjust_all();
            }
            Wish::New { text, behind } => {
                let id = self.add(None);
                if !behind || self.active.is_none() {
                    self.select(id);
                }
                self.typed(id, &text);
            }
            Wish::Go { tab, text } => self.typed(tab, &text),
            Wish::Select { tab } => self.select(tab),
            Wish::Close { tab, sure: true } => self.close(tab),
            Wish::Close { tab, .. } => self.leave(tab),
            Wish::Unsaved { tab } => {
                self.hands(tab, false);
                self.select(tab);
                self.focus_page();
                self.say(json!({"unsaved": tab}));
            }
            Wish::Only { tab } => {
                let others: Vec<u32> = self.tabs.iter().map(|p| p.tab.id).filter(|id| *id != tab).collect();
                self.select(tab);
                others.into_iter().for_each(|id| self.leave(id));
            }
            Wish::Move { tab, to } => {
                if let Some(i) = self.at(tab) {
                    let page = self.tabs.remove(i);
                    self.tabs.insert(to.min(self.tabs.len()), page);
                }
            }
            Wish::Copy { tab } => {
                if let Some(url) = self.get(tab).map(|p| p.tab.url.clone()) {
                    let id = self.add(Some(tab));
                    if let Some(page) = self.get(id) {
                        page.tab.opener = None;
                    }
                    self.select(id);
                    if !url.is_empty() {
                        self.go(id, url);
                    }
                }
            }
            Wish::Reopen => self.reopen(),
            Wish::Back { tab } => run(self, tab, &|v| unsafe { v.web.GoBack() }),
            Wish::Forward { tab } => run(self, tab, &|v| unsafe { v.web.GoForward() }),
            Wish::Reload { tab, fresh } => self.reload(tab, fresh),
            Wish::Stop { tab } => run(self, tab, &|v| unsafe { v.web.Stop() }),
            Wish::Mute { tab, on } => run(self, tab, &|v| unsafe { v.web.cast::<ICoreWebView2_8>()?.SetIsMuted(on) }),
            Wish::Zoom { tab, percent } => {
                run(self, tab, &|v| unsafe { v.controller.SetZoomFactor(f64::from(percent.clamp(25, 500)) / 100.0) });
                // The view says so only when the user changes it with the wheel or the keys.
                self.zoomed(tab);
            }
            Wish::Find { tab } => {
                let options = match &self.env {
                    Env::There(env) => env.cast::<ICoreWebView2Environment15>().and_then(|e| unsafe { e.CreateFindOptions() }).ok(),
                    _ => None,
                };
                run(self, tab, &|v| unsafe {
                    let _ = v.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                    let Some(options) = &options else { return Ok(()) };
                    options.SetFindTerm(w!(""))?;
                    options.SetShouldHighlightAllMatches(true)?;
                    v.web.cast::<ICoreWebView2_28>()?.Find()?.Start(options, &FindStartCompletedHandler::create(Box::new(|_| Ok(()))))
                });
            }
            Wish::Print { tab } => run(self, tab, &|v| unsafe { v.web.cast::<ICoreWebView2_16>()?.ShowPrintUI(COREWEBVIEW2_PRINT_DIALOG_KIND_BROWSER) }),
            Wish::Tools { tab } => run(self, tab, &|v| unsafe { v.web.OpenDevToolsWindow() }),
            Wish::Downloads { tab } => run(self, tab, &|v| unsafe { v.web.cast::<ICoreWebView2_9>()?.OpenDefaultDownloadDialog() }),
            Wish::Focus => {
                self.promised = self.active;
                self.arrange();
            }
            Wish::Focused => self.promised = None,
            Wish::Freeze { tab } => self.freeze(tab),
            Wish::Take { tab, what, n } => self.take(tab, what, n),
            Wish::Unlend { tab } => self.lend(tab, None),
            Wish::Clear { since, n } => self.clear(since, n),
            Wish::Settings => self.adjust_all(),
        }
    }

    fn reload(&mut self, id: u32, fresh: bool) {
        let Some(page) = self.get(id) else { return };
        let url = page.tab.url.clone();
        let Some(view) = page.view.as_ref().filter(|_| !page.tab.dead) else {
            // It starts again, with a new view if it has none.
            page.tab.dead = false;
            return self.go(id, url);
        };
        let done = if fresh {
            view.call("Page.reload", &json!({"ignoreCache": true}), tokio::sync::oneshot::channel().0);
            Ok(())
        } else {
            unsafe { view.web.Reload() }
        };
        // A page of the user's may ask before it is left, and stay. Then nothing begins to load.
        if page.of_assistant() {
            (page.nav, page.tab.loading) = (0, true);
        }
        page.tab.failed = None;
        if let Err(e) = done {
            self.sorry(words(e));
        }
    }

    /// The tab as it looks now, for the page.
    fn freeze(&mut self, id: u32) {
        let Some(view) = self.get(id).and_then(|p| p.view.as_ref()) else { return };
        if let Some(src) = photo(view.hwnd) {
            return self.say(json!({"still": {"tab": id, "src": src}}));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        view.call("Page.captureScreenshot", &json!({"format": "jpeg", "quality": 70, "optimizeForSpeed": true}), tx);
        self.runtime.spawn(async move {
            if let Ok(Ok(shot)) = rx.await {
                let src = format!("data:image/jpeg;base64,{}", shot["data"].as_str().unwrap_or(""));
                let _ = super::ask(Ask::Tell(json!({"still": {"tab": id, "src": src}})));
            }
        });
    }

    /// The page in a tab, for the chat.
    fn take(&mut self, tab: u32, what: String, n: u32) {
        self.hands(tab, true);
        self.runtime.spawn(async move {
            let got = match what.as_str() {
                "picture" => super::picture(tab, 1568.0).await.map(|data| json!({"image": format!("data:image/jpeg;base64,{data}")})),
                _ => reader::text(tab).await.map(|text| json!({"text": text})),
            };
            let mut got = got.unwrap_or_else(|e| json!({"error": format!("{e:#}")}));
            got["n"] = n.into();
            let _ = super::ask(Ask::Busy { tab, on: false });
            let _ = super::ask(Ask::Tell(json!({"got": got})));
        });
    }

    fn hands(&mut self, id: u32, on: bool) {
        if let Some(page) = self.get(id) {
            page.hands = if on { page.hands + 1 } else { page.hands.saturating_sub(1) };
            page.tab.busy = page.hands > 0 && page.tab.chat.is_some();
            if page.hands == 0 {
                page.dialogs.replace((false, None));
            }
        }
        self.arrange();
    }

    fn lend(&mut self, id: u32, to: Option<String>) {
        if let Some(page) = self.get(id).filter(|p| !p.of_assistant()) {
            page.tab.lent = to.is_some();
            page.tab.chat = to;
        }
    }

    fn adjust_all(&mut self) {
        let dark = self.dark;
        for page in &self.tabs {
            if let Some(view) = &page.view {
                adjust(&view.web, page.of_assistant(), dark);
            }
        }
    }

    /// Delete cookies, the cache and what else sites stored, the user's and the assistant's.
    fn clear(&mut self, since: i64, n: u32) {
        if self.clearing.1 > 0 {
            return self.say(json!({"got": {"n": n, "error": "this is being done already"}}));
        }
        self.clearing = (n, HELPERS.len() as u32);
        for id in HELPERS {
            let chat = (id != 0).then(String::new);
            self.tabs.push(Page { tab: Tab { id, chat, ..Tab::default() }, ..Page::default() });
            self.then(id, Then::Clear(since));
        }
    }

    fn clear_with(&mut self, id: u32, since: i64) {
        let until = chrono::Utc::now().timestamp_millis() as f64 / 1000.0 + 60.0;
        let tell = self.tell.clone();
        let done = ClearBrowsingDataCompletedHandler::create(Box::new(move |e| {
            tell(Told::Cleared(id, e.err().map(words)));
            Ok(())
        }));
        let Some(view) = self.get(id).and_then(|p| p.view.as_ref()) else { return };
        let kinds = COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE
            | COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE
            | COREWEBVIEW2_BROWSING_DATA_KINDS_DOWNLOAD_HISTORY
            | COREWEBVIEW2_BROWSING_DATA_KINDS_BROWSING_HISTORY;
        let clear = || unsafe { view.web.cast::<ICoreWebView2_13>()?.Profile()?.cast::<ICoreWebView2Profile2>()?.ClearBrowsingDataInTimeRange(kinds, since as f64 / 1000.0, until, &done) };
        if let Err(e) = clear() {
            (self.tell)(Told::Cleared(id, Some(words(e))));
        }
    }

    /// A helper is done. The page hears of it when both are, or at once when something failed.
    fn cleared(&mut self, id: u32, error: Option<String>) {
        if let Some(i) = self.at(id) {
            self.tabs.remove(i).view.into_iter().for_each(View::close);
        }
        let (n, left) = self.clearing;
        self.clearing.1 = left.saturating_sub(1);
        if left == 1 || (left > 1 && error.is_some()) {
            self.clearing.1 = 0;
            self.say(json!({"got": {"n": n, "error": error}}));
        }
    }

    // ------------------------------------------------------------ what happens

    /// Something was asked by the page or the assistant.
    pub fn ask(&mut self, what: Ask) {
        const GONE: &str = "the tab was closed";
        match what {
            Ask::Page(v) => match serde_json::from_value::<Wish>(v) {
                Ok(wish) => self.wish(wish),
                Err(e) => eprintln!("the browser didn't understand its page: {e}"),
            },
            Ask::Tell(what) => self.say(what),
            Ask::Open { chat, root, answer } => {
                let id = self.add(None);
                if let Some(page) = self.get(id) {
                    page.tab.chat = Some(chat);
                    page.rules.root = Some(root);
                }
                self.need(id);
                let _ = answer.send(Ok(id));
            }
            Ask::Lend { tab, to, answer } => {
                self.lend(tab, to);
                let _ = answer.send(self.at(tab).map(|_| ()).ok_or(GONE.into()));
            }
            Ask::Go { tab, url, answer } => {
                let refused = self.get(tab).map(|p| p.rules.refuse(&url));
                let _ = answer.send(match refused {
                    None => Err(GONE.into()),
                    Some(Some(why)) => Err(why),
                    Some(None) => {
                        self.go(tab, url);
                        Ok(())
                    }
                });
            }
            Ask::Back { tab, forward, answer } => {
                let done = self.get(tab).and_then(|p| p.view.as_ref()).map(|v| unsafe {
                    match (forward, yes(|p| v.web.CanGoBack(p)), yes(|p| v.web.CanGoForward(p))) {
                        (false, true, _) => v.web.GoBack().map_err(words),
                        (true, _, true) => v.web.GoForward().map_err(words),
                        (false, ..) => Err("there is no page before this one".into()),
                        (true, ..) => Err("there is no page after this one".into()),
                    }
                });
                let _ = answer.send(done.unwrap_or(Err(GONE.into())));
            }
            Ask::Reload { tab, answer } => {
                self.reload(tab, true);
                let _ = answer.send(self.at(tab).map(|_| ()).ok_or(GONE.into()));
            }
            Ask::Busy { tab, on } => self.hands(tab, on),
            Ask::Dialogs { tab, accept, text } => {
                if let Some(page) = self.get(tab) {
                    page.dialogs.replace((accept, text));
                }
            }
            // Without a tab the answer is dropped, which tells enough.
            Ask::Call { tab, method, params, answer } => self.then(tab, Then::Call(method, params, answer)),
            Ask::Listen { tab, answer } => self.then(tab, Then::Listen(answer)),
            Ask::Events { tab, answer } => {
                let _ = answer.send(self.get(tab).map(|p| std::mem::take(&mut p.events)).ok_or(GONE.into()));
            }
            Ask::Close { tab } => self.close(tab),
            Ask::Tick => self.put_to_sleep(),
        }
        self.show();
    }

    /// A view has something to say.
    pub fn told(&mut self, what: Told) {
        match what {
            Told::Arrived => self.arrive(),
            Told::Changed(id) => self.look(id),
            Told::Moved(id) => {
                self.look(id);
                self.remember(id);
            }
            Told::Started { tab, nav, url } => {
                if let Some(page) = self.get(tab) {
                    let asked = page.wanted.take().is_some_and(|w| address::same(&w, &url));
                    // The user stayed on the page that was there, and went on from it.
                    if page.nav != nav && !asked {
                        page.or = None;
                    }
                    (page.nav, page.tab.loading, page.tab.dead) = (nav, true, false);
                    page.tab.pages += 1;
                    (page.tab.failed, page.tab.status) = (None, 0);
                    // Typed addresses are shown at once. For others the old one stays until
                    // the new page is there: a page could pass itself off as another.
                    if asked || page.tab.url.is_empty() {
                        page.tab.url = url;
                        page.tab.title.clear();
                    }
                }
            }
            Told::Refused { tab, nav, url, why } => {
                let Some(page) = self.get(tab) else { return };
                // The page that is there stays as it is, unless this was on the way to it.
                if page.nav == nav || page.nav == 0 {
                    page.tab.loading = false;
                    page.tab.failed = Some(why.clone());
                }
                let sorry = format!("An address was not opened: {why}");
                page.note(Event::Refused(url, why));
                self.sorry(sorry);
            }
            Told::Drawn(id) => {
                self.look(id);
                let Some(page) = self.get(id) else { return };
                let percent = if page.of_assistant() { 100 } else { store::zoom(&page.tab.url) };
                if let Some(view) = page.view.as_ref().filter(|_| page.tab.zoom != percent) {
                    page.tab.zoom = percent;
                    let _ = unsafe { view.controller.SetZoomFactor(f64::from(percent) / 100.0) };
                }
                let icon = store::icon(&page.tab.url);
                self.set_icon(id, icon);
            }
            Told::Ended { tab, nav, error, status } => self.ended(tab, nav, error, status),
            Told::IconChanged(id) => self.fetch_icon(id),
            Told::Icon(id, png) => {
                let url = self.get(id).filter(|p| !p.of_assistant()).map(|p| p.tab.url.clone());
                if let Some(url) = url {
                    store::keep_icon(&url, &png);
                }
                self.set_icon(id, (!png.is_empty()).then(|| store::as_image(&png)));
            }
            Told::Zoomed(id) => self.zoomed(id),
            Told::Fills(id, on) => {
                self.fill(id, on);
                self.arrange();
            }
            Told::Closes(id) => self.close(id),
            Told::Died { tab, all } => self.died(tab, all),
            Told::Key(id, name) => self.key(id, name),
            Told::Focused(id) => {
                // A menu that closes gives the keyboard back to its tab, also when that was put away.
                if self.get(id).and_then(|p| p.view.as_ref()).is_some_and(View::seen) {
                    self.focus = Some(id);
                    self.say(json!({"focused": id}));
                } else {
                    self.give_back();
                }
            }
            // The page itself doesn't always hear it, such as after a menu.
            Told::FocusedPage => {
                self.focus = None;
                self.say(json!({"focused": null}));
            }
            Told::Keyboard => {
                // Somebody else may have got it since.
                if unsafe { GetFocus() }.0 as isize == self.window.hwnd() {
                    self.give_back();
                }
            }
            // What was to be loaded is a file. The page before it is still there, and nothing failed.
            Told::Downloads(id) => {
                if let Some(page) = self.get(id) {
                    page.tab.failed = None;
                }
            }
            Told::Picked(id, pick) => self.picked(id, pick),
            Told::Cleared(id, error) => self.cleared(id, error),
            Told::Noted(id, event) => {
                if let Some(page) = self.get(id) {
                    page.note(event);
                }
            }
        }
        self.show();
    }

    /// What the view says about its page now.
    fn look(&mut self, id: u32) {
        let Some(page) = self.get(id) else { return };
        let Some(view) = &page.view else { return };
        let (web, tab) = (&view.web, &mut page.tab);
        unsafe {
            let url = text(|p| web.Source(p));
            // Before the first page a view says "about:blank".
            if !(url == "about:blank" && tab.loading) {
                tab.url = url;
            }
            tab.title = text(|p| web.DocumentTitle(p)).chars().take(300).collect();
            tab.back = yes(|p| web.CanGoBack(p));
            tab.forward = yes(|p| web.CanGoForward(p));
            if let Ok(web) = web.cast::<ICoreWebView2_8>() {
                tab.audio = yes(|p| web.IsDocumentPlayingAudio(p));
                tab.muted = yes(|p| web.IsMuted(p));
            }
        }
        let name = (!page.of_assistant()).then(|| (page.tab.url.clone(), page.tab.title.clone()));
        if let Some((url, title)) = name.filter(|_| self.keep.is_some()) {
            store::name(&url, &title);
        }
    }

    /// The page is shown larger or smaller: the whole site is, from now on.
    fn zoomed(&mut self, id: u32) {
        let Some(page) = self.get(id) else { return };
        let mut factor = 1.0;
        let Some(view) = page.view.as_ref().filter(|v| unsafe { v.controller.ZoomFactor(&mut factor) }.is_ok()) else { return };
        let percent = (factor * 100.0).round() as u32;
        if page.tab.zoom != percent {
            page.tab.zoom = percent;
            // Else the view forgets it with the next page of the site.
            let _ = unsafe { view.controller.SetZoomFactor(factor) };
            if !page.of_assistant() {
                store::set_zoom(&page.tab.url, percent);
            }
        }
    }

    /// The user was on this page. The Noesys with the server keeps the history; a second window
    /// is another program, and its page tells the server.
    fn remember(&mut self, id: u32) {
        let here = self.keep.is_some();
        let Some(page) = self.get(id).filter(|p| !p.of_assistant()) else { return };
        if here {
            store::visit(&page.tab.url, &page.tab.title);
        } else {
            let visit = json!({"visit": {"url": page.tab.url, "title": page.tab.title}});
            self.say(visit);
        }
    }

    fn ended(&mut self, id: u32, nav: u64, error: Option<i32>, status: i32) {
        self.look(id);
        // Another page has begun to load meanwhile.
        let Some(page) = self.get(id).filter(|p| p.nav == nav) else { return };
        page.tab.loading = false;
        page.tab.status = status;
        let http = page.or.take();
        match error {
            None => self.remember(id),
            Some(e) => {
                // Of an address that was refused on the way it says only that it was stopped.
                page.tab.failed.get_or_insert_with(|| reason(e).into());
                if let Some(http) = http.filter(|_| no_answer(e)) {
                    self.go(id, http);
                }
            }
        }
    }

    fn set_icon(&mut self, id: u32, icon: Option<String>) {
        if let Some(page) = self.get(id).filter(|p| p.icon != icon) {
            page.icon = icon.clone();
            self.say(json!({"icon": {"tab": id, "src": icon}}));
        }
    }

    fn fetch_icon(&mut self, id: u32) {
        let tell = self.tell.clone();
        let Some(web) = self.get(id).and_then(|p| p.view.as_ref()).and_then(|v| v.web.cast::<ICoreWebView2_15>().ok()) else { return };
        if text(|p| unsafe { web.FaviconUri(p) }).is_empty() {
            return self.set_icon(id, None);
        }
        let done = GetFaviconCompletedHandler::create(Box::new(move |_, stream: Option<IStream>| {
            tell(Told::Icon(id, stream.map(|s| bytes_of(&s)).unwrap_or_default()));
            Ok(())
        }));
        let _ = unsafe { web.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &done) };
    }

    fn died(&mut self, id: u32, all: bool) {
        if all {
            // Nothing of it works any more. Tabs get new views when they are looked at again.
            self.env = Env::Missing;
        }
        for page in self.tabs.iter_mut().filter(|p| all || p.tab.id == id) {
            (page.tab.loading, page.tab.audio) = (false, false);
            page.tab.dead = page.view.is_some();
            if let Some(view) = page.view.take_if(|_| all) {
                view.close();
            }
        }
        self.arrange();
    }

    fn key(&mut self, id: u32, name: &'static str) {
        match name {
            "close" => self.leave(id),
            "reopen" => self.reopen(),
            "next" => self.step(1),
            "previous" => self.step(-1),
            "last" => {
                if let Some(id) = self.tabs.last().map(|p| p.tab.id) {
                    self.select(id);
                }
            }
            "downloads" => self.wish(Wish::Downloads { tab: id }),
            "unzoom" => self.wish(Wish::Zoom { tab: id, percent: 100 }),
            "new" | "address" | "star" | "history" | "toggle" | "terminal" => {
                if name == "new" {
                    let id = self.add(None);
                    self.select(id);
                }
                // The rest is the page's, and it needs the keyboard for that.
                self.focus_page();
                self.say(json!({"key": if name == "new" { "address" } else { name }}));
            }
            number => {
                let at = number.parse::<usize>().ok().and_then(|n| self.tabs.get(n - 1)).map(|p| p.tab.id);
                if let Some(id) = at {
                    self.select(id);
                }
            }
        }
        // In a tab, the keyboard stays with the page that is in front now.
        if matches!(name, "reopen" | "next" | "previous" | "last") || name.parse::<u8>().is_ok() {
            self.hand_over();
        }
    }

    fn picked(&mut self, id: u32, pick: Pick) {
        match pick {
            Pick::Open(url) => {
                let Some(page) = self.get(id) else { return };
                let (chat, lent, rules) = (page.tab.chat.clone(), page.tab.lent, page.rules.clone());
                if let Some(why) = rules.refuse(&url) {
                    return self.sorry(format!("This address was not opened: {why}"));
                }
                let new = self.add(Some(id));
                if let Some(page) = self.get(new).filter(|_| !lent) {
                    (page.tab.chat, page.rules) = (chat, rules);
                }
                self.go(new, url);
            }
            Pick::Search(words) => {
                let new = self.add(Some(id));
                let url = address::search(&words, &super::settings().engine);
                self.select(new);
                self.go(new, url);
            }
            Pick::Quote(text) => {
                let Some(page) = self.get(id) else { return };
                let (url, title) = (page.tab.url.clone(), page.tab.title.clone());
                self.say(json!({"quote": {"text": text, "url": url, "title": title}}));
            }
            Pick::Page => self.say(json!({"key": "take"})),
        }
    }

    /// Tabs that nobody has looked at for long give their memory back.
    fn put_to_sleep(&mut self) {
        for page in &mut self.tabs {
            let rests = page.hands == 0 && !page.asleep && !page.tab.audio && !page.tab.loading && page.seen.is_none_or(|t| t.elapsed() > SLEEPS_AFTER);
            let Some(view) = page.view.as_ref().filter(|v| rests && v.at == At::Nowhere) else { continue };
            page.asleep = true;
            if let Ok(web) = view.web.cast::<ICoreWebView2_3>() {
                let _ = unsafe { web.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())))) };
            }
        }
    }

    /// Tell the page and the assistant how the tabs are, and keep them for the next start.
    fn show(&mut self) {
        let tabs: Vec<Tab> = self.tabs.iter().map(|p| p.tab.clone()).filter(|t| !HELPERS.contains(&t.id)).collect();
        let now = json!({"tabs": tabs, "active": self.active, "closed": !self.closed.is_empty()});
        if now != self.told {
            self.say(now.clone());
            self.told = now;
        }
        super::show(tabs, self.active);
        let active = self.active;
        if let Some(keep) = self.keep.as_mut() {
            let user = self.tabs.iter().filter(|p| !p.of_assistant() && !p.tab.url.is_empty() && p.tab.url != "about:blank");
            let kept: Vec<Kept> = user.map(|p| Kept { url: p.tab.url.clone(), title: p.tab.title.clone(), active: active == Some(p.tab.id) }).collect();
            keep.put(serde_json::to_vec(&kept).unwrap_or_default());
        }
    }

    // ------------------------------------------------------------ the window

    /// Lists and menus of the pages are windows of their own and must come along.
    pub fn moved(&self) {
        for view in self.tabs.iter().filter_map(|p| p.view.as_ref()) {
            let _ = unsafe { view.controller.NotifyParentWindowPositionChanged() };
        }
    }

    pub fn resized(&mut self) {
        if self.full.is_some() {
            self.arrange();
        }
    }

    /// The app ends.
    pub fn end(&mut self) {
        if let Some(keep) = &self.keep {
            write(&keep.path, &keep.data);
        }
        store::save_now();
        for page in std::mem::take(&mut self.tabs) {
            page.view.into_iter().for_each(View::close);
        }
    }
}

/// What the user chose in the settings, as far as a view knows it. An older WebView2 doesn't
/// know all of it, and works without.
fn adjust(web: &ICoreWebView2, mine: bool, dark: bool) {
    let chosen = super::settings();
    unsafe {
        if let Ok(s) = web.Settings().and_then(|s| s.cast::<ICoreWebView2Settings4>()) {
            let _ = s.SetIsPasswordAutosaveEnabled(chosen.passwords && !mine);
            let _ = s.SetIsGeneralAutofillEnabled(!mine);
        }
        let Ok(profile) = web.cast::<ICoreWebView2_13>().and_then(|w| w.Profile()) else { return };
        let _ = profile.SetPreferredColorScheme(if dark { COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK } else { COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT });
        if let Ok(profile) = profile.cast::<ICoreWebView2Profile3>() {
            let _ = profile.SetPreferredTrackingPreventionLevel(if chosen.strict { COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT } else { COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BALANCED });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_keeps_the_keys_that_are_not_the_browsers() {
        let key = |c: char, ctrl, shift, alt| shortcut(c as u32, ctrl, shift, alt);
        assert_eq!(key('T', true, false, false), Some("new"));
        assert_eq!(key('T', true, true, false), Some("reopen"));
        assert_eq!(key('3', true, false, false), Some("3"));
        assert_eq!(key('9', true, false, false), Some("last"));
        assert_eq!(key('D', false, false, true), Some("address"));
        assert_eq!(shortcut(0x09, true, true, false), Some("previous"));
        assert_eq!(shortcut(0xc0, true, false, false), Some("terminal"));
        // Typing, copying, and AltGr, which is Ctrl and Alt.
        for no in [key('T', false, false, false), key('C', true, false, false), key('F', true, false, false), key('L', true, false, true), shortcut(0x09, false, false, false)] {
            assert_eq!(no, None);
        }
    }

    #[test]
    fn what_the_console_says_is_one_line() {
        let text = |e: Option<Event>| match e {
            Some(Event::Console(kind, text)) => format!("{kind}: {text}"),
            _ => String::new(),
        };
        let args = json!({"type": "warning", "args": [{"type": "string", "value": "a"}, {"type": "number", "value": 2}, {"type": "object", "description": "Array(3)"}, {"type": "undefined"}]});
        assert_eq!(text(said(&args)), "warning: a 2 Array(3) undefined");
        let error = json!({"exceptionDetails": {"text": "Uncaught", "url": "http://localhost/a.js", "lineNumber": 4, "exception": {"description": "TypeError: x is not a function"}}});
        assert_eq!(text(thrown(&error)), "error: TypeError: x is not a function (http://localhost/a.js:5)");
        let missing = json!({"entry": {"level": "error", "text": "Failed to load resource: 404", "url": "http://localhost/b.png"}});
        assert_eq!(text(logged(&missing)), "error: Failed to load resource: 404 (http://localhost/b.png)");
        assert!(logged(&json!({"entry": {"level": "verbose", "text": "x"}})).is_none());
        assert!(logged(&json!({"entry": {"level": "error", "text": "Failed to load resource: 404", "url": "http://localhost/favicon.ico"}})).is_none());
    }

    #[test]
    fn the_page_says_what_it_wants() {
        let wish = |v: Value| format!("{:?}", serde_json::from_value::<Wish>(v));
        assert_eq!(wish(json!({"do": "room", "room": {"x": 1, "y": 2, "w": 3, "h": 4}})), "Ok(Room { room: Some(Room { x: 1, y: 2, w: 3, h: 4, holes: [] }) })");
        assert_eq!(wish(json!({"do": "room", "room": null})), "Ok(Room { room: None })");
        assert_eq!(wish(json!({"do": "new"})), "Ok(New { text: \"\", behind: false })");
        assert!(wish(json!({"do": "format"})).starts_with("Err"));
    }
}

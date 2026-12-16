//! WRisp - a memory-frugal browser shell.
//!
//! Rust owns the window, tabs and memory policy. Rendering is delegated to the
//! system WebView2 engine. Memory is saved in two stages: a hidden tab is first
//! "napped" (trimmed and paused, state kept) and much later destroyed.

// GUI app: do not open a console window when launched by double-click.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod settings;
mod ext;
mod register;
mod theme;
mod store;
#[cfg(windows)]
mod winhooks;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use settings::Settings;
use store::Bookmark;
use sysinfo::{Pid, ProcessesToUpdate, System};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{ElementState, Event, MouseButton, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{CursorIcon, ResizeDirection, Window, WindowBuilder};
use wry::dpi::{LogicalPosition, LogicalSize as WLogicalSize};
use wry::{NewWindowResponse, Rect, WebView, WebViewBuilder};

const CHROME_HEIGHT: f64 = 76.0;
/// Invisible resize border around the frameless window (logical px).
const BORDER: f64 = 5.0;
const UI_HTML: &str = include_str!("ui.html");
const START_HTML: &str = include_str!("start.html");
const SETTINGS_HTML: &str = include_str!("settings.html");
const HISTORY_HTML: &str = include_str!("history.html");
const BOOKMARKS_HTML: &str = include_str!("bookmarks.html");
/// Height of one omnibox suggestion row (logical px); must match ui.html.
const SUGGEST_ROW: f64 = 36.0;

/// Built-in pages (`wrisp://...`). They are ordinary tabs, so they nap and are
/// destroyed like any other and cost nothing while closed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Settings,
    History,
    Bookmarks,
}

fn page_of(url: &str) -> Option<Page> {
    match url {
        "wrisp://settings" => Some(Page::Settings),
        "wrisp://history" => Some(Page::History),
        "wrisp://bookmarks" => Some(Page::Bookmarks),
        _ => None,
    }
}

fn page_url(p: Page) -> &'static str {
    match p {
        Page::Settings => "wrisp://settings",
        Page::History => "wrisp://history",
        Page::Bookmarks => "wrisp://bookmarks",
    }
}

fn page_html(p: Page) -> &'static str {
    match p {
        Page::Settings => SETTINGS_HTML,
        Page::History => HISTORY_HTML,
        Page::Bookmarks => BOOKMARKS_HTML,
    }
}

// Same args for every webview (WebView2 requires a shared environment).
#[cfg(windows)]
/// Whether extension support was switched on at startup (must stay fixed for the whole run).
static EXT_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Read once at startup: browser flags cannot change while WebView2 is running.
static BLOCK_AUTOPLAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn browser_args() -> String {
    let mut a = String::from(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --renderer-process-limit=3 \
         --disable-background-networking --disable-component-update --disable-sync \
         --js-flags=--max-old-space-size=768 \
         --enable-features=IntensiveWakeUpThrottling:grace_period_seconds/10,ThrottleDisplayNoneAndVisibilityHiddenCrossOriginIframes",
    );
    // "Block all autoplay" also stops muted videos; otherwise only ones with sound.
    a.push_str(if BLOCK_AUTOPLAY.load(std::sync::atomic::Ordering::Relaxed) {
        " --autoplay-policy=user-gesture-required"
    } else {
        " --autoplay-policy=document-user-activation-required"
    });
    // Test hook: WRISP_CDP_PORT opens the DevTools protocol on localhost.
    if let Ok(port) = std::env::var("WRISP_CDP_PORT") {
        if port.parse::<u16>().is_ok() {
            a.push_str(&format!(" --remote-debugging-port={port} --remote-allow-origins=*"));
        }
    }
    // Diagnostic switch: WRISP_LOWEND=1 turns Chromium's low-end device mode on.
    if std::env::var_os("WRISP_LOWEND").is_some() {
        a.push_str(" --enable-low-end-device-mode");
    }
    a
}

// Injected into every web page so shortcuts work while the page has focus.
const HOTKEY_JS: &str = r#"
(function () {
  if (window.top !== window) return;
  window.addEventListener('keydown', function (e) {
    var k = e.key.toLowerCase(), m = null;
    if (e.key === 'F12') m = 'devtools';
    else if (e.ctrlKey && !e.altKey && !e.metaKey) {
      if (e.shiftKey && (k === 'i' || k === 'j')) m = 'devtools';
      else if (k === 't' && !e.shiftKey) m = 'new';
      else if (k === 't') m = 'reopen';
      else if (k === 'n' && e.shiftKey) m = 'newprivate';
      else if (k === 'w' && !e.shiftKey) m = 'closeactive';
      else if (k === 'l' && !e.shiftKey) m = 'focusurl';
      else if (e.key === ',') m = 'opensettings';
      else if (k === 'h' && !e.shiftKey) m = 'openhistory';
      else if (k === 'o' && e.shiftKey) m = 'openbookmarks';
      else if (k === 'd' && !e.shiftKey) m = 'togglebookmark';
      else if (k === 'j' && !e.shiftKey) m = 'opendownloads';
      else if (e.shiftKey && e.key === 'Delete') m = 'deletedata';
      else if (e.key === 'Tab') m = e.shiftKey ? 'prev' : 'next';
    }
    if (m) { e.preventDefault(); window.ipc.postMessage(JSON.stringify({ t: m })); }
  }, true);
})();
"#;

fn light_sleep(_v: &WebView) {
    #[cfg(windows)]
    winhooks::light_sleep(_v);
}

fn playing_audio(_v: &WebView) -> bool {
    #[cfg(windows)]
    {
        winhooks::playing_audio(_v)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn wake(_v: &WebView) {
    #[cfg(windows)]
    winhooks::wake(_v);
}

#[derive(Debug)]
enum UserEvent {
    /// Raw message from the browser chrome (toolbar) webview.
    Ui(String),
    /// Message from a page: (sending tab id, message).
    Hot(u32, UiMsg),
    /// A page asked for a new window: (sending tab id, url).
    OpenTab(u32, String),
    Navigated(u32, String),
    Title(u32, String),
    Favicon(u32, String),
    /// Page zoom of a tab changed (percent).
    Zoom(u32, u32),
    Quit,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum UiMsg {
    Ready,
    New,
    Switch { id: u32 },
    /// Right-click on a tab (toolbar only).
    TabMenu { id: u32 },
    Close { id: u32 },
    CloseActive,
    Next,
    Prev,
    FocusUrl,
    Adblock,
    Reopen,
    ZoomReset,
    NewPrivate,
    RegisterBrowser,
    /// Only sent by the menu: no page is allowed to post it.
    OpenExtension { url: String },
    Devtools,
    OpenSettings,
    SettingsGet,
    ExtScan,
    ExtList,
    ExtImport { ids: Vec<String> },
    ExtToggle { id: String, enabled: bool },
    ExtRemove { id: String },
    SettingsSet { settings: Settings },
    OpenHistory,
    Menu,
    OpenDownloads,
    DeleteData,
    ClearWebData,
    OpenBookmarks,
    ToggleBookmark,
    Suggest { q: String },
    SuggestClose,
    HistoryQuery { q: String },
    HistoryDelete { url: String },
    HistoryClear { range: String },
    BookmarksGet,
    BookmarkRemove { url: String },
    BookmarkImport,
    OpenUrl { url: String },
    Drag,
    Minimize,
    ToggleMax,
    CloseWindow,
    Go { url: String },
    Back,
    Fwd,
    Reload,
}

#[derive(Serialize, Deserialize)]
struct SavedTab {
    url: String,
    title: String,
    #[serde(default)]
    pinned: bool,
}

#[derive(Serialize, Deserialize)]
struct Session {
    tabs: Vec<SavedTab>,
    active: usize,
}

fn session_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("WRisp").join("session.json"))
}

struct Tab {
    id: u32,
    url: String,
    title: String,
    view: Option<WebView>,
    last_active: Instant,
    /// Stage 1 sleep reached: page alive but trimmed/paused.
    nap: bool,
    /// Visit waiting to be written to history (url, title, when the title arrived).
    log: Option<(String, String, Instant)>,
    logged_url: String,
    /// InPrivate tab: not in history, session or the reopen list.
    private: bool,
    /// Pinned tabs sit first, show only their icon and survive "close others".
    pinned: bool,
    favicon: String,
    /// Page zoom in percent.
    zoom: u32,
}

impl Tab {
    fn new(id: u32, url: &str, title: &str) -> Tab {
        Tab { id, url: url.to_string(), title: title.to_string(), view: None, last_active: Instant::now(), nap: false, log: None, logged_url: String::new(), private: false, pinned: false, favicon: String::new(), zoom: 100 }
    }
}

struct App {
    window: Window,
    proxy: EventLoopProxy<UserEvent>,
    chrome: WebView,
    tabs: Vec<Tab>,
    active: u32,
    next_id: u32,
    settings: Settings,
    /// Environment overrides (benchmarking): seconds.
    env_sleep: Option<u64>,
    env_suspend: Option<u64>,
    env_no_pressure: bool,
    /// System is low on free RAM: sleep tabs sooner.
    pressure: bool,
    ram_mb: u64,
    free_mb: u64,
    total_mb: u64,
    sys: System,
    last_mem_poll: Instant,
    persist: bool,
    last_save: Instant,
    last_saved_json: String,
    cursor: PhysicalPosition<f64>,
    bookmarks: Vec<Bookmark>,
    /// Rows currently shown in the omnibox dropdown (0 = closed).
    suggest_rows: usize,
    started: Instant,
    /// Recently closed addresses, newest last.
    closed: Vec<String>,
    last_open_check: Instant,
    /// True while the window is minimized.
    minimized: bool,
    /// Test hook: WRISP_SUGGEST_TEST="query" runs one suggestion lookup and times it.
    suggest_test: Option<String>,
}

/// Host name of a web address; empty for built-in and blank pages.
fn host_of(url: &str) -> &str {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")).unwrap_or("");
    rest.split(['/', '?', '#', ':']).next().unwrap_or("")
}

/// The start page and WRisp's own pages (not web pages).
fn is_builtin(url: &str) -> bool {
    url.is_empty() || page_of(url).is_some()
}

fn is_openable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file:///")
}

/// The link Windows passed on the command line, if any.
fn url_argument() -> Option<String> {
    let arg = std::env::args().nth(1)?;
    if is_openable(&arg) {
        return Some(arg);
    }
    let p = std::path::absolute(&arg).ok()?;
    p.is_file().then(|| format!("file:///{}", p.to_string_lossy().replace('\\', "/").replace(' ', "%20")))
}

fn normalize_input(input: &str, settings: &Settings) -> String {
    let s = input.trim();
    if s.is_empty() {
        return String::new();
    }
    if page_of(s).is_some() {
        return s.to_string();
    }
    if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("file://") {
        return s.to_string();
    }
    if !s.contains(' ') && (s.contains('.') || s.starts_with("localhost")) {
        return format!("https://{s}");
    }
    let q: String = s
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    settings.search_url(&q)
}

impl App {
    fn border(&self) -> f64 {
        if self.window.is_maximized() { 0.0 } else { BORDER }
    }

    fn logical_size(&self) -> (f64, f64) {
        let size = self.window.inner_size().to_logical::<f64>(self.window.scale_factor());
        (size.width, size.height)
    }

    fn content_bounds(&self) -> Rect {
        let (w, h) = self.logical_size();
        let b = self.border();
        Rect {
            position: LogicalPosition::new(b, b + CHROME_HEIGHT).into(),
            size: WLogicalSize::new((w - 2.0 * b).max(1.0), (h - CHROME_HEIGHT - 2.0 * b).max(1.0)).into(),
        }
    }

    fn chrome_bounds(&self) -> Rect {
        let (w, _) = self.logical_size();
        let b = self.border();
        // The toolbar grows downward while the suggestion list is open.
        let extra = if self.suggest_rows > 0 { self.suggest_rows as f64 * SUGGEST_ROW + 10.0 } else { 0.0 };
        Rect {
            position: LogicalPosition::new(b, b).into(),
            size: WLogicalSize::new((w - 2.0 * b).max(1.0), CHROME_HEIGHT + extra).into(),
        }
    }

    /// Which resize edge (if any) is under the cursor. Only the invisible border
    /// strip belongs to the window itself; the webviews cover the rest.
    fn edge_at(&self, pos: PhysicalPosition<f64>) -> Option<ResizeDirection> {
        if self.window.is_maximized() {
            return None;
        }
        let size = self.window.inner_size();
        let (w, h) = (size.width as f64, size.height as f64);
        let b = (BORDER * self.window.scale_factor()).max(3.0);
        let (l, r, t, bt) = (pos.x < b, pos.x > w - b, pos.y < b, pos.y > h - b);
        match (l, r, t, bt) {
            (true, _, true, _) => Some(ResizeDirection::NorthWest),
            (_, true, true, _) => Some(ResizeDirection::NorthEast),
            (true, _, _, true) => Some(ResizeDirection::SouthWest),
            (_, true, _, true) => Some(ResizeDirection::SouthEast),
            (true, ..) => Some(ResizeDirection::West),
            (_, true, ..) => Some(ResizeDirection::East),
            (_, _, true, _) => Some(ResizeDirection::North),
            (_, _, _, true) => Some(ResizeDirection::South),
            _ => None,
        }
    }

    fn build_view(&self, id: u32, url: &str) -> Option<WebView> {
        let nav_proxy = self.proxy.clone();
        let title_proxy = self.proxy.clone();
        let ipc_proxy = self.proxy.clone();
        let win_proxy = self.proxy.clone();
        let page = page_of(url);
        let internal = page.is_some();
        let private = self.tabs.iter().any(|t| t.id == id && t.private);
        let mut b = WebViewBuilder::new()
            .with_incognito(private)
            .with_hotkeys_zoom(true)
            .with_bounds(self.content_bounds())
            .with_devtools(self.settings.devtools)
            // Pages may only send a small set of shortcut messages. Each built-in
            // page may additionally send only its own data messages.
            .with_ipc_handler(move |req| {
                if let Ok(m) = serde_json::from_str::<UiMsg>(req.body()) {
                    let ok = match &m {
                        UiMsg::New | UiMsg::CloseActive | UiMsg::Next | UiMsg::Prev | UiMsg::FocusUrl
                        | UiMsg::Devtools | UiMsg::OpenSettings | UiMsg::OpenHistory | UiMsg::OpenBookmarks
                        | UiMsg::ToggleBookmark | UiMsg::OpenDownloads | UiMsg::DeleteData | UiMsg::Reopen | UiMsg::NewPrivate => true,
                        UiMsg::SettingsGet | UiMsg::SettingsSet { .. } | UiMsg::ExtScan | UiMsg::ExtList | UiMsg::ExtImport { .. }
                        | UiMsg::ExtToggle { .. } | UiMsg::ExtRemove { .. } | UiMsg::RegisterBrowser => page == Some(Page::Settings),
                        UiMsg::HistoryQuery { .. } | UiMsg::HistoryDelete { .. } | UiMsg::HistoryClear { .. }
                        | UiMsg::ClearWebData => {
                            page == Some(Page::History)
                        }
                        UiMsg::BookmarksGet | UiMsg::BookmarkRemove { .. } | UiMsg::BookmarkImport => {
                            page == Some(Page::Bookmarks)
                        }
                        UiMsg::OpenUrl { .. } => matches!(page, Some(Page::History) | Some(Page::Bookmarks)),
                        _ => false,
                    };
                    if ok {
                        let _ = ipc_proxy.send_event(UserEvent::Hot(id, m));
                    }
                }
            })
            .with_document_title_changed_handler(move |t| {
                let _ = title_proxy.send_event(UserEvent::Title(id, t));
            });
        if internal {
            // The settings page never navigates anywhere.
            b = b.with_navigation_handler(|u| u.starts_with("data:") || u.starts_with("about:"));
        } else {
            b = b
                .with_initialization_script(HOTKEY_JS)
                .with_new_window_req_handler(move |u, _features| {
                    let _ = win_proxy.send_event(UserEvent::OpenTab(id, u));
                    NewWindowResponse::Deny
                })
                .with_navigation_handler(move |u| {
                    let _ = nav_proxy.send_event(UserEvent::Navigated(id, u));
                    true
                });
        }
        #[cfg(windows)]
        {
            use wry::WebViewBuilderExtWindows;
            b = b.with_additional_browser_args(browser_args());
            // Same data folder as the toolbar view, so the flag must match (always on:
            // it is also what lets WRisp remove stale extensions from the profile).
            b = b.with_browser_extensions_enabled(true);
        }
        b = if let Some(p) = page {
            b.with_html(theme::apply(page_html(p), self.settings.light()))
        } else if url.is_empty() {
            b.with_html(theme::apply(&START_HTML.replace("{{VERSION}}", env!("CARGO_PKG_VERSION")), self.settings.light()))
        } else {
            b.with_url(url)
        };
        let view = b.build_as_child(&self.window).ok()?;
        #[cfg(windows)]
        {
            let proxy = self.proxy.clone();
            winhooks::watch_zoom(&view, move |percent| {
                let _ = proxy.send_event(UserEvent::Zoom(id, percent));
            });
        }
        #[cfg(windows)]
        if !internal {
            winhooks::install_adblock(&view);
            let proxy = self.proxy.clone();
            winhooks::watch_favicon(&view, move |uri| {
                let _ = proxy.send_event(UserEvent::Favicon(id, uri));
            });
        }
        Some(view)
    }

    fn new_tab(&mut self, url: &str) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab::new(id, url, ""));
        self.activate(id);
    }

    fn new_private_tab(&mut self, url: &str) {
        let id = self.next_id;
        self.next_id += 1;
        let mut t = Tab::new(id, url, "");
        t.private = true;
        self.tabs.push(t);
        self.activate(id);
    }

    /// A link handed over by a second WRisp process (or just "come to the front").
    /// Safety net for the zoom badge: the change event is not raised in every case.
    fn sync_zoom(&mut self) {
        #[cfg(windows)]
        {
            let active = self.active;
            let Some(t) = self.tabs.iter_mut().find(|t| t.id == active) else { return };
            let Some(percent) = t.view.as_ref().and_then(winhooks::zoom_percent) else { return };
            if percent != t.zoom {
                t.zoom = percent;
                self.push_state();
            }
        }
    }

    /// A link handed over by a second WRisp process (or just "come to the front").
    fn check_open_request(&mut self) {
        if self.last_open_check.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_open_check = Instant::now();
        let Some(path) = store::dir().map(|d| d.join("open-url.txt")) else { return };
        let Ok(url) = std::fs::read_to_string(&path) else { return };
        let _ = std::fs::remove_file(&path);
        if is_openable(url.trim()) {
            self.new_tab(url.trim());
        }
        self.window.set_minimized(false);
        self.window.set_focus();
    }

    /// The "three dots" menu. A native popup: it costs nothing until opened.
    fn show_menu(&mut self) {
        #[cfg(windows)]
        {
            use tao::platform::windows::WindowExtWindows;
            use winhooks::Entry;
            fn label(s: &str) -> String {
                let mut t: String = s.chars().take(48).collect();
                if s.chars().count() > 48 {
                    t.push('\u{2026}');
                }
                t.replace('&', "&&").replace('\t', " ")
            }
            // Each clickable row gets an id: its index in `actions` plus one.
            let mut actions: Vec<UiMsg> = Vec::new();
            let mut item = |text: String, m: UiMsg| {
                actions.push(m);
                Entry::Item(text, actions.len())
            };
            let new_tab = item("New tab\tCtrl+T".into(), UiMsg::New);
            let private = item("New private tab\tCtrl+Shift+N".into(), UiMsg::NewPrivate);
            let reopen = item("Reopen closed tab\tCtrl+Shift+T".into(), UiMsg::Reopen);

            let mut history = vec![item("Show all history\tCtrl+H".into(), UiMsg::OpenHistory)];
            let mut seen: Vec<String> = Vec::new();
            for v in store::recent_visits("", 40) {
                if seen.len() >= 8 {
                    break;
                }
                if !seen.contains(&v.u) {
                    if seen.is_empty() {
                        history.push(Entry::Separator);
                    }
                    let text = label(if v.t.is_empty() { &v.u } else { &v.t });
                    history.push(item(text, UiMsg::OpenUrl { url: v.u.clone() }));
                    seen.push(v.u);
                }
            }

            let mut marks = vec![
                item("Bookmark this page\tCtrl+D".into(), UiMsg::ToggleBookmark),
                item("Manage bookmarks\tCtrl+Shift+O".into(), UiMsg::OpenBookmarks),
            ];
            if !self.bookmarks.is_empty() {
                marks.push(Entry::Separator);
            }
            for b in self.bookmarks.iter().rev().take(20) {
                let text = label(if b.title.is_empty() { &b.url } else { &b.title });
                marks.push(item(text, UiMsg::OpenUrl { url: b.url.clone() }));
            }

            let mut extensions = vec![item("Manage extensions".into(), UiMsg::OpenSettings)];
            for (i, (name, url)) in ext::pages().into_iter().enumerate() {
                if i == 0 {
                    extensions.push(Entry::Separator);
                }
                extensions.push(item(label(&name), UiMsg::OpenExtension { url }));
            }
            let downloads = item("Downloads\tCtrl+J".into(), UiMsg::OpenDownloads);
            let delete = item("Delete browsing data\tCtrl+Shift+Del".into(), UiMsg::DeleteData);
            let settings = item("Settings\tCtrl+,".into(), UiMsg::OpenSettings);
            let menu = [
                new_tab,
                private,
                reopen,
                Entry::Separator,
                Entry::Sub("History".into(), history),
                Entry::Sub("Bookmarks".into(), marks),
                Entry::Sub("Extensions".into(), extensions),
                downloads,
                delete,
                Entry::Separator,
                settings,
            ];
            if let Some(id) = winhooks::popup_menu(self.window.hwnd() as isize, &menu, true) {
                if id >= 1 && id <= actions.len() {
                    let m = actions.swap_remove(id - 1);
                    self.handle_msg(m);
                }
            }
        }
    }

    fn open_page(&mut self, p: Page) {
        let url = page_url(p);
        match self.tabs.iter().find(|t| t.url == url).map(|t| t.id) {
            Some(id) => self.activate(id),
            None => self.new_tab(url),
        }
    }

    fn focus_url(&self) {
        let _ = self.chrome.focus();
        let _ = self.chrome.evaluate_script("document.getElementById('url').focus()");
    }

    fn activate(&mut self, id: u32) {
        if !self.tabs.iter().any(|t| t.id == id) {
            return;
        }
        // Hide the previous tab.
        if let Some(prev) = self.tabs.iter_mut().find(|t| t.id == self.active) {
            if let Some(v) = &prev.view {
                let _ = v.set_visible(false);
            }
            // Built-in pages and the start page rebuild in a blink: free them at once.
            if prev.id != id && is_builtin(&prev.url) {
                prev.view = None;
                prev.nap = false;
            }
            prev.last_active = Instant::now();
        }
        self.active = id;
        let idx = self.tabs.iter().position(|t| t.id == id).unwrap();
        if self.tabs[idx].view.is_none() {
            let url = self.tabs[idx].url.clone();
            let view = self.build_view(id, &url);
            self.tabs[idx].view = view;
            self.tabs[idx].zoom = 100; // a fresh webview starts unzoomed
        } else if let Some(v) = &self.tabs[idx].view {
            if self.tabs[idx].nap {
                wake(v);
            }
            let _ = v.set_visible(true);
            let _ = v.set_bounds(self.content_bounds());
        }
        self.tabs[idx].nap = false;
        self.tabs[idx].last_active = Instant::now();
        self.sync_mute();
        self.push_state();
    }

    fn cycle_tab(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        if n < 2 {
            return;
        }
        let cur = self.tabs.iter().position(|t| t.id == self.active).unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(n) as usize;
        let id = self.tabs[next].id;
        self.activate(id);
    }

    fn close_tab(&mut self, id: u32) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else { return };
        let gone = self.tabs.remove(idx); // dropping the WebView frees its memory
        if !gone.private && !gone.url.is_empty() {
            self.closed.push(gone.url.clone());
            if self.closed.len() > 20 {
                self.closed.remove(0);
            }
        }
        if self.tabs.is_empty() {
            self.new_tab("");
            return;
        }
        if self.active == id {
            let next = self.tabs[idx.min(self.tabs.len() - 1)].id;
            self.active = 0;
            self.activate(next);
        } else {
            self.push_state();
        }
    }

    fn is_muted(&self, url: &str) -> bool {
        let host = host_of(url);
        !host.is_empty() && self.settings.muted_sites.iter().any(|h| h == host)
    }

    fn sync_mute(&self) {
        #[cfg(windows)]
        for t in &self.tabs {
            if let Some(v) = &t.view {
                winhooks::set_muted(v, self.is_muted(&t.url));
            }
        }
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.pinned).count()
    }

    /// Open a tab at `at`, never in among the pinned ones.
    fn insert_tab(&mut self, at: usize, url: &str, private: bool) {
        let id = self.next_id;
        self.next_id += 1;
        let mut t = Tab::new(id, url, "");
        t.private = private;
        let at = at.clamp(self.pinned_count(), self.tabs.len());
        self.tabs.insert(at, t);
        self.activate(id);
    }

    /// The right-click menu of a tab.
    fn tab_menu(&mut self, id: u32) {
        #[cfg(windows)]
        {
            use tao::platform::windows::WindowExtWindows;
            use winhooks::Entry;
            let Some(idx) = self.tabs.iter().position(|t| t.id == id) else { return };
            let t = &self.tabs[idx];
            let (url, private, pinned) = (t.url.clone(), t.private, t.pinned);
            let muted = self.is_muted(&url);
            let others: Vec<u32> = self.tabs.iter().filter(|t| t.id != id && !t.pinned).map(|t| t.id).collect();
            let right: Vec<u32> = self.tabs.iter().skip(idx + 1).filter(|t| !t.pinned).map(|t| t.id).collect();
            let item = |on: bool, text: &str, n: usize| if on { Entry::Item(text.into(), n) } else { Entry::Grayed(text.into()) };
            let menu = [
                item(true, "New tab to the right", 1),
                Entry::Separator,
                item(true, "Reload\tCtrl+R", 2),
                item(true, "Duplicate", 3),
                item(true, if pinned { "Unpin" } else { "Pin" }, 4),
                item(!host_of(&url).is_empty(), if muted { "Unmute site" } else { "Mute site" }, 5),
                Entry::Separator,
                item(true, "Close\tCtrl+W", 6),
                item(!others.is_empty(), "Close other tabs", 7),
                item(!right.is_empty(), "Close tabs to the right", 8),
                Entry::Separator,
                item(!self.closed.is_empty(), "Reopen closed tab\tCtrl+Shift+T", 9),
            ];
            match winhooks::popup_menu(self.window.hwnd() as isize, &menu, false) {
                Some(1) => {
                    self.insert_tab(idx + 1, "", false);
                    self.focus_url();
                }
                Some(2) => {
                    self.activate(id);
                    if let Some(v) = self.active_view() {
                        let _ = v.reload();
                    }
                }
                Some(3) => self.insert_tab(idx + 1, &url, private),
                Some(4) => {
                    // Pinning moves to the end of the pinned group; unpinning to just after it.
                    let mut t = self.tabs.remove(idx);
                    t.pinned = !pinned;
                    let at = self.pinned_count();
                    self.tabs.insert(at, t);
                    self.push_state();
                }
                Some(5) => {
                    let host = host_of(&url).to_string();
                    if muted {
                        self.settings.muted_sites.retain(|h| *h != host);
                    } else {
                        self.settings.muted_sites.push(host);
                    }
                    settings::save(&self.settings);
                    self.sync_mute();
                    self.push_state();
                }
                Some(6) => self.close_tab(id),
                Some(n @ (7 | 8)) => {
                    let gone = if n == 7 { others } else { right };
                    if gone.contains(&self.active) {
                        self.activate(id);
                    }
                    for g in gone {
                        self.close_tab(g);
                    }
                }
                Some(9) => self.handle_msg(UiMsg::Reopen),
                _ => {}
            }
        }
    }

    fn active_view(&self) -> Option<&WebView> {
        self.tabs.iter().find(|t| t.id == self.active).and_then(|t| t.view.as_ref())
    }

    fn active_host(&self) -> String {
        self.tabs.iter().find(|t| t.id == self.active).map_or("", |t| host_of(&t.url)).to_string()
    }

    fn active_page(&self) -> Option<Page> {
        self.tabs.iter().find(|t| t.id == self.active).and_then(|t| page_of(&t.url))
    }

    /// While minimized the foreground tab is napped too (unless it plays audio).
    fn sync_minimized(&mut self) {
        let min = self.window.is_minimized();
        let active = self.active;
        let changed = min != self.minimized;
        self.minimized = min;
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == active) else { return };
        let Some(v) = &t.view else { return };
        if min {
            if !t.nap && !playing_audio(v) {
                // WebView2 only suspends a hidden view.
                let _ = v.set_visible(false);
                light_sleep(v);
                t.nap = true;
            }
        } else if changed {
            if t.nap {
                wake(v);
                t.nap = false;
            }
            let _ = v.set_visible(true);
            self.push_state();
        }
    }

    fn suspend_idle_tabs(&mut self) {
        let sleep = Duration::from_secs(self.env_sleep.unwrap_or(self.settings.sleep_secs));
        let suspend = Duration::from_secs(self.env_suspend.unwrap_or(self.settings.destroy_mins * 60));
        // Under memory pressure everything happens 4x sooner.
        let (destroy_after, nap_after) = if self.pressure {
            ((suspend / 4).max(Duration::from_secs(20)), (sleep / 4).max(Duration::from_secs(5)))
        } else {
            (suspend, sleep)
        };
        let active = self.active;
        let mut changed = false;
        // Keep only the most recently used tabs fully awake.
        let mut awake: Vec<(Instant, u32)> = self
            .tabs
            .iter()
            .filter(|t| t.id != active && !t.nap && t.view.as_ref().is_some_and(|v| !playing_audio(v)))
            .map(|t| (t.last_active, t.id))
            .collect();
        awake.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, id) in awake.into_iter().skip(self.settings.max_awake.saturating_sub(1) as usize) {
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                if let Some(v) = &t.view {
                    light_sleep(v);
                    t.nap = true;
                    changed = true;
                }
            }
        }
        for t in self.tabs.iter_mut() {
            if t.id == active || t.view.is_none() {
                continue;
            }
            // A tab that is playing audio counts as in use and is never slept.
            if t.view.as_ref().is_some_and(playing_audio) {
                t.last_active = Instant::now();
                continue;
            }
            let idle = t.last_active.elapsed();
            if idle >= destroy_after {
                // Stage 2: destroy the webview, freeing its renderer memory.
                t.view = None;
                t.nap = false;
                changed = true;
            } else if idle >= nap_after && !t.nap {
                if let Some(v) = &t.view {
                    light_sleep(v);
                }
                t.nap = true;
                changed = true;
            }
        }
        if changed {
            self.push_state();
        }
    }

    fn push_state(&self) {
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .map(|t| {
                let marked = self.bookmarks.iter().any(|b| b.url == t.url);
                serde_json::json!({ "id": t.id, "url": t.url, "title": t.title, "asleep": t.view.is_none() && !is_builtin(&t.url), "nap": t.nap, "bookmarked": marked, "private": t.private, "pinned": t.pinned, "muted": self.is_muted(&t.url), "icon": t.favicon, "zoom": t.zoom })
            })
            .collect();
        let state = serde_json::json!({ "tabs": tabs, "active": self.active });
        let _ = self.chrome.evaluate_script(&format!("window.setState({state})"));
    }

    // ---- bookmarks, history, omnibox ----

    fn set_suggest_rows(&mut self, n: usize) {
        if n != self.suggest_rows {
            self.suggest_rows = n;
            let _ = self.chrome.set_bounds(self.chrome_bounds());
        }
        // The toolbar must be above the page while it overlaps it.
        #[cfg(windows)]
        if n > 0 {
            winhooks::raise(&self.chrome);
        }
    }

    fn suggest(&mut self, q: &str) {
        let items = if q.trim().is_empty() { Vec::new() } else { store::suggest(q, &self.bookmarks, 6) };
        self.set_suggest_rows(items.len());
        let json = serde_json::to_string(&items).unwrap_or_else(|_| "[]".into());
        let _ = self.chrome.evaluate_script(&format!("window.setSuggestions({json},{})", serde_json::json!(q)));
    }

    fn toggle_bookmark(&mut self) {
        let Some(t) = self.tabs.iter().find(|t| t.id == self.active) else { return };
        let url = t.url.clone();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        let title = if t.title.is_empty() { url.clone() } else { t.title.clone() };
        if let Some(i) = self.bookmarks.iter().position(|b| b.url == url) {
            self.bookmarks.remove(i);
        } else {
            self.bookmarks.push(Bookmark { title, url, added: store::now() });
        }
        store::save_bookmarks(&self.bookmarks);
        self.push_state();
        self.push_bookmarks_page();
    }

    fn push_bookmarks_page(&self) {
        if self.active_page() != Some(Page::Bookmarks) {
            return;
        }
        let Some(v) = self.active_view() else { return };
        let mut list = self.bookmarks.clone();
        list.sort_by(|a, b| b.added.cmp(&a.added));
        let json = serde_json::to_string(&list).unwrap_or_else(|_| "[]".into());
        let _ = v.evaluate_script(&format!("window.setBookmarks({json})"));
    }

    fn import_chrome_bookmarks(&mut self) {
        let found = store::read_chrome_bookmarks();
        let total = found.len();
        let mut added = 0usize;
        for b in found {
            if !self.bookmarks.iter().any(|x| x.url == b.url) {
                self.bookmarks.push(b);
                added += 1;
            }
        }
        if added > 0 {
            store::save_bookmarks(&self.bookmarks);
        }
        self.push_state();
        self.push_bookmarks_page();
        if let Some(v) = self.active_view() {
            let _ = v.evaluate_script(&format!("window.setImported({added},{total})"));
        }
    }

    fn history_query(&self, q: &str) {
        if self.active_page() != Some(Page::History) {
            return;
        }
        let Some(v) = self.active_view() else { return };
        let rows = store::recent_visits(q, 300);
        let json = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into());
        let _ = v.evaluate_script(&format!("window.setHistory({json},{})", serde_json::json!(q)));
    }

    /// Write visits whose title has settled for 2 s to the history log.
    fn flush_visit_log(&mut self) {
        if !self.persist {
            return;
        }
        for t in self.tabs.iter_mut() {
            let due = t.log.as_ref().is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(2));
            if !due {
                continue;
            }
            if let Some((u, title, _)) = t.log.take() {
                if u != t.logged_url && (u.starts_with("http://") || u.starts_with("https://")) {
                    store::record_visit(&u, &title);
                    t.logged_url = u;
                }
            }
        }
    }

    // ---- settings page ----

    fn blocked_count(&self) -> u64 {
        #[cfg(windows)]
        {
            winhooks::BLOCKED.load(std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    fn settings_js(&self, js: &str) {
        if self.active_page() == Some(Page::Settings) {
            if let Some(v) = self.active_view() {
                let _ = v.evaluate_script(js);
            }
        }
    }

    fn push_ext_list(&self) {
        let json = serde_json::to_string(&ext::installed()).unwrap_or_else(|_| "[]".into());
        let loaded = *EXT_ON.get().unwrap_or(&false);
        self.settings_js(&format!("window.setExtList({json},{loaded})"));
    }

    fn push_settings_page(&self) {
        if self.active_page() != Some(Page::Settings) {
            return;
        }
        let Some(v) = self.active_view() else { return };
        let _ = v.evaluate_script(&format!("window.setSettings({})", serde_json::to_string(&self.settings).unwrap_or_default()));
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .map(|t| {
                let state = if t.id == self.active {
                    "awake"
                } else if t.view.is_none() {
                    "asleep"
                } else if t.nap {
                    "napping"
                } else {
                    "awake"
                };
                serde_json::json!({ "title": t.title, "url": t.url, "state": state })
            })
            .collect();
        let diag = serde_json::json!({
            "ram_mb": self.ram_mb,
            "free_mb": self.free_mb,
            "total_mb": self.total_mb,
            "pressure": self.pressure,
            "blocked": self.blocked_count(),
            "webview2": wry::webview_version().unwrap_or_else(|_| "unknown".into()),
            "settings_path": settings::path().map(|p| p.display().to_string()),
            "tabs": tabs,
        });
        let _ = v.evaluate_script(&format!("window.setDiag({diag})"));
    }

    fn apply_settings(&mut self, mut s: Settings) {
        s.sanitize();
        // Changed outside the Settings page, which may hold an older copy.
        s.allow_ads = self.settings.allow_ads.clone();
        s.muted_sites = self.settings.muted_sites.clone();
        let themed = s.theme != self.settings.theme;
        self.settings = s;
        #[cfg(windows)]
        winhooks::ADBLOCK.store(self.settings.adblock, std::sync::atomic::Ordering::Relaxed);
        #[cfg(windows)]
        winhooks::set_allowed(self.settings.allow_ads.clone());
        settings::save(&self.settings);
        if themed {
            self.apply_theme();
        }
        self.last_mem_poll = Instant::now() - Duration::from_secs(60);
        self.push_settings_page();
    }

    /// Repaint everything WRisp draws itself; web pages follow the colour scheme.
    fn apply_theme(&mut self) {
        let light = self.settings.light();
        let _ = self.chrome.set_background_color(theme::background(light));
        let _ = self.chrome.load_html(&theme::apply(UI_HTML, light));
        #[cfg(windows)]
        winhooks::set_color_scheme(&self.chrome, light);
        #[cfg(windows)]
        winhooks::set_menu_theme(light);
        // Built-in pages and the start page are rebuilt with the new colours.
        for t in self.tabs.iter_mut() {
            if t.url.is_empty() || page_of(&t.url).is_some() {
                t.view = None;
                t.nap = false;
            }
        }
        self.activate(self.active);
    }

    // ---- session persistence ----

    fn snapshot(&self) -> Session {
        let kept: Vec<&Tab> = self.tabs.iter().filter(|t| !t.private).collect();
        let active = kept.iter().position(|t| t.id == self.active).unwrap_or(0);
        Session {
            tabs: kept.iter().map(|t| SavedTab { url: t.url.clone(), title: t.title.clone(), pinned: t.pinned }).collect(),
            active,
        }
    }

    fn save_session(&mut self, force: bool) {
        if !self.persist || !self.settings.restore_session || (!force && self.last_save.elapsed() < Duration::from_secs(3)) {
            return;
        }
        self.last_save = Instant::now();
        let Ok(json) = serde_json::to_string(&self.snapshot()) else { return };
        if json == self.last_saved_json {
            return;
        }
        if let Some(path) = session_path() {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&path, &json).is_ok() {
                self.last_saved_json = json;
            }
        }
    }

    /// Restore saved tabs. Only the active tab gets a live webview; the rest are
    /// created suspended so a restart does not cost memory.
    fn restore_session(&mut self) -> bool {
        let Some(path) = session_path() else { return false };
        let Ok(text) = std::fs::read_to_string(path) else { return false };
        let Ok(sess) = serde_json::from_str::<Session>(&text) else { return false };
        if sess.tabs.is_empty() {
            return false;
        }
        for st in &sess.tabs {
            let id = self.next_id;
            self.next_id += 1;
            let mut t = Tab::new(id, &st.url, &st.title);
            t.pinned = st.pinned;
            self.tabs.push(t);
        }
        let active_idx = sess.active.min(self.tabs.len() - 1);
        let active_id = self.tabs[active_idx].id;
        self.activate(active_id);
        true
    }

    fn poll_memory(&mut self) {
        // Walking the process list costs CPU: do it rarely when nobody is looking.
        let every = if self.minimized { 30 } else { 5 };
        if self.last_mem_poll.elapsed() < Duration::from_secs(every) {
            return;
        }
        self.last_mem_poll = Instant::now();
        self.sys.refresh_memory();
        let (total, avail) = (self.sys.total_memory(), self.sys.available_memory());
        self.total_mb = total / 1024 / 1024;
        self.free_mb = avail / 1024 / 1024;
        self.pressure = self.settings.pressure_aware
            && !self.env_no_pressure
            && total > 0
            && (avail * 100 / total < 15 || avail < 1_500_000_000);
        #[cfg(windows)]
        {
            use std::sync::atomic::Ordering;
            let here = self.active_host();
            let shield = serde_json::json!({
                "on": winhooks::ADBLOCK.load(Ordering::Relaxed) && !self.settings.allow_ads.contains(&here),
                "count": winhooks::BLOCKED.load(Ordering::Relaxed),
            });
            let _ = self.chrome.evaluate_script(&format!("window.setShield({shield})"));
        }
        self.sys.refresh_processes(ProcessesToUpdate::All, true);
        let me = Pid::from_u32(std::process::id());
        // Sum this process and all of its descendants (WebView2 helper processes).
        let mut family = vec![me];
        loop {
            let before = family.len();
            for (pid, p) in self.sys.processes() {
                if let Some(parent) = p.parent() {
                    if family.contains(&parent) && !family.contains(pid) {
                        family.push(*pid);
                    }
                }
            }
            if family.len() == before {
                break;
            }
        }
        #[cfg(windows)]
        let bytes: u64 = {
            let pids: Vec<u32> = family.iter().map(|p| p.as_u32()).collect();
            winhooks::private_bytes(&pids)
        };
        #[cfg(not(windows))]
        let bytes: u64 = family.iter().filter_map(|p| self.sys.process(*p)).map(|p| p.memory()).sum();
        self.ram_mb = bytes / 1024 / 1024;
        // Optional machine-readable stats for benchmarking: WRISP_STATS_FILE=path
        if let Some(path) = std::env::var_os("WRISP_STATS_FILE") {
            let live = self.tabs.iter().filter(|t| t.view.is_some()).count();
            let naps = self.tabs.iter().filter(|t| t.nap).count();
            let _ = std::fs::write(
                path,
                format!(
                    "ram_mb={} tabs={} live={} napping={} blocked={} pressure={}\n",
                    self.ram_mb,
                    self.tabs.len(),
                    live,
                    naps,
                    self.blocked_count(),
                    self.pressure
                ),
            );
        }
        let txt = format!("{} MB", self.ram_mb);
        let _ = self.chrome.evaluate_script(&format!("window.setMem({})", serde_json::json!(txt)));
        self.push_settings_page();
    }

    fn handle_ui(&mut self, raw: &str) {
        if let Ok(msg) = serde_json::from_str::<UiMsg>(raw) {
            self.handle_msg(msg);
        }
    }

    fn handle_msg(&mut self, msg: UiMsg) {
        match msg {
            UiMsg::Ready => {
                self.push_state();
                self.push_max_state();
            }
            UiMsg::New => {
                self.new_tab("");
                self.focus_url();
            }
            UiMsg::Switch { id } => self.activate(id),
            UiMsg::TabMenu { id } => self.tab_menu(id),
            UiMsg::Close { id } => self.close_tab(id),
            UiMsg::CloseActive => self.close_tab(self.active),
            UiMsg::Next => self.cycle_tab(1),
            UiMsg::Prev => self.cycle_tab(-1),
            UiMsg::FocusUrl => self.focus_url(),
            UiMsg::OpenSettings => self.open_page(Page::Settings),
            UiMsg::OpenHistory => self.open_page(Page::History),
            UiMsg::ZoomReset => {
                if let Some(v) = self.active_view() {
                    let _ = v.zoom(1.0);
                }
            }
            UiMsg::Reopen => {
                if let Some(url) = self.closed.pop() {
                    self.new_tab(&url);
                }
            }
            UiMsg::NewPrivate => {
                self.new_private_tab("");
                self.focus_url();
            }
            UiMsg::OpenExtension { url } => {
                if url.starts_with("chrome-extension://") {
                    self.new_tab(&url);
                }
            }
            UiMsg::RegisterBrowser => register::register_and_open_settings(),
            UiMsg::Menu => self.show_menu(),
            UiMsg::OpenDownloads => {
                #[cfg(windows)]
                if let Some(v) = self.active_view() {
                    winhooks::open_downloads(v);
                }
            }
            UiMsg::DeleteData => self.open_page(Page::History),
            UiMsg::ClearWebData => {
                #[cfg(windows)]
                winhooks::clear_web_data(&self.chrome);
            }
            UiMsg::OpenBookmarks => self.open_page(Page::Bookmarks),
            UiMsg::ToggleBookmark => self.toggle_bookmark(),
            UiMsg::Suggest { q } => self.suggest(&q),
            UiMsg::SuggestClose => self.set_suggest_rows(0),
            UiMsg::HistoryQuery { q } => self.history_query(&q),
            UiMsg::HistoryDelete { url } => store::delete_url(&url),
            UiMsg::HistoryClear { range } => store::clear(&range),
            UiMsg::BookmarksGet => self.push_bookmarks_page(),
            UiMsg::BookmarkRemove { url } => {
                self.bookmarks.retain(|b| b.url != url);
                store::save_bookmarks(&self.bookmarks);
                self.push_state();
                self.push_bookmarks_page();
            }
            UiMsg::BookmarkImport => self.import_chrome_bookmarks(),
            UiMsg::OpenUrl { url } => {
                // Built-in pages may open web addresses only.
                if url.starts_with("http://") || url.starts_with("https://") {
                    self.handle_msg(UiMsg::Go { url });
                }
            }
            UiMsg::SettingsGet => self.push_settings_page(),
            UiMsg::ExtScan => {
                let json = serde_json::to_string(&ext::scan_chrome()).unwrap_or_else(|_| "[]".into());
                self.settings_js(&format!("window.setExtScan({json})"));
            }
            UiMsg::ExtList => self.push_ext_list(),
            UiMsg::ExtImport { ids } => {
                let n = ext::import(&ids);
                self.push_ext_list();
                self.settings_js(&format!("window.setExtImported({n})"));
            }
            UiMsg::ExtToggle { id, enabled } => {
                ext::set_enabled(&id, enabled);
                self.push_ext_list();
            }
            UiMsg::ExtRemove { id } => {
                ext::remove(&id);
                self.push_ext_list();
            }
            UiMsg::SettingsSet { settings } => self.apply_settings(settings),
            UiMsg::Devtools => {
                if self.settings.devtools {
                    if let Some(v) = self.active_view() {
                        v.open_devtools();
                    }
                }
            }
            UiMsg::Adblock => {
                // The shield switches blocking for the current site only.
                let mut s = self.settings.clone();
                let here = self.active_host();
                if !s.adblock {
                    s.adblock = true;
                } else if let Some(i) = s.allow_ads.iter().position(|h| *h == here) {
                    s.allow_ads.remove(i);
                } else if !here.is_empty() {
                    s.allow_ads.push(here);
                }
                self.apply_settings(s);
                // Reload so the page is fetched with the new setting.
                if let Some(v) = self.active_view() {
                    let _ = v.evaluate_script("location.reload()");
                }
            }
            UiMsg::Drag => {
                let _ = self.window.drag_window();
            }
            UiMsg::Minimize => self.window.set_minimized(true),
            UiMsg::ToggleMax => self.window.set_maximized(!self.window.is_maximized()),
            UiMsg::CloseWindow => {
                let _ = self.proxy.send_event(UserEvent::Quit);
            }
            UiMsg::Go { url } => {
                self.set_suggest_rows(0);
                let url = normalize_input(&url, &self.settings);
                if url.is_empty() {
                    return;
                }
                let active = self.active;
                if let Some(idx) = self.tabs.iter().position(|t| t.id == active) {
                    // Leaving a built-in page, or going to one, needs a fresh view:
                    // those views have privileged message handlers.
                    let rebuild = page_of(&self.tabs[idx].url).is_some() || page_of(&url).is_some();
                    self.tabs[idx].url = url.clone();
                    if rebuild {
                        self.tabs[idx].view = None;
                        let view = self.build_view(active, &url);
                        self.tabs[idx].view = view;
                    } else {
                        match &self.tabs[idx].view {
                            Some(v) => {
                                let _ = v.load_url(&url);
                            }
                            None => {
                                let view = self.build_view(active, &url);
                                self.tabs[idx].view = view;
                            }
                        }
                    }
                    self.push_state();
                }
            }
            UiMsg::Back => {
                if let Some(v) = self.active_view() {
                    let _ = v.evaluate_script("history.back()");
                }
            }
            UiMsg::Fwd => {
                if let Some(v) = self.active_view() {
                    let _ = v.evaluate_script("history.forward()");
                }
            }
            UiMsg::Reload => {
                if let Some(v) = self.active_view() {
                    let _ = v.evaluate_script("location.reload()");
                }
            }
        }
    }

    fn push_max_state(&self) {
        let _ = self.chrome.evaluate_script(&format!("window.setMax({})", self.window.is_maximized()));
    }

    fn resize(&self) {
        let _ = self.chrome.set_bounds(self.chrome_bounds());
        if let Some(v) = self.active_view() {
            let _ = v.set_bounds(self.content_bounds());
        }
        self.push_max_state();
    }
}

fn load_icon() -> Option<tao::window::Icon> {
    let decoder = png::Decoder::new(std::io::Cursor::new(include_bytes!("../assets/icon-64.png")));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    tao::window::Icon::from_rgba(buf, info.width, info.height).ok()
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

fn main() {
    // One window per user: a second start hands its link to the first and exits.
    // (Test runs with their own data folder or tab list are left alone.)
    #[cfg(windows)]
    if std::env::var_os("WRISP_DATA_DIR").is_none() && std::env::var_os("WRISP_OPEN").is_none() && winhooks::already_running() {
        if let Some(d) = store::dir() {
            let _ = std::fs::create_dir_all(&d);
            let _ = std::fs::write(d.join("open-url.txt"), url_argument().unwrap_or_default());
        }
        return;
    }
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    #[allow(unused_mut)]
    let mut wb = WindowBuilder::new()
        .with_title("WRisp")
        .with_window_icon(load_icon())
        .with_decorations(false)
        .with_background_color((27, 29, 35, 255))
        .with_inner_size(LogicalSize::new(1200.0, 800.0));
    #[cfg(windows)]
    {
        use tao::platform::windows::WindowBuilderExtWindows;
        wb = wb.with_undecorated_shadow(true);
    }
    let window = wb.build(&event_loop).expect("create window");

    store::compact_if_needed();
    let mut settings = settings::load();
    #[cfg(windows)]
    if std::env::var("WRISP_ADBLOCK").as_deref() == Ok("0") {
        settings.adblock = false;
    }
    #[cfg(windows)]
    winhooks::ADBLOCK.store(settings.adblock, std::sync::atomic::Ordering::Relaxed);

    BLOCK_AUTOPLAY.store(settings.block_autoplay, std::sync::atomic::Ordering::Relaxed);

    let ipc_proxy = proxy.clone();
    #[allow(unused_mut)]
    let mut chrome_builder = WebViewBuilder::new()
        .with_html(theme::apply(UI_HTML, settings.light()))
        .with_devtools(false)
        .with_background_color(theme::background(settings.light()))
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::Ui(req.body().to_string()));
        });
    #[cfg(windows)]
    {
        use wry::WebViewBuilderExtWindows;
        chrome_builder = chrome_builder.with_additional_browser_args(browser_args());
        let ext_on = ext::has_active();
        let _ = EXT_ON.set(ext_on);
        chrome_builder = chrome_builder.with_browser_extensions_enabled(true);
        if ext_on {
            if let Some(dir) = ext::active_dir() {
                // Loaded once, by the first (toolbar) view; every tab shares the profile.
                chrome_builder = chrome_builder.with_extensions_path(dir);
            }
        }
    }
    let scale = window.scale_factor();
    let size = window.inner_size().to_logical::<f64>(scale);
    let chrome = chrome_builder
        .with_bounds(Rect {
            position: LogicalPosition::new(BORDER, BORDER).into(),
            size: WLogicalSize::new(size.width - 2.0 * BORDER, CHROME_HEIGHT).into(),
        })
        .build_as_child(&window)
        .expect("create chrome webview");
    #[cfg(windows)]
    winhooks::set_color_scheme(&chrome, settings.light());
    #[cfg(windows)]
    winhooks::set_menu_theme(settings.light());
    #[cfg(windows)]
    winhooks::reconcile_extensions(&chrome, ext::installed().into_iter().filter(|e| e.enabled).map(|e| e.id).collect());

    // WRISP_OPEN="url1;url2" opens those tabs at startup and skips session
    // save/restore (used for benchmarking).
    let open_list = std::env::var("WRISP_OPEN").unwrap_or_default();
    let benchmark = !open_list.trim().is_empty();

    let mut app = App {
        window,
        proxy,
        chrome,
        tabs: Vec::new(),
        active: 0,
        next_id: 1,
        settings,
        env_sleep: env_u64("WRISP_SLEEP_SECS"),
        env_suspend: env_u64("WRISP_SUSPEND_SECS"),
        env_no_pressure: std::env::var_os("WRISP_NO_PRESSURE").is_some(),
        pressure: false,
        ram_mb: 0,
        free_mb: 0,
        total_mb: 0,
        sys: System::new().expect("init system info"),
        last_mem_poll: Instant::now() - Duration::from_secs(60),
        persist: !benchmark,
        last_save: Instant::now(),
        last_saved_json: String::new(),
        cursor: PhysicalPosition::new(-1.0, -1.0),
        bookmarks: store::load_bookmarks(),
        suggest_rows: 0,
        started: Instant::now(),
        suggest_test: std::env::var("WRISP_SUGGEST_TEST").ok(),
        minimized: false,
        closed: Vec::new(),
        last_open_check: Instant::now(),
    };
    #[cfg(windows)]
    winhooks::set_allowed(app.settings.allow_ads.clone());
    if benchmark {
        for u in open_list.split(';').map(str::trim).filter(|u| !u.is_empty()) {
            app.new_tab(u);
        }
    } else {
        let restored = app.settings.restore_session && app.restore_session();
        if let Some(url) = url_argument() {
            app.new_tab(&url);
        } else if !restored {
            app.new_tab("");
        }
    }

    let mut zoom_test: Option<f64> = std::env::var("WRISP_ZOOM_TEST").ok().and_then(|v| v.parse().ok());
    let mut minimize_after: Option<u64> = std::env::var("WRISP_MINIMIZE_AFTER").ok().and_then(|v| v.parse().ok());
    event_loop.run(move |event, _, control_flow| {
        let tick = if app.minimized { 5 } else { 1 };
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_secs(tick));
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                app.save_session(true);
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Quit) => {
                app.save_session(true);
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => app.resize(),
            Event::WindowEvent { event: WindowEvent::CursorMoved { position, .. }, .. } => {
                app.cursor = position;
                let icon = match app.edge_at(position) {
                    Some(ResizeDirection::West) | Some(ResizeDirection::East) => CursorIcon::EwResize,
                    Some(ResizeDirection::North) | Some(ResizeDirection::South) => CursorIcon::NsResize,
                    Some(ResizeDirection::NorthWest) | Some(ResizeDirection::SouthEast) => CursorIcon::NwseResize,
                    Some(ResizeDirection::NorthEast) | Some(ResizeDirection::SouthWest) => CursorIcon::NeswResize,
                    None => CursorIcon::Default,
                };
                app.window.set_cursor_icon(icon);
            }
            Event::WindowEvent {
                event: WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. },
                ..
            } => {
                if let Some(dir) = app.edge_at(app.cursor) {
                    let _ = app.window.drag_resize_window(dir);
                }
            }
            Event::UserEvent(UserEvent::Ui(raw)) => app.handle_ui(&raw),
            // Only the foreground tab may drive shortcuts, settings or new tabs.
            Event::UserEvent(UserEvent::Hot(id, msg)) => {
                if id == app.active {
                    app.handle_msg(msg);
                }
            }
            Event::UserEvent(UserEvent::OpenTab(id, url)) => {
                if id == app.active && (url.starts_with("http://") || url.starts_with("https://")) {
                    // A link opened from a private tab stays private.
                    if app.tabs.iter().any(|t| t.id == id && t.private) {
                        app.new_private_tab(&url);
                    } else {
                        app.new_tab(&url);
                    }
                }
            }
            Event::UserEvent(UserEvent::Zoom(id, percent)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    t.zoom = percent;
                }
                app.push_state();
            }
            Event::UserEvent(UserEvent::Favicon(id, uri)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    t.favicon = if uri.starts_with("http://") || uri.starts_with("https://") { uri } else { String::new() };
                }
                app.push_state();
            }
            Event::UserEvent(UserEvent::Navigated(id, url)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    if !url.starts_with("data:") && !url.starts_with("about:") {
                        t.url = url;
                    }
                }
                app.sync_mute();
                app.push_state();
            }
            Event::UserEvent(UserEvent::Title(id, title)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    if !t.private && (t.url.starts_with("http://") || t.url.starts_with("https://")) {
                        t.log = Some((t.url.clone(), title.clone(), Instant::now()));
                    }
                    t.title = title;
                }
                app.push_state();
            }
            Event::MainEventsCleared => {
                // Test hook: WRISP_ZOOM_TEST=1.25 zooms the active tab once (key presses cannot be simulated).
                if zoom_test.is_some() && app.started.elapsed() >= Duration::from_secs(6) {
                    if let (Some(z), Some(v)) = (zoom_test.take(), app.active_view()) {
                        let _ = v.zoom(z);
                    }
                }
                // Test hook: WRISP_MINIMIZE_AFTER=secs minimizes the window once.
                if minimize_after.is_some_and(|s| app.started.elapsed() >= Duration::from_secs(s)) {
                    minimize_after = None;
                    app.window.set_minimized(true);
                }
                app.check_open_request();
                app.sync_zoom();
                app.sync_minimized();
                app.suspend_idle_tabs();
                app.poll_memory();
                app.save_session(false);
                app.flush_visit_log();
                if app.suggest_test.is_some() && app.started.elapsed() >= Duration::from_secs(6) {
                    if let Some(q) = app.suggest_test.take() {
                        let t0 = Instant::now();
                        app.suggest(&q);
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        if let Some(out) = std::env::var_os("WRISP_SUGGEST_OUT") {
                            let _ = std::fs::write(out, format!("suggest_ms={ms:.2} rows={}\n", app.suggest_rows));
                        }
                    }
                }
            }
            _ => {}
        }
    });
}

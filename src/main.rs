//! WRisp - a memory-frugal browser shell.
//!
//! Rust owns the window, tabs and memory policy. Rendering is delegated to the
//! system WebView2 engine. The main RAM saver is tab suspension: a background tab
//! that has been idle for a while has its webview destroyed (freeing its renderer
//! memory) and is recreated from its last URL when you come back to it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Window, WindowBuilder};
use wry::dpi::{LogicalPosition, LogicalSize as WLogicalSize};
use wry::{NewWindowResponse, Rect, WebView, WebViewBuilder};

const CHROME_HEIGHT: f64 = 76.0;
const UI_HTML: &str = include_str!("ui.html");
const START_HTML: &str = include_str!("start.html");
// Stage 1 (nap: trim + pause, state kept) starts after 30s hidden. Stage 2
// (destroy the webview, state lost) only after 10 minutes: benchmarks showed the
// nap already frees most of the memory, so destroying early gains little.
const DEFAULT_SUSPEND_SECS: u64 = 600;

// Same args for every webview (WebView2 requires a shared environment).
#[cfg(windows)]
const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
    --enable-low-end-device-mode --renderer-process-limit=3 \
    --disable-background-networking --disable-component-update --disable-sync \
    --autoplay-policy=document-user-activation-required \
    --js-flags=--max-old-space-size=768";

#[cfg(windows)]
mod winhooks;

/// Stage 1 sleep: keep the page alive but trim and pause it.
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

// Injected into every page so shortcuts work while a web page has focus.
const HOTKEY_JS: &str = r#"
(function () {
  if (window.top !== window) return;
  window.addEventListener('keydown', function (e) {
    if (!e.ctrlKey || e.altKey || e.metaKey) return;
    var k = e.key.toLowerCase(), m = null;
    if (k === 't' && !e.shiftKey) m = 'new';
    else if (k === 'w' && !e.shiftKey) m = 'closeactive';
    else if (k === 'l' && !e.shiftKey) m = 'focusurl';
    else if (e.key === 'Tab') m = e.shiftKey ? 'prev' : 'next';
    if (m) { e.preventDefault(); window.ipc.postMessage(JSON.stringify({ t: m })); }
  }, true);
})();
"#;

#[derive(Debug)]
enum UserEvent {
    /// Raw message from the browser chrome (toolbar) webview.
    Ui(String),
    /// Shortcut message from a web page: (sending tab id, message).
    Hot(u32, UiMsg),
    /// A page asked for a new window: (sending tab id, url).
    OpenTab(u32, String),
    Navigated(u32, String),
    Title(u32, String),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum UiMsg {
    Ready,
    New,
    Switch { id: u32 },
    Close { id: u32 },
    CloseActive,
    Next,
    Prev,
    FocusUrl,
    Adblock,
    Go { url: String },
    Back,
    Fwd,
    Reload,
}

#[derive(Serialize, Deserialize)]
struct SavedTab {
    url: String,
    title: String,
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
}

struct App {
    window: Window,
    proxy: EventLoopProxy<UserEvent>,
    chrome: WebView,
    tabs: Vec<Tab>,
    active: u32,
    next_id: u32,
    suspend_after: Duration,
    sleep_after: Duration,
    /// System is low on free RAM: sleep tabs sooner.
    pressure: bool,
    sys: System,
    last_mem_poll: Instant,
    persist: bool,
    last_save: Instant,
    last_saved_json: String,
}

fn normalize_input(input: &str) -> String {
    let s = input.trim();
    if s.is_empty() {
        return String::new();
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
    format!("https://duckduckgo.com/?q={q}")
}

impl App {
    fn content_bounds(&self) -> Rect {
        let scale = self.window.scale_factor();
        let size = self.window.inner_size().to_logical::<f64>(scale);
        Rect {
            position: LogicalPosition::new(0.0, CHROME_HEIGHT).into(),
            size: WLogicalSize::new(size.width, (size.height - CHROME_HEIGHT).max(1.0)).into(),
        }
    }

    fn chrome_bounds(&self) -> Rect {
        let scale = self.window.scale_factor();
        let size = self.window.inner_size().to_logical::<f64>(scale);
        Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: WLogicalSize::new(size.width, CHROME_HEIGHT).into(),
        }
    }

    fn build_view(&self, id: u32, url: &str) -> Option<WebView> {
        let nav_proxy = self.proxy.clone();
        let title_proxy = self.proxy.clone();
        let ipc_proxy = self.proxy.clone();
        let win_proxy = self.proxy.clone();
        let mut b = WebViewBuilder::new()
            .with_bounds(self.content_bounds())
            .with_initialization_script(HOTKEY_JS)
            // Pages may only send a small set of shortcut messages; navigation and
            // tab-switching by id are reserved for the browser chrome.
            .with_ipc_handler(move |req| {
                if let Ok(m) = serde_json::from_str::<UiMsg>(req.body()) {
                    if matches!(m, UiMsg::New | UiMsg::CloseActive | UiMsg::Next | UiMsg::Prev | UiMsg::FocusUrl) {
                        let _ = ipc_proxy.send_event(UserEvent::Hot(id, m));
                    }
                }
            })
            .with_new_window_req_handler(move |u, _features| {
                let _ = win_proxy.send_event(UserEvent::OpenTab(id, u));
                NewWindowResponse::Deny
            })
            .with_navigation_handler(move |u| {
                let _ = nav_proxy.send_event(UserEvent::Navigated(id, u));
                true
            })
            .with_document_title_changed_handler(move |t| {
                let _ = title_proxy.send_event(UserEvent::Title(id, t));
            });
        #[cfg(windows)]
        {
            use wry::WebViewBuilderExtWindows;
            b = b.with_additional_browser_args(BROWSER_ARGS);
        }
        b = if url.is_empty() { b.with_html(START_HTML) } else { b.with_url(url) };
        let view = b.build_as_child(&self.window).ok()?;
        #[cfg(windows)]
        winhooks::install_adblock(&view);
        Some(view)
    }

    fn new_tab(&mut self, url: &str) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab { id, url: url.to_string(), title: String::new(), view: None, last_active: Instant::now(), nap: false });
        self.activate(id);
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
            prev.last_active = Instant::now();
        }
        self.active = id;
        let idx = self.tabs.iter().position(|t| t.id == id).unwrap();
        if self.tabs[idx].view.is_none() {
            let url = self.tabs[idx].url.clone();
            let view = self.build_view(id, &url);
            self.tabs[idx].view = view;
        } else if let Some(v) = &self.tabs[idx].view {
            if self.tabs[idx].nap {
                wake(v);
            }
            let _ = v.set_visible(true);
            let _ = v.set_bounds(self.content_bounds());
        }
        self.tabs[idx].nap = false;
        self.tabs[idx].last_active = Instant::now();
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
        self.tabs.remove(idx); // dropping the WebView frees its memory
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

    fn active_view(&self) -> Option<&WebView> {
        self.tabs.iter().find(|t| t.id == self.active).and_then(|t| t.view.as_ref())
    }

    fn suspend_idle_tabs(&mut self) {
        // Under memory pressure everything happens 4x sooner.
        let (destroy_after, nap_after) = if self.pressure {
            ((self.suspend_after / 4).max(Duration::from_secs(20)), (self.sleep_after / 4).max(Duration::from_secs(5)))
        } else {
            (self.suspend_after, self.sleep_after)
        };
        let active = self.active;
        let mut changed = false;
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
            .map(|t| serde_json::json!({ "id": t.id, "url": t.url, "title": t.title, "asleep": t.view.is_none(), "nap": t.nap }))
            .collect();
        let state = serde_json::json!({ "tabs": tabs, "active": self.active });
        let _ = self.chrome.evaluate_script(&format!("window.setState({state})"));
    }

    // ---- session persistence ----

    fn snapshot(&self) -> Session {
        let active = self.tabs.iter().position(|t| t.id == self.active).unwrap_or(0);
        Session {
            tabs: self.tabs.iter().map(|t| SavedTab { url: t.url.clone(), title: t.title.clone() }).collect(),
            active,
        }
    }

    fn save_session(&mut self, force: bool) {
        if !self.persist || (!force && self.last_save.elapsed() < Duration::from_secs(3)) {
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
            self.tabs.push(Tab { id, url: st.url.clone(), title: st.title.clone(), view: None, last_active: Instant::now(), nap: false });
        }
        let active_idx = sess.active.min(self.tabs.len() - 1);
        let active_id = self.tabs[active_idx].id;
        self.activate(active_id);
        true
    }

    fn poll_memory(&mut self) {
        if self.last_mem_poll.elapsed() < Duration::from_secs(3) {
            return;
        }
        self.last_mem_poll = Instant::now();
        self.sys.refresh_memory();
        let (total, avail) = (self.sys.total_memory(), self.sys.available_memory());
        self.pressure = total > 0
            && (avail * 100 / total < 15 || avail < 1_500_000_000)
            && std::env::var_os("WRISP_NO_PRESSURE").is_none();
        #[cfg(windows)]
        {
            use std::sync::atomic::Ordering;
            let shield = serde_json::json!({
                "on": winhooks::ADBLOCK.load(Ordering::Relaxed),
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
        let bytes: u64 = family.iter().filter_map(|p| self.sys.process(*p)).map(|p| p.memory()).sum();
        // Optional machine-readable stats for benchmarking: WRISP_STATS_FILE=path
        if let Some(path) = std::env::var_os("WRISP_STATS_FILE") {
            #[cfg(windows)]
            let blocked = winhooks::BLOCKED.load(std::sync::atomic::Ordering::Relaxed);
            #[cfg(not(windows))]
            let blocked = 0u64;
            let live = self.tabs.iter().filter(|t| t.view.is_some()).count();
            let naps = self.tabs.iter().filter(|t| t.nap).count();
            let _ = std::fs::write(
                path,
                format!("tabs={} live={} napping={} blocked={} pressure={}\n", self.tabs.len(), live, naps, blocked, self.pressure),
            );
        }
        let txt = format!("{} MB", bytes / 1024 / 1024);
        let _ = self.chrome.evaluate_script(&format!("window.setMem({})", serde_json::json!(txt)));
    }

    fn handle_ui(&mut self, raw: &str) {
        if let Ok(msg) = serde_json::from_str::<UiMsg>(raw) {
            self.handle_msg(msg);
        }
    }

    fn handle_msg(&mut self, msg: UiMsg) {
        match msg {
            UiMsg::Ready => self.push_state(),
            UiMsg::New => {
                self.new_tab("");
                self.focus_url();
            }
            UiMsg::Switch { id } => self.activate(id),
            UiMsg::Close { id } => self.close_tab(id),
            UiMsg::CloseActive => self.close_tab(self.active),
            UiMsg::Next => self.cycle_tab(1),
            UiMsg::Prev => self.cycle_tab(-1),
            UiMsg::FocusUrl => self.focus_url(),
            UiMsg::Adblock => {
                #[cfg(windows)]
                {
                    use std::sync::atomic::Ordering;
                    let on = winhooks::ADBLOCK.load(Ordering::Relaxed);
                    winhooks::ADBLOCK.store(!on, Ordering::Relaxed);
                    // Reload so the page is fetched with the new setting.
                    if let Some(v) = self.active_view() {
                        let _ = v.evaluate_script("location.reload()");
                    }
                    self.last_mem_poll = Instant::now() - Duration::from_secs(60);
                }
            }
            UiMsg::Go { url } => {
                let url = normalize_input(&url);
                if url.is_empty() {
                    return;
                }
                let active = self.active;
                if let Some(idx) = self.tabs.iter().position(|t| t.id == active) {
                    self.tabs[idx].url = url.clone();
                    match &self.tabs[idx].view {
                        Some(v) => {
                            let _ = v.load_url(&url);
                        }
                        None => {
                            let view = self.build_view(active, &url);
                            self.tabs[idx].view = view;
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

    fn resize(&self) {
        let _ = self.chrome.set_bounds(self.chrome_bounds());
        if let Some(v) = self.active_view() {
            let _ = v.set_bounds(self.content_bounds());
        }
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

fn main() {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title("WRisp")
        .with_window_icon(load_icon())
        .with_inner_size(LogicalSize::new(1200.0, 800.0))
        .build(&event_loop)
        .expect("create window");

    let suspend_secs = std::env::var("WRISP_SUSPEND_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_SUSPEND_SECS);

    let sleep_secs: u64 = std::env::var("WRISP_SLEEP_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    #[cfg(windows)]
    if std::env::var("WRISP_ADBLOCK").as_deref() == Ok("0") {
        winhooks::ADBLOCK.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    let ipc_proxy = proxy.clone();
    #[allow(unused_mut)]
    let mut chrome_builder = WebViewBuilder::new()
        .with_html(UI_HTML)
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::Ui(req.body().to_string()));
        });
    #[cfg(windows)]
    {
        use wry::WebViewBuilderExtWindows;
        chrome_builder = chrome_builder.with_additional_browser_args(BROWSER_ARGS);
    }
    let scale = window.scale_factor();
    let size = window.inner_size().to_logical::<f64>(scale);
    let chrome = chrome_builder
        .with_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: WLogicalSize::new(size.width, CHROME_HEIGHT).into(),
        })
        .build_as_child(&window)
        .expect("create chrome webview");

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
        suspend_after: Duration::from_secs(suspend_secs),
        sleep_after: Duration::from_secs(sleep_secs),
        pressure: false,
        sys: System::new().expect("init system info"),
        last_mem_poll: Instant::now() - Duration::from_secs(60),
        persist: !benchmark,
        last_save: Instant::now(),
        last_saved_json: String::new(),
    };
    if benchmark {
        for u in open_list.split(';').map(str::trim).filter(|u| !u.is_empty()) {
            app.new_tab(u);
        }
    } else if !app.restore_session() {
        app.new_tab("");
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_secs(1));
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                app.save_session(true);
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => app.resize(),
            Event::UserEvent(UserEvent::Ui(raw)) => app.handle_ui(&raw),
            // Only the foreground tab may drive shortcuts or open new tabs.
            Event::UserEvent(UserEvent::Hot(id, msg)) => {
                if id == app.active {
                    app.handle_msg(msg);
                }
            }
            Event::UserEvent(UserEvent::OpenTab(id, url)) => {
                if id == app.active && (url.starts_with("http://") || url.starts_with("https://")) {
                    app.new_tab(&url);
                }
            }
            Event::UserEvent(UserEvent::Navigated(id, url)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    if !url.starts_with("data:") && !url.starts_with("about:") {
                        t.url = url;
                    }
                }
                app.push_state();
            }
            Event::UserEvent(UserEvent::Title(id, title)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    t.title = title;
                }
                app.push_state();
            }
            Event::MainEventsCleared => {
                app.suspend_idle_tabs();
                app.poll_memory();
                app.save_session(false);
            }
            _ => {}
        }
    });
}

//! WRisp - a memory-frugal browser shell.
//!
//! Rust owns the window, tabs and memory policy. Rendering is delegated to the
//! system WebView2 engine. The main RAM saver is tab suspension: a background tab
//! that has been idle for a while has its webview destroyed (freeing its renderer
//! memory) and is recreated from its last URL when you come back to it.

use std::time::{Duration, Instant};

use serde::Deserialize;
use sysinfo::{Pid, ProcessesToUpdate, System};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Window, WindowBuilder};
use wry::dpi::{LogicalPosition, LogicalSize as WLogicalSize};
use wry::{Rect, WebView, WebViewBuilder};

const CHROME_HEIGHT: f64 = 76.0;
const UI_HTML: &str = include_str!("ui.html");
const START_HTML: &str = include_str!("start.html");
const DEFAULT_SUSPEND_SECS: u64 = 120;

// Same args for every webview (WebView2 requires a shared environment).
#[cfg(windows)]
const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
    --renderer-process-limit=4 --disable-background-networking \
    --js-flags=--max-old-space-size=768";

#[derive(Debug)]
enum UserEvent {
    Ui(String),
    Navigated(u32, String),
    Title(u32, String),
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum UiMsg {
    Ready,
    New,
    Switch { id: u32 },
    Close { id: u32 },
    Go { url: String },
    Back,
    Fwd,
    Reload,
}

struct Tab {
    id: u32,
    url: String,
    title: String,
    view: Option<WebView>,
    last_active: Instant,
}

struct App {
    window: Window,
    proxy: EventLoopProxy<UserEvent>,
    chrome: WebView,
    tabs: Vec<Tab>,
    active: u32,
    next_id: u32,
    suspend_after: Duration,
    sys: System,
    last_mem_poll: Instant,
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
        let mut b = WebViewBuilder::new()
            .with_bounds(self.content_bounds())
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
        b.build_as_child(&self.window).ok()
    }

    fn new_tab(&mut self, url: &str) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab { id, url: url.to_string(), title: String::new(), view: None, last_active: Instant::now() });
        self.activate(id);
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
            let _ = v.set_visible(true);
            let _ = v.set_bounds(self.content_bounds());
        }
        self.tabs[idx].last_active = Instant::now();
        self.push_state();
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
        let limit = self.suspend_after;
        let active = self.active;
        let mut changed = false;
        for t in self.tabs.iter_mut() {
            if t.id != active && t.view.is_some() && t.last_active.elapsed() >= limit {
                t.view = None;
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
            .map(|t| serde_json::json!({ "id": t.id, "url": t.url, "title": t.title, "asleep": t.view.is_none() }))
            .collect();
        let state = serde_json::json!({ "tabs": tabs, "active": self.active });
        let _ = self.chrome.evaluate_script(&format!("window.setState({state})"));
    }

    fn poll_memory(&mut self) {
        if self.last_mem_poll.elapsed() < Duration::from_secs(3) {
            return;
        }
        self.last_mem_poll = Instant::now();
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
        let txt = format!("{} MB", bytes / 1024 / 1024);
        let _ = self.chrome.evaluate_script(&format!("window.setMem({})", serde_json::json!(txt)));
    }

    fn handle_ui(&mut self, raw: &str) {
        let Ok(msg) = serde_json::from_str::<UiMsg>(raw) else { return };
        match msg {
            UiMsg::Ready => self.push_state(),
            UiMsg::New => self.new_tab(""),
            UiMsg::Switch { id } => self.activate(id),
            UiMsg::Close { id } => self.close_tab(id),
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

    let mut app = App {
        window,
        proxy,
        chrome,
        tabs: Vec::new(),
        active: 0,
        next_id: 1,
        suspend_after: Duration::from_secs(suspend_secs),
        sys: System::new().expect("init system info"),
        last_mem_poll: Instant::now() - Duration::from_secs(60),
    };
    // WRISP_OPEN="url1;url2" opens those tabs at startup (used for benchmarking).
    match std::env::var("WRISP_OPEN") {
        Ok(list) if !list.trim().is_empty() => {
            for u in list.split(';').map(str::trim).filter(|u| !u.is_empty()) {
                app.new_tab(u);
            }
        }
        _ => app.new_tab(""),
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_secs(1));
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *control_flow = ControlFlow::Exit,
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => app.resize(),
            Event::UserEvent(UserEvent::Ui(raw)) => app.handle_ui(&raw),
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
            }
            _ => {}
        }
    });
}

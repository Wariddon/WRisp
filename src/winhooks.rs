//! Windows-only WebView2 hooks: built-in ad/tracker blocking and light tab sleep.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{take_pwstr, TrySuspendCompletedHandler, WebResourceRequestedEventHandler};
use windows::core::{Interface, HSTRING, PWSTR};
use wry::{MemoryUsageLevel, WebView, WebViewExtWindows};

/// Ad/tracker blocking on/off (toggled from the toolbar).
pub static ADBLOCK: AtomicBool = AtomicBool::new(true);
/// Number of sub-resource requests blocked so far.
pub static BLOCKED: AtomicU64 = AtomicU64::new(0);

/// Conservative list of well-known ad / tracking hosts. Matches the domain and
/// all of its subdomains. Kept short on purpose to avoid breaking sites.
const BLOCKLIST: &[&str] = &[
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "google-analytics.com",
    "adservice.google.com",
    "2mdn.net",
    "amazon-adsystem.com",
    "adnxs.com",
    "adsrvr.org",
    "adform.net",
    "casalemedia.com",
    "criteo.com",
    "criteo.net",
    "moatads.com",
    "openx.net",
    "outbrain.com",
    "taboola.com",
    "pubmatic.com",
    "rubiconproject.com",
    "scorecardresearch.com",
    "quantserve.com",
    "smartadserver.com",
    "teads.tv",
    "bluekai.com",
    "krxd.net",
    "mathtag.com",
    "hotjar.com",
    "ads-twitter.com",
    "analytics.tiktok.com",
    "mc.yandex.ru",
    "adsymptotic.com",
    "yieldmo.com",
    "media.net",
    "zedo.com",
    "serving-sys.com",
    "3lift.com",
    "33across.com",
    "adroll.com",
    "advertising.com",
    "agkn.com",
    "appsflyer.com",
    "bidswitch.net",
    "bounceexchange.com",
    "chartbeat.com",
    "clarity.ms",
    "contextweb.com",
    "crwdcntrl.net",
    "demdex.net",
    "dotomi.com",
    "everesttech.net",
    "exelator.com",
    "fullstory.com",
    "gumgum.com",
    "indexww.com",
    "inmobi.com",
    "lijit.com",
    "liadm.com",
    "mgid.com",
    "mixpanel.com",
    "nr-data.net",
    "omtrdc.net",
    "popads.net",
    "propellerads.com",
    "revcontent.com",
    "rlcdn.com",
    "sharethrough.com",
    "sitescout.com",
    "smaato.net",
    "sonobi.com",
    "spotxchange.com",
    "stickyadstv.com",
    "tapad.com",
    "tribalfusion.com",
    "turn.com",
    "undertone.com",
    "adcolony.com",
    "applovin.com",
    "unityads.unity3d.com",
    "truehits.net",
    // Trackers and analytics (no page content comes from these).
    "googletagmanager.com",
    "googletagservices.com",
    "adtrafficquality.google",
    "adsafeprotected.com",
    "doubleverify.com",
    "imrworldwide.com",
    "kissmetrics.com",
    "mouseflow.com",
    "luckyorange.com",
    "crazyegg.com",
    "inspectlet.com",
    "clicktale.net",
    "heapanalytics.com",
    "statcounter.com",
    "histats.com",
    "bat.bing.com",
    "px.ads.linkedin.com",
    "snap.licdn.com",
    "ct.pinterest.com",
    "analytics.twitter.com",
    "tr.snapchat.com",
    "sc-static.net",
    "stats.wp.com",
    "permutive.com",
    "permutive.app",
    "id5-sync.com",
    "adlightning.com",
    "confiant-integrations.net",
    "onetag-sys.com",
    "zemanta.com",
    "ipredictive.com",
    "bidr.io",
    "smartclip.net",
    "yieldlab.net",
    "eyeota.net",
    "ml314.com",
    "quantcount.com",
    "cxense.com",
];

/// Hosts where the user switched blocking off.
static ALLOWED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn set_allowed(hosts: Vec<String>) {
    if let Ok(mut a) = ALLOWED.lock() {
        *a = hosts;
    }
}

fn host_of(uri: &str) -> Option<&str> {
    let rest = uri.split("://").nth(1)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    authority.split(':').next()
}

fn is_blocked(host: &str) -> bool {
    BLOCKLIST.iter().any(|d| match host.strip_suffix(d) {
        Some(prefix) => prefix.is_empty() || prefix.ends_with('.'),
        None => false,
    })
}

/// Intercept sub-resource requests and answer blocked hosts with an empty 403.
pub fn install_adblock(view: &WebView) {
    unsafe {
        let webview = view.webview();
        let env = view.environment();
        let _ = webview.AddWebResourceRequestedFilter(&HSTRING::from("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
        let mut token = Default::default();
        let _ = webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |sender, args| {
                if !ADBLOCK.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let Some(args) = args else { return Ok(()) };
                // Never block the page itself, only what it pulls in.
                let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                args.ResourceContext(&mut ctx)?;
                if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                    return Ok(());
                }
                let request = args.Request()?;
                let mut uri = PWSTR::null();
                request.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                if host_of(&uri).is_some_and(is_blocked) {
                    if let Some(page) = sender {
                        let mut source = PWSTR::null();
                        page.Source(&mut source)?;
                        let source = take_pwstr(source);
                        let site = host_of(&source).unwrap_or("");
                        if ALLOWED.lock().is_ok_and(|a| a.iter().any(|h| h == site)) {
                            return Ok(());
                        }
                    }
                    let response = env.CreateWebResourceResponse(None, 403, &HSTRING::from("Blocked"), &HSTRING::from(""))?;
                    args.SetResponse(&response)?;
                    BLOCKED.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            })),
            &mut token,
        );
    }
}

/// Stage 1 of tab sleep: keep the page (state intact) but ask WebView2 to trim
/// its memory and pause it. Only effective while the webview is hidden.
pub fn light_sleep(view: &WebView) {
    let _ = view.set_memory_usage_level(MemoryUsageLevel::Low);
    unsafe {
        if let Ok(w3) = view.webview().cast::<ICoreWebView2_3>() {
            let handler = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
            let _ = w3.TrySuspend(&handler);
        }
    }
}

/// True if the page is currently playing audio (such tabs are never put to sleep).
pub fn playing_audio(view: &WebView) -> bool {
    unsafe {
        if let Ok(w8) = view.webview().cast::<ICoreWebView2_8>() {
            let mut playing = windows::core::BOOL::default();
            if w8.IsDocumentPlayingAudio(&mut playing).is_ok() {
                return playing.as_bool();
            }
        }
    }
    false
}

/// Sum of the *private* working set of the given processes, in bytes. This is
/// what Task Manager calls "Memory" and excludes DLL pages shared with other
/// processes, so it is far lower (and fairer) than the plain working set.
pub fn private_bytes(pids: &[u32]) -> u64 {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut total = 0u64;
    for &pid in pids {
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { continue };
            let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
            let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
            if K32GetProcessMemoryInfo(handle, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, cb).as_bool() {
                total += c.PrivateWorkingSetSize as u64;
            }
            let _ = CloseHandle(handle);
        }
    }
    total
}

/// Bring a webview's window to the top of its siblings (used so the toolbar's
/// suggestion list is drawn above the page).
pub fn raise(view: &WebView) {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE};
    unsafe {
        let _ = SetWindowPos(view.hwnd(), Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

pub fn wake(view: &WebView) {
    unsafe {
        if let Ok(w3) = view.webview().cast::<ICoreWebView2_3>() {
            let _ = w3.Resume();
        }
    }
    let _ = view.set_memory_usage_level(MemoryUsageLevel::Normal);
}

/// WebView2 remembers added extensions inside the profile, so an extension that
/// was removed from WRisp (or that was only ever used for a test) would keep
/// loading. Make the profile match the folder: remove every installed
/// extension whose id is not in `keep`.
fn ext_log(msg: String) {
    if let Some(f) = std::env::var_os("WRISP_EXT_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

pub fn reconcile_extensions(view: &WebView, keep: Vec<String>) {
    use webview2_com::{BrowserExtensionRemoveCompletedHandler, ProfileGetBrowserExtensionsCompletedHandler};
    unsafe {
        let Ok(w13) = view.webview().cast::<ICoreWebView2_13>() else { ext_log("no _13".into()); return };
        let Ok(profile) = w13.Profile() else { ext_log("no profile".into()); return };
        let Ok(profile7) = profile.cast::<ICoreWebView2Profile7>() else { ext_log("no profile7".into()); return };
        let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |hr, list| {
            ext_log(format!("list hr={hr:?} some={}", list.is_some()));
            let Some(list) = list else { return Ok(()) };
            let mut count = 0u32;
            list.Count(&mut count)?;
            for i in 0..count {
                let ext = list.GetValueAtIndex(i)?;
                let mut id = PWSTR::null();
                ext.Id(&mut id)?;
                let id = take_pwstr(id);
                if let Some(f) = std::env::var_os("WRISP_EXT_LOG") {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
                        let _ = writeln!(f, "profile ext {id} keep={}", keep.iter().any(|k| *k == id));
                    }
                }
                if !keep.iter().any(|k| *k == id) {
                    let done = BrowserExtensionRemoveCompletedHandler::create(Box::new(|hr| {
                        if let Some(f) = std::env::var_os("WRISP_EXT_LOG") {
                            use std::io::Write;
                            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
                                let _ = writeln!(f, "remove -> {:?}", hr);
                            }
                        }
                        Ok(())
                    }));
                    let _ = ext.Remove(&done);
                }
            }
            Ok(())
        }));
        let r = profile7.GetBrowserExtensions(&handler);
        ext_log(format!("get -> {r:?}"));
    }
}

pub enum Entry {
    Item(String, usize),
    /// Shown but not clickable.
    Grayed(String),
    Separator,
    Sub(String, Vec<Entry>),
}

/// Show a native popup menu at the mouse pointer; returns the chosen item id.
pub fn popup_menu(hwnd: isize, entries: &[Entry], right_align: bool) -> Option<usize> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe fn build(entries: &[Entry]) -> windows::core::Result<HMENU> {
        unsafe {
            let menu = CreatePopupMenu()?;
            for e in entries {
                match e {
                    Entry::Item(text, id) => AppendMenuW(menu, MF_STRING, *id, &HSTRING::from(text.as_str()))?,
                    Entry::Grayed(text) => AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(text.as_str()))?,
                    Entry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None)?,
                    Entry::Sub(text, children) => {
                        let sub = build(children)?;
                        AppendMenuW(menu, MF_POPUP, sub.0 as usize, &HSTRING::from(text.as_str()))?
                    }
                }
            }
            Ok(menu)
        }
    }
    unsafe {
        let menu = build(entries).ok()?;
        let hwnd = HWND(hwnd as *mut _);
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_TOPALIGN | if right_align { TPM_RIGHTALIGN } else { TPM_LEFTALIGN }, at.x, at.y, None, hwnd, None);
        // Destroys the submenus too.
        let _ = DestroyMenu(menu);
        (chosen.0 > 0).then_some(chosen.0 as usize)
    }
}

/// Dark or light native popup menus. Uses uxtheme's unnamed exports (the only way
/// Win32 offers); where they are missing the menus simply stay light.
pub fn set_menu_theme(light: bool) {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::PCSTR;
    unsafe {
        let Ok(lib) = LoadLibraryW(&HSTRING::from("uxtheme.dll")) else { return };
        if let Some(f) = GetProcAddress(lib, PCSTR(135 as *const u8)) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_mode(if light { 3 } else { 2 });
        }
        if let Some(f) = GetProcAddress(lib, PCSTR(136 as *const u8)) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

pub fn set_muted(view: &WebView, muted: bool) {
    unsafe {
        if let Ok(w8) = view.webview().cast::<ICoreWebView2_8>() {
            let _ = w8.SetIsMuted(muted);
        }
    }
}

/// WebView2's own downloads panel.
pub fn open_downloads(view: &WebView) {
    unsafe {
        if let Ok(w9) = view.webview().cast::<ICoreWebView2_9>() {
            let _ = w9.OpenDefaultDownloadDialog();
        }
    }
}

/// Remove cookies, cache and site storage of the whole profile (signs out of sites).
pub fn clear_web_data(view: &WebView) {
    use webview2_com::ClearBrowsingDataCompletedHandler;
    unsafe {
        let Ok(w13) = view.webview().cast::<ICoreWebView2_13>() else { return };
        let Ok(profile) = w13.Profile() else { return };
        let Ok(profile2) = profile.cast::<ICoreWebView2Profile2>() else { return };
        let kinds = COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE | COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE;
        let done = ClearBrowsingDataCompletedHandler::create(Box::new(|_| Ok(())));
        let _ = profile2.ClearBrowsingData(kinds, &done);
    }
}

/// Report the page's icon address whenever it changes.
pub fn watch_favicon(view: &WebView, report: impl Fn(String) + 'static) {
    use webview2_com::FaviconChangedEventHandler;
    unsafe {
        let Ok(w15) = view.webview().cast::<ICoreWebView2_15>() else { return };
        let handler = FaviconChangedEventHandler::create(Box::new(move |sender, _| {
            if let Some(w) = sender.and_then(|s| s.cast::<ICoreWebView2_15>().ok()) {
                let mut uri = PWSTR::null();
                w.FaviconUri(&mut uri)?;
                report(take_pwstr(uri));
            }
            Ok(())
        }));
        let mut token = Default::default();
        let _ = w15.add_FaviconChanged(&handler, &mut token);
    }
}

/// True if another WRisp of this user already holds the instance mutex.
/// The handle is intentionally kept open for the life of the process.
pub fn already_running() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    unsafe {
        let handle = CreateMutexW(None, false, &HSTRING::from("Local\\WRisp-single-instance"));
        handle.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS
    }
}

/// Report the page zoom (percent) whenever it changes (Ctrl +/-/0, Ctrl+wheel).
pub fn watch_zoom(view: &WebView, report: impl Fn(u32) + 'static) {
    use webview2_com::ZoomFactorChangedEventHandler;
    unsafe {
        let handler = ZoomFactorChangedEventHandler::create(Box::new(move |controller, _| {
            if let Some(c) = controller {
                let mut factor = 1.0f64;
                c.ZoomFactor(&mut factor)?;
                report((factor * 100.0).round() as u32);
            }
            Ok(())
        }));
        let mut token = Default::default();
        let _ = view.controller().add_ZoomFactorChanged(&handler, &mut token);
    }
}

/// Current page zoom in percent.
pub fn zoom_percent(view: &WebView) -> Option<u32> {
    let mut factor = 1.0f64;
    unsafe { view.controller().ZoomFactor(&mut factor).ok()? };
    Some((factor * 100.0).round() as u32)
}

/// Tell the whole profile (all tabs) whether pages should prefer light or dark.
pub fn set_color_scheme(view: &WebView, light: bool) {
    unsafe {
        let Ok(w13) = view.webview().cast::<ICoreWebView2_13>() else { return };
        let Ok(profile) = w13.Profile() else { return };
        let scheme = if light { COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT } else { COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK };
        let _ = profile.SetPreferredColorScheme(scheme);
    }
}

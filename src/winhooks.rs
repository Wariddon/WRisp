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
];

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
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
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

pub fn wake(view: &WebView) {
    unsafe {
        if let Ok(w3) = view.webview().cast::<ICoreWebView2_3>() {
            let _ = w3.Resume();
        }
    }
    let _ = view.set_memory_usage_level(MemoryUsageLevel::Normal);
}

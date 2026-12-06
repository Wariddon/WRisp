<p align="center"><img src="assets/icon.png" width="128" alt="WRisp logo"></p>

# WRisp

**v0.4.0** A memory-frugal browser shell written in Rust. WRisp owns the window, tabs and memory policy; page rendering is delegated to the system WebView2 engine (Windows).

## Why

Chrome uses a lot of RAM. WRisp keeps Chromium-class compatibility but manages memory aggressively:

- **Two-stage tab sleep.** After 30 s hidden, a tab is *napped*: WebView2 trims its memory and pauses it, but the page and its state stay intact. After 10 minutes it is *destroyed* and reloaded from its URL when you return. Tabs playing audio are never slept. Under low free RAM both stages happen 4x sooner.
- **Ad / tracker blocker.** Requests to a short list of well-known ad and tracking hosts are blocked. Toggle with the shield button (shows how many were blocked).
- **Process / heap limits and flags.** Low-end device mode, renderer process limit, V8 heap cap, background networking off, no autoplay without interaction.
- **Live memory meter** in the toolbar.

Tuning (environment variables): `WRISP_SLEEP_SECS` (default 30), `WRISP_SUSPEND_SECS` (default 600), `WRISP_ADBLOCK=0`.

## Measured (8 pages, private working set, one run each, Windows 11)

| Config | RAM |
|---|---|
| Chrome, fresh profile, 8 tabs loaded | 579 MB |
| WRisp, 8 tabs loaded | 411 MB |
| WRisp, same 8 tabs after nap stage (all pages kept) | 179 MB |
| WRisp, after destroy stage (1 live tab) | 163 MB |

Notes: single runs, so expect noise. The ad blocker made no measurable difference on these (mostly ad-free) pages. The flags alone changed little. Nearly all the saving comes from the nap stage. Scripts: `bench/bench.ps1` and `bench/bench-variants.ps1`.
## Interface

Chrome-style layout: tabs live in the title bar next to the window controls (frameless window, drag the empty area, double-click to maximize, resize from the edges). The gear button opens **Settings** (`wrisp://settings`), which is an ordinary tab: it naps and is destroyed like any other, so it costs nothing while closed.

Settings (saved to `%APPDATA%\WRisp\settings.json`): nap and destroy timers, low-RAM reaction, ad blocker, search engine (DuckDuckGo, Google, Bing, Brave), restore tabs, DevTools on/off. The page also shows diagnostics: WRisp memory, free RAM, low-memory mode, blocked count, WebView2 version and the state (awake / napping / asleep) of every tab.

The toolbar memory number is the **private working set** of WRisp and all its helper processes (what Task Manager shows as Memory), not the larger plain working set.
## Run

```powershell
cargo run --release
```

Requires Rust and the WebView2 runtime (preinstalled on Windows 11).

## Shortcuts

| Key | Action |
|---|---|
| `Ctrl+T` | New tab |
| `Ctrl+W` | Close tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+L` | Focus the address bar |

Shortcuts also work while a web page has focus. Links that open a new window (`target=_blank`, `window.open`) open as a new WRisp tab; only the foreground tab may do this (basic popup blocking).

## Sessions

Tabs are saved to `%APPDATA%\WRisp\session.json` and restored on the next launch. Only the active tab is loaded; the rest start suspended so a restart costs no extra memory.

## Roadmap

- Measure RAM against Chrome on the same page set
- Chrome extension loading (unpacked, via WebView2)
- Built-in content blocker
- Bookmarks, history, downloads panel, find in page

<p align="center"><img src="assets/icon.png" width="128" alt="WRisp logo"></p>

# WRisp

**v0.4.1** A memory-frugal browser shell written in Rust. WRisp owns the window, tabs and memory policy; page rendering is delegated to the system WebView2 engine (Windows).

## Why

Chrome uses a lot of RAM. WRisp keeps Chromium-class compatibility but manages memory aggressively:

- **Two-stage tab sleep.** After 30 s hidden, a tab is *napped*: WebView2 trims its memory and pauses it, but the page and its state stay intact. After 10 minutes it is *destroyed* and reloaded from its URL when you return. Tabs playing audio are never slept. Under low free RAM both stages happen 4x sooner.
- **Ad / tracker blocker.** Requests to a short list of well-known ad and tracking hosts are blocked. Toggle with the shield button (shows how many were blocked).
- **Process / heap limits and flags.** Renderer process limit, V8 heap cap, background networking off, no autoplay without interaction.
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
| `Ctrl+D` | Bookmark / un-bookmark this page |
| `Ctrl+Shift+O` | Bookmarks page |
| `Ctrl+H` | History page |

Shortcuts also work while a web page has focus. Links that open a new window (`target=_blank`, `window.open`) open as a new WRisp tab; only the foreground tab may do this (basic popup blocking).

## Sessions

Tabs are saved to `%APPDATA%\WRisp\session.json` and restored on the next launch. Only the active tab is loaded; the rest start suspended so a restart costs no extra memory.

## Roadmap

- Measure RAM against Chrome on the same page set
- Chrome extension loading (unpacked, via WebView2)
- Built-in content blocker
- Bookmarks, history, downloads panel, find in page

## History, bookmarks and suggestions (v0.5.0)
- Address-bar suggestions (bookmarks first, then history ranked by host match, visit count and recency), a star button / `Ctrl+D`, a history page (search, delete, clear hour/24h/all) and a bookmarks page with **Import from Chrome**.
- No extra resident RAM by design: history is an append-only `history.jsonl` in `%APPDATA%\WRisp` that is never kept in memory (only the newest ~2 MB is scanned on demand, a lookup took ~10 ms on 20,000 entries). Bookmarks are a small list in `bookmarks.json`.
- Measured with 20,000 history entries + 600 bookmarks: baseline 176 MB vs 181 MB average private working set (4 runs each, within run-to-run noise of about ±10 MB).
- Privacy: history is stored as plain text on your disk; use "Clear all" on the history page to wipe it. There is no incognito mode yet.

## Extensions (v0.6.0)
Settings > Extensions > **Sync from Chrome** lists the extensions in your Chrome profile (read only); tick the ones you want and press **Add selected**. They are copied (unpacked) to `%APPDATA%\WRisp\extensions`, can be switched on/off or removed there, and apply after restarting WRisp.
- Uses WebView2's extension support: Manifest V3 extensions generally work, but not every Chrome API is available, so some extensions may not work.
- Not available yet: toolbar icons / popups for extensions, installing from the Chrome Web Store.
- With no extension enabled nothing extra is loaded. One tiny test extension measured within noise (3 runs each: 188/185/192 MB vs 190/191/186 MB); real extensions with background pages will cost more.
- Measured with all 18 extensions from a real Chrome profile enabled: about 900-1,250 MB (about 30 extension processes) versus about 170 MB with none. Extensions are the biggest RAM cost in any Chromium browser, so enable only the few you need.
- On every start WRisp removes extensions from the WebView2 profile that are not enabled in `extensions\`, so a removed or disabled extension really stops loading.

## Using less CPU / RAM (v0.7.0)
- Minimizing the window now naps the foreground tab too (not if it plays audio). On an animation-heavy test page, 3 runs each: CPU 30-36% of a core before, about 1% after; RAM while minimized 99-285 MB before, 11-194 MB after. No meaningful change while the window is visible.
- Memory polling is less frequent (5 s, 30 s while minimized).
- New setting "Stop videos from playing by themselves" (on by default, applies after restart).
- GPU flags were tested and not adopted: `--disable-gpu` and `--in-process-gpu` roughly doubled CPU.

## Building without Visual Studio
Fetch the Microsoft libraries with [xwin](https://github.com/Jake-Shadle/xwin) (`xwin --accept-license splat --output <dir>`), then:

```powershell
$d = "<dir>"; $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = "rust-lld"; $env:LIB = "$d\crt\lib\x86_64;$d\sdk\lib\um\x86_64;$d\sdk\lib\ucrt\x86_64"; cargo build --release
```

## Menu (v0.8.0)
The toolbar's three-dot button opens a native menu: new tab, History (8 recent), Bookmarks (20 newest), Downloads (`Ctrl+J`), Delete browsing data (`Ctrl+Shift+Del`, history page, including cookies and cache), Settings and extensions. Native popup, so it costs no memory until opened.

## v0.9.0
- Reopen closed tab (`Ctrl+Shift+T`), private tab (`Ctrl+Shift+N`: InPrivate, not saved to history or session), zoom (`Ctrl` `+` / `-` / `0`), site icons on tabs.
- The shield button now allows or blocks ads for the current site only (the global switch stays in Settings). Blocklist grown to about 80 hosts.
- New setting "Tabs kept fully awake" (default 3): older tabs are napped at once.
- One window per user: opening a link while WRisp runs adds a tab to it. Settings > Default browser registers WRisp for the current user (HKCU) and opens Windows "Default apps".

## v0.9.1
The three-dot menu has an Extensions submenu that opens an extension's popup (or options page) as a tab. Popups that act on the current page do not work this way, and there are still no toolbar icons for extensions.

## v0.9.2
Zooming shows the percentage in the address bar; click it to go back to 100%.

## v0.10.0
Settings > Appearance: dark or light theme (applies at once; websites that support it follow). The start page shows the author credit and version.

## v0.11.0
Right-click a tab (like Chrome): New tab to the right, Reload, Duplicate, Pin/Unpin (pinned tabs show only their icon and are restored), Mute site, Close, Close other tabs, Close tabs to the right, Reopen closed tab. Native menus follow the light/dark theme.

## v0.12.0
- Settings, History, Bookmarks and the start page are freed as soon as you switch away (2 fewer processes in the test with 3 pages visited).
- About 40 more tracker and analytics hosts blocked.
- Background tabs: timers wake at most once a minute after 10 s hidden; hidden ad frames are throttled.
- Start page credit: Created with AI and version.

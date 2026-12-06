<p align="center"><img src="assets/icon.png" width="128" alt="WRisp logo"></p>

# WRisp

**v0.2.0** A memory-frugal browser shell written in Rust. WRisp owns the window, tabs and memory policy; page rendering is delegated to the system WebView2 engine (Windows).

## Why

Chrome uses a lot of RAM. WRisp keeps Chromium-class compatibility but manages memory aggressively:

- **Tab suspension** - a background tab idle for 2 minutes has its webview destroyed (its renderer memory is freed) and is reloaded from its URL when you return. Override with `WRISP_SUSPEND_SECS=30`.
- **Process / heap limits** - `--renderer-process-limit=4`, `--max-old-space-size=768`, background networking off.
- **Live memory meter** - the top-right of the toolbar shows total RAM used by WRisp and its helper processes.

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

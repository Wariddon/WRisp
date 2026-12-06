<p align="center"><img src="assets/icon.png" width="128" alt="WRisp logo"></p>

# WRisp

**v0.1.0** - first prototype. A memory-frugal browser shell written in Rust. WRisp owns the window, tabs and memory policy; page rendering is delegated to the system WebView2 engine (Windows).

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

`Ctrl+T` new tab, `Ctrl+L` focus the address bar.

## Roadmap

- Measure RAM against Chrome on the same page set
- Chrome extension loading (unpacked, via WebView2)
- Built-in content blocker
- Persist tabs between sessions, bookmarks, history

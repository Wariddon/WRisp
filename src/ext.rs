//! Browser extensions: scan Chrome's profile, copy chosen extensions into
//! %APPDATA%\WRisp\extensions (unpacked), enable / disable / remove them.
//!
//! Chrome itself is only ever read, never modified. WebView2 loads every folder
//! inside `extensions\` at startup; a disabled extension lives in `extensions-off\`.
//! Nothing is loaded (and no extension machinery is switched on) when the folder is empty.

use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct ExtInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    /// Installed in WRisp and active.
    pub enabled: bool,
    /// Already copied into WRisp (enabled or not).
    pub installed: bool,
}

fn base() -> Option<PathBuf> {
    crate::store::dir()
}

pub fn active_dir() -> Option<PathBuf> {
    base().map(|d| d.join("extensions"))
}

fn off_dir() -> Option<PathBuf> {
    base().map(|d| d.join("extensions-off"))
}

/// True when at least one extension is enabled (only then is extension support switched on).
pub fn has_active() -> bool {
    active_dir()
        .and_then(|d| std::fs::read_dir(d).ok())
        .is_some_and(|mut it| it.any(|e| e.is_ok_and(|e| e.path().join("manifest.json").is_file())))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric())
}

fn read_json(p: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// Name and version from an unpacked extension folder, resolving `__MSG_x__` names.
fn describe(dir: &Path) -> Option<(String, String, bool)> {
    let m = read_json(&dir.join("manifest.json"))?;
    // Themes and hosted apps are not extensions.
    let is_ext = m.get("theme").is_none() && m.get("app").is_none();
    let version = m.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut name = m.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if let Some(key) = name.strip_prefix("__MSG_").and_then(|k| k.strip_suffix("__")) {
        let default = m.get("default_locale").and_then(|v| v.as_str()).unwrap_or("en");
        let mut resolved = None;
        for loc in [default, "en", "en_US", "en_GB"] {
            if let Some(msgs) = read_json(&dir.join("_locales").join(loc).join("messages.json")) {
                if let Some(obj) = msgs.as_object() {
                    let hit = obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(key));
                    if let Some(s) = hit.and_then(|(_, v)| v.get("message")).and_then(|v| v.as_str()) {
                        resolved = Some(s.to_string());
                        break;
                    }
                }
            }
        }
        name = resolved.unwrap_or_else(|| key.to_string());
    }
    if name.is_empty() {
        name = "(unnamed extension)".into();
    }
    Some((name, version, is_ext))
}

fn version_key(v: &str) -> Vec<u64> {
    // Chrome folders look like "1.2.3_0".
    v.split('_').next().unwrap_or(v).split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// Where Chrome keeps its profiles (read only).
fn chrome_user_data() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("WRISP_CHROME_USER_DATA") {
        return Some(PathBuf::from(p));
    }
    std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Google").join("Chrome").join("User Data"))
}

struct Found {
    id: String,
    name: String,
    version: String,
    src: PathBuf,
}

fn scan_chrome_raw() -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    let Some(user_data) = chrome_user_data() else { return out };
    let Ok(profiles) = std::fs::read_dir(&user_data) else { return out };
    for p in profiles.flatten() {
        let pname = p.file_name().to_string_lossy().to_string();
        if pname != "Default" && !pname.starts_with("Profile ") {
            continue;
        }
        let Ok(exts) = std::fs::read_dir(p.path().join("Extensions")) else { continue };
        for e in exts.flatten() {
            let id = e.file_name().to_string_lossy().to_string();
            if !valid_id(&id) || out.iter().any(|f| f.id == id) {
                continue;
            }
            // Newest version folder.
            let mut best: Option<(Vec<u64>, PathBuf)> = None;
            if let Ok(vers) = std::fs::read_dir(e.path()) {
                for v in vers.flatten() {
                    let vp = v.path();
                    if !vp.join("manifest.json").is_file() {
                        continue;
                    }
                    let key = version_key(&v.file_name().to_string_lossy());
                    if best.as_ref().is_none_or(|(k, _)| key > *k) {
                        best = Some((key, vp));
                    }
                }
            }
            let Some((_, src)) = best else { continue };
            if let Some((name, version, true)) = describe(&src) {
                out.push(Found { id, name, version, src });
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Extensions found in Chrome, with whether each is already in WRisp.
pub fn scan_chrome() -> Vec<ExtInfo> {
    let have = installed();
    scan_chrome_raw()
        .into_iter()
        .map(|f| {
            let me = have.iter().find(|h| h.id == f.id);
            ExtInfo { id: f.id, name: f.name, version: f.version, enabled: me.is_some_and(|h| h.enabled), installed: me.is_some() }
        })
        .collect()
}

/// Extensions already copied into WRisp.
pub fn installed() -> Vec<ExtInfo> {
    let mut out = Vec::new();
    for (dir, enabled) in [(active_dir(), true), (off_dir(), false)] {
        let Some(dir) = dir else { continue };
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let id = e.file_name().to_string_lossy().to_string();
            if let Some((name, version, _)) = describe(&e.path()) {
                out.push(ExtInfo { id, name, version, enabled, installed: true });
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// (name, address) of the window each enabled extension offers: its popup,
/// or else its options page.
pub fn pages() -> Vec<(String, String)> {
    let Some(dir) = active_dir() else { return Vec::new() };
    let mut out = Vec::new();
    for e in installed().into_iter().filter(|e| e.enabled) {
        let Some(m) = read_json(&dir.join(&e.id).join("manifest.json")) else { continue };
        let page = ["/action/default_popup", "/browser_action/default_popup", "/options_ui/page", "/options_page"]
            .iter()
            .find_map(|p| m.pointer(p).and_then(|v| v.as_str()).filter(|s| !s.is_empty()));
        if let Some(page) = page {
            out.push((e.name, format!("chrome-extension://{}/{}", e.id, page.trim_start_matches('/'))));
        }
    }
    out
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

/// Copy the chosen Chrome extensions into WRisp. Returns how many were copied.
pub fn import(ids: &[String]) -> usize {
    let Some(active) = active_dir() else { return 0 };
    let off = off_dir();
    let mut n = 0;
    for f in scan_chrome_raw() {
        if !ids.contains(&f.id) {
            continue;
        }
        let in_off = off.as_ref().is_some_and(|o| o.join(&f.id).exists());
        let dst = if in_off { off.as_ref().unwrap().join(&f.id) } else { active.join(&f.id) };
        let tmp = dst.with_extension("new");
        let _ = std::fs::remove_dir_all(&tmp);
        if copy_dir(&f.src, &tmp).is_ok() {
            let _ = std::fs::remove_dir_all(&dst);
            if std::fs::rename(&tmp, &dst).is_ok() {
                n += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
    n
}

pub fn remove(id: &str) {
    if !valid_id(id) {
        return;
    }
    for d in [active_dir(), off_dir()].into_iter().flatten() {
        let _ = std::fs::remove_dir_all(d.join(id));
    }
}

pub fn set_enabled(id: &str, enabled: bool) {
    if !valid_id(id) {
        return;
    }
    let (Some(a), Some(o)) = (active_dir(), off_dir()) else { return };
    let (from, to_dir) = if enabled { (o.join(id), a) } else { (a.join(id), o) };
    if from.exists() {
        let _ = std::fs::create_dir_all(&to_dir);
        let _ = std::fs::rename(from, to_dir.join(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_import_toggle_remove() {
        let root = std::env::temp_dir().join(format!("wrisp-ext-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ver = root.join("chrome/Default/Extensions/abcdefghijklmnopabcdefghijklmnop/1.2_0");
        std::fs::create_dir_all(ver.join("_locales/en")).unwrap();
        std::fs::write(ver.join("manifest.json"), "{\"name\":\"__MSG_appName__\",\"version\":\"1.2\",\"default_locale\":\"en\",\"manifest_version\":3}").unwrap();
        std::fs::write(ver.join("_locales/en/messages.json"), "{\"appName\":{\"message\":\"Test Ext\"}}").unwrap();
        // an older version and a theme must be ignored
        let old = root.join("chrome/Default/Extensions/abcdefghijklmnopabcdefghijklmnop/1.0_0");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("manifest.json"), "{\"name\":\"old\",\"version\":\"1.0\"}").unwrap();
        let theme = root.join("chrome/Default/Extensions/themethemethemethemethemethemethe/1_0");
        std::fs::create_dir_all(&theme).unwrap();
        std::fs::write(theme.join("manifest.json"), "{\"name\":\"T\",\"version\":\"1\",\"theme\":{}}").unwrap();
        unsafe {
            std::env::set_var("WRISP_CHROME_USER_DATA", root.join("chrome"));
            std::env::set_var("WRISP_DATA_DIR", root.join("data"));
        }
        let found = scan_chrome();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Test Ext");
        assert_eq!(found[0].version, "1.2");
        assert!(!has_active());
        assert_eq!(import(&[found[0].id.clone()]), 1);
        assert!(has_active());
        assert!(scan_chrome()[0].installed);
        set_enabled(&found[0].id, false);
        assert!(!has_active());
        assert!(!installed()[0].enabled);
        set_enabled(&found[0].id, true);
        assert!(has_active());
        remove(&found[0].id);
        assert!(installed().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod live {
    /// Manual: imports every extension from the real Chrome profile into WRISP_DATA_DIR.
    #[test]
    #[ignore]
    fn import_all_from_real_chrome() {
        let found = super::scan_chrome();
        for f in &found {
            println!("FOUND {} v{} [{}]", f.name, f.version, f.id);
        }
        let n = super::import(&found.iter().map(|f| f.id.clone()).collect::<Vec<_>>());
        println!("IMPORTED {n}");
    }
}

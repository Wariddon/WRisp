//! User settings, persisted to %APPDATA%\WRisp\settings.json.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Seconds a background tab may stay hidden before it is napped (trim + pause).
    pub sleep_secs: u64,
    /// Minutes before a napped tab is destroyed (page state is lost).
    pub destroy_mins: u64,
    /// Sleep tabs 4x sooner when the machine is low on free RAM.
    pub pressure_aware: bool,
    pub adblock: bool,
    /// duckduckgo | google | bing | brave
    pub search_engine: String,
    /// Allow F12 / Ctrl+Shift+I DevTools.
    pub devtools: bool,
    pub restore_session: bool,
    /// Also stop muted videos from starting by themselves (applies after restart).
    pub block_autoplay: bool,
    /// How many tabs may stay fully awake; older ones are napped at once.
    pub max_awake: u64,
    /// Sites (host names) where the ad blocker is switched off.
    pub allow_ads: Vec<String>,
    /// Hosts whose tabs are silent.
    pub muted_sites: Vec<String>,
    /// dark | light
    pub theme: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sleep_secs: 30,
            destroy_mins: 10,
            pressure_aware: true,
            adblock: true,
            search_engine: "duckduckgo".into(),
            devtools: true,
            restore_session: true,
            block_autoplay: true,
            max_awake: 3,
            allow_ads: Vec::new(),
            muted_sites: Vec::new(),
            theme: "dark".into(),
        }
    }
}

impl Settings {
    pub fn sanitize(&mut self) {
        self.sleep_secs = self.sleep_secs.clamp(5, 3600);
        self.destroy_mins = self.destroy_mins.clamp(1, 240);
        self.max_awake = self.max_awake.clamp(1, 20);
        if self.theme != "light" {
            self.theme = "dark".into();
        }
        if !matches!(self.search_engine.as_str(), "duckduckgo" | "google" | "bing" | "brave") {
            self.search_engine = "duckduckgo".into();
        }
    }

    pub fn light(&self) -> bool {
        self.theme == "light"
    }

    pub fn search_url(&self, encoded_query: &str) -> String {
        let base = match self.search_engine.as_str() {
            "google" => "https://www.google.com/search?q=",
            "bing" => "https://www.bing.com/search?q=",
            "brave" => "https://search.brave.com/search?q=",
            _ => "https://duckduckgo.com/?q=",
        };
        format!("{base}{encoded_query}")
    }
}

pub fn path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("WRisp").join("settings.json"))
}

pub fn load() -> Settings {
    let mut s = path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .unwrap_or_default();
    s.sanitize();
    s
}

pub fn save(s: &Settings) {
    if let Some(p) = path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(s) {
            let _ = std::fs::write(p, json);
        }
    }
}

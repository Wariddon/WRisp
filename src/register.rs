//! Offer WRisp to Windows as a web browser, for the current user only
//! (HKEY_CURRENT_USER). Windows still makes the user pick the default.

use std::os::windows::process::CommandExt;
use std::process::Command;

const NO_WINDOW: u32 = 0x0800_0000;

fn add(key: &str, name: Option<&str>, value: &str) {
    let mut c = Command::new("reg");
    c.args(["add", key]);
    match name {
        Some(n) => c.args(["/v", n]),
        None => c.arg("/ve"),
    };
    let _ = c.args(["/d", value, "/f"]).creation_flags(NO_WINDOW).status();
}

pub fn register_and_open_settings() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.to_string_lossy().to_string();
    let open = format!("\"{exe}\" \"%1\"");
    let icon = format!("{exe},0");
    let class = r"HKCU\Software\Classes\WRispHTML";
    add(class, None, "WRisp HTML Document");
    add(&format!(r"{class}\DefaultIcon"), None, &icon);
    add(&format!(r"{class}\shell\open\command"), None, &open);
    let client = r"HKCU\Software\Clients\StartMenuInternet\WRisp";
    add(client, None, "WRisp");
    add(&format!(r"{client}\DefaultIcon"), None, &icon);
    add(&format!(r"{client}\shell\open\command"), None, &format!("\"{exe}\""));
    let cap = format!(r"{client}\Capabilities");
    add(&cap, Some("ApplicationName"), "WRisp");
    add(&cap, Some("ApplicationDescription"), "Memory-frugal browser");
    for scheme in ["http", "https"] {
        add(&format!(r"{cap}\URLAssociations"), Some(scheme), "WRispHTML");
    }
    for ext in [".htm", ".html"] {
        add(&format!(r"{cap}\FileAssociations"), Some(ext), "WRispHTML");
    }
    add(r"HKCU\Software\RegisteredApplications", Some("WRisp"), r"Software\Clients\StartMenuInternet\WRisp\Capabilities");
    let _ = Command::new("explorer").arg("ms-settings:defaultapps").status();
}

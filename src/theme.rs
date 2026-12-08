//! The built-in pages are written in dark colours; the light theme is the same
//! pages with each colour swapped.

const LIGHT: &[(&str, &str)] = &[
    ("#12141a", "#ffffff"),
    ("#16181d", "#f6f7f9"),
    ("#1b1d23", "#dee1e6"),
    ("#1f222a", "#ffffff"),
    ("#1f4d33", "#d3f0dc"),
    ("#262930", "#d3d6dc"),
    ("#2a2d35", "#ffffff"),
    ("#2a2e37", "#e8eaed"),
    ("#33373f", "#ffffff"),
    ("#3a3f4a", "#e1e4e9"),
    ("#454a54", "#d0d4da"),
    ("#4a4f59", "#c6cad1"),
    ("#4d4420", "#fff1c2"),
    ("#7a2b2b", "#f7c9c9"),
    ("#7aa2ff", "#2f5bd7"),
    ("#8b919c", "#5f6368"),
    ("#8fd19e", "#1a7f37"),
    ("#9aa0ab", "#5f6368"),
    ("#cfd3da", "#5f6368"),
    ("#e4e6eb", "#1f2328"),
    ("#e6cf7a", "#7a5b00"),
    ("#f2c94c", "#c58f00"),
    ("color-scheme: dark", "color-scheme: light"),
];

/// Window background behind the pages.
pub fn background(light: bool) -> (u8, u8, u8, u8) {
    if light { (222, 225, 230, 255) } else { (27, 29, 35, 255) }
}

pub fn apply(html: &str, light: bool) -> String {
    if !light {
        return html.to_string();
    }
    LIGHT.iter().fold(html.to_string(), |s, (from, to)| s.replace(from, to))
}

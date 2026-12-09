//! Theme selection and validation. Presentation is independent of the PTY.

use serde::Deserialize;
use std::{
    env,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

/// Upper bound for a user theme before the TOML parser sees it.
const MAX_THEME_BYTES: u64 = 16_384;

/// Visual settings used by the GPUI root and active terminal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// Stable, displayable preset name.
    pub name: &'static str,
    /// Main backdrop.
    pub background: u32,
    /// Headers, toolbars and status surfaces.
    pub panel: u32,
    /// Terminal background, set separately to show visual depth.
    pub terminal: u32,
    /// Text color for ordinary output.
    pub foreground: u32,
    /// Secondary text color.
    pub muted: u32,
    /// Primary focus and brand color.
    pub accent: u32,
    /// Color used for borders.
    pub border: u32,
    /// Terminal text size in logical pixels.
    pub font_size: f32,
    /// Whether the UI uses short transitions.
    pub motion: bool,
}

impl Theme {
    /// Return one of three shipped palettes from an arbitrary index.
    ///
    /// The index wraps modulo three; the result never reads from disk.
    ///
    /// ```text
    /// Theme::preset(3) uses the same palette as Theme::preset(0).
    /// ```
    pub fn preset(index: usize) -> Self {
        let (name, background, panel, terminal, foreground, muted, accent, border) = match index % 3
        {
            1 => (
                "Violet", 0x13111d, 0x1c1830, 0x100f1a, 0xe9e3fa, 0xae9cc3, 0xc4a0ff, 0x393047,
            ),
            2 => (
                "Glacier", 0x0e1821, 0x152634, 0x0b141e, 0xe2f3ff, 0x91a9bb, 0x83d4ff, 0x294456,
            ),
            _ => (
                "Carbon", 0x11171b, 0x1a2429, 0x0d1417, 0xe6f4ec, 0x94a7a1, 0xabf2b9, 0x30423f,
            ),
        };
        Self {
            name,
            background,
            panel,
            terminal,
            foreground,
            muted,
            accent,
            border,
            font_size: 13.0,
            motion: true,
        }
    }
}

/// Parsed configuration; absent settings retain the selected preset values.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    theme: Overrides,
}

/// Raw user inputs, kept separate from validated GUI colors and metrics.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Overrides {
    preset: Option<String>,
    background: Option<String>,
    panel: Option<String>,
    foreground: Option<String>,
    muted: Option<String>,
    accent: Option<String>,
    motion: Option<bool>,
    font_size: Option<f32>,
}

/// Determine the theme file path, allowing an explicit environment override.
///
/// Returns None if neither the override nor an OS profile directory exists.
pub fn config_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("FLUX_TERMINAL_CONFIG").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(path));
    }
    if cfg!(windows) {
        return env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("FluxTerminal").join("theme.toml"));
    }
    env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .map(|p| p.join("flux-terminal").join("theme.toml"))
}

/// Load a bounded UTF-8 theme from `path`.
///
/// Returns the validated theme; missing, oversized, or malformed files are
/// reported to the caller so it can retain the previous palette.
pub fn load(path: &Path) -> Result<Theme, String> {
    let mut data = String::new();
    let file = File::open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("expected a regular theme file".into());
    }
    file.take(MAX_THEME_BYTES + 1)
        .read_to_string(&mut data)
        .map_err(|e: io::Error| e.to_string())?;
    if data.len() as u64 > MAX_THEME_BYTES {
        return Err("theme exceeds 16 KiB".into());
    }
    parse(&data)
}

/// Parse TOML overrides and atomically build a new theme.
///
/// Only a named built-in palette, six-digit color values and finite font
/// sizes from 10 to 22 pixels are accepted. No partial changes survive an
/// invalid override.
fn parse(data: &str) -> Result<Theme, String> {
    let Config { theme: input } =
        toml::from_str(data).map_err(|e| format!("invalid theme TOML: {e}"))?;
    let index = match input.preset.as_deref() {
        None | Some("carbon") => 0,
        Some("violet") => 1,
        Some("glacier") => 2,
        _ => return Err("preset must be carbon, violet, or glacier".into()),
    };
    let mut theme = Theme::preset(index);
    for (field, value, target) in [
        ("background", input.background, &mut theme.background),
        ("panel", input.panel, &mut theme.panel),
        ("foreground", input.foreground, &mut theme.foreground),
        ("muted", input.muted, &mut theme.muted),
        ("accent", input.accent, &mut theme.accent),
    ] {
        if let Some(value) = value {
            *target = color(&value).ok_or_else(|| format!("{field} must be #RRGGBB"))?;
        }
    }
    if let Some(size) = input.font_size {
        if !(10.0..=22.0).contains(&size) {
            return Err("font_size must be between 10 and 22".into());
        }
        theme.font_size = size;
    }
    if let Some(motion) = input.motion {
        theme.motion = motion;
    }
    Ok(theme)
}

/// Decode one ASCII CSS-style hexadecimal RGB color, or reject it.
fn color(value: &str) -> Option<u32> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Confirm presets are preserved where customization does not override.
    #[test]
    fn resolves_partial_customization() {
        let result =
            parse("[theme]\npreset='violet'\naccent='#12aBCF'\nmotion=false\nfont_size=17")
                .unwrap();
        assert_eq!(result.name, "Violet");
        assert_eq!(result.accent, 0x12abcf);
        assert_eq!(result.panel, Theme::preset(1).panel);
        assert_eq!(result.font_size, 17.0);
        assert!(!result.motion);
    }

    /// Reject malformed input and preserve the caller's last-good settings.
    #[test]
    fn rejects_invalid_values() {
        for data in [
            "accent='red'",
            "accent='#123'",
            "font_size=inf",
            "font_size=27",
            "preset='oops'",
            "unknown=true",
        ] {
            assert!(parse(&format!("[theme]\n{data}")).is_err());
        }
    }
}

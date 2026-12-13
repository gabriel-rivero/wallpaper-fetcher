// Reads Plasma's own light/dark state and flips its "accent colour from wallpaper" switch, the
// closest Linux equivalent of the Windows theme registry keys.

use crate::logging::Logger;
use std::path::Path;
use std::process::Command;

/// Desktop brightness the wallpaper is biased toward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
}

impl ThemeMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }
}

/// Average luminance (0-255) below which a colour counts as dark.
const DARK_LUMINANCE: f64 = 128.0;

/// Plasma's `[Colors:Window] BackgroundNormal` colour, parsed from kdeglobals.
pub fn parse_window_background(ini: &str) -> Option<(u8, u8, u8)> {
    let mut in_window_group = false;

    for raw_line in ini.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }

        if let Some(group) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            in_window_group = group.trim() == "Colors:Window";
            continue;
        }

        if !in_window_group {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "BackgroundNormal" {
            continue;
        }

        return parse_rgb(value.trim());
    }

    None
}

fn parse_rgb(value: &str) -> Option<(u8, u8, u8)> {
    let parts: Vec<&str> = value.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return None;
    }
    let channel = |text: &str| text.parse::<u8>().ok();
    Some((channel(parts[0])?, channel(parts[1])?, channel(parts[2])?))
}

/// Theme implied by a window background colour: dark chrome means a dark desktop.
pub fn mode_for_color((red, green, blue): (u8, u8, u8)) -> ThemeMode {
    let luminance = 0.299 * f64::from(red) + 0.587 * f64::from(green) + 0.114 * f64::from(blue);
    if luminance < DARK_LUMINANCE {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    }
}

/// Current desktop mode from kdeglobals; a missing or unreadable file falls back to light, which
/// matches the Windows build's default.
pub fn current_mode(kdeglobals: &Path) -> ThemeMode {
    std::fs::read_to_string(kdeglobals)
        .ok()
        .and_then(|ini| parse_window_background(&ini))
        .map(mode_for_color)
        .unwrap_or(ThemeMode::Light)
}

/// Turns on Plasma's "accent colour from wallpaper" so the accent follows each change. Returns
/// whether a change was needed. Direct file writes are avoided: kwriteconfig6 is KDE's own writer
/// and notifies plasmashell, so the setting applies without a re-login.
pub fn ensure_accent_from_wallpaper(logger: &Logger) -> bool {
    match read_kconfig("AccentColorFromWallpaper").as_deref() {
        Some("true") => false,
        _ => {
            match write_kconfig("AccentColorFromWallpaper", "true") {
                Ok(()) => logger.log(
                    "Enabled 'accent colour from wallpaper' (kdeglobals [General] AccentColorFromWallpaper).",
                ),
                Err(err) => logger.log(format!(
                    "Could not enable 'accent colour from wallpaper': {err}"
                )),
            }
            true
        }
    }
}

fn read_kconfig(key: &str) -> Option<String> {
    let output = Command::new("kreadconfig6")
        .args(["--file", "kdeglobals", "--group", "General", "--key", key])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() { None } else { Some(value) }
}

fn write_kconfig(key: &str, value: &str) -> Result<(), String> {
    let output = Command::new("kwriteconfig6")
        .args([
            "--file",
            "kdeglobals",
            "--group",
            "General",
            "--key",
            key,
            value,
        ])
        .output()
        .map_err(|err| format!("kwriteconfig6 not available: {err}"))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "kwriteconfig6 exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BREEZE_DARK: &str = "\
[General]
ColorSchemeHash=abc

[Colors:Window]
BackgroundAlternate=41,44,48
BackgroundNormal=32,35,38
ForegroundNormal=252,252,252
";

    const BREEZE_LIGHT: &str = "\
[Colors:Window]
BackgroundNormal=252,252,252

[Colors:View]
BackgroundNormal=0,0,0
";

    #[test]
    fn given_a_dark_palette_when_parsing_the_window_background_then_dark_is_detected() {
        let color = parse_window_background(BREEZE_DARK).expect("colour present");

        assert_eq!(color, (32, 35, 38));
        assert_eq!(mode_for_color(color), ThemeMode::Dark);
    }

    #[test]
    fn given_a_light_palette_when_parsing_then_only_the_window_group_is_read() {
        let color = parse_window_background(BREEZE_LIGHT).expect("colour present");

        assert_eq!(color, (252, 252, 252));
        assert_eq!(mode_for_color(color), ThemeMode::Light);
    }

    #[test]
    fn given_a_palette_without_the_window_group_when_parsing_then_nothing_is_returned() {
        assert_eq!(
            parse_window_background("[Colors:View]\nBackgroundNormal=1,2,3\n"),
            None
        );
        assert_eq!(parse_window_background("BackgroundNormal=1,2,3\n"), None);
        assert_eq!(parse_window_background(""), None);
    }

    #[test]
    fn given_a_malformed_colour_when_parsing_then_nothing_is_returned() {
        assert_eq!(
            parse_window_background("[Colors:Window]\nBackgroundNormal=#203\n"),
            None
        );
        assert_eq!(
            parse_window_background("[Colors:Window]\nBackgroundNormal=1,2\n"),
            None
        );
    }

    #[test]
    fn given_a_missing_file_when_reading_the_mode_then_light_is_the_fallback() {
        let missing = std::path::PathBuf::from("/nonexistent/kdeglobals");

        assert_eq!(current_mode(&missing), ThemeMode::Light);
    }
}

// Login startup: a systemd user unit that runs `--watch`, the Linux equivalent of the Windows
// HKCU Run entry. graphical-session.target ties it to the Plasma session, so no manual delay is
// needed and the service dies with the session.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Where the unit file lives and what it is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupUnit {
    pub dir: PathBuf,
    pub file: PathBuf,
    pub unit_name: String,
}

pub const UNIT_NAME: &str = "wallpaper-fetcher.service";

/// `~/.config/systemd/user` next to this app's config directory, so XDG overrides are respected.
pub fn unit_for_config_dir(config_dir: &Path) -> StartupUnit {
    let systemd_dir = config_dir
        .parent()
        .map(|config_home| config_home.join("systemd").join("user"))
        .unwrap_or_else(|| PathBuf::from("/etc/systemd/user"));

    StartupUnit {
        file: systemd_dir.join(UNIT_NAME),
        dir: systemd_dir,
        unit_name: UNIT_NAME.to_string(),
    }
}

/// Quotes an ExecStart path the way systemd does: only paths with whitespace or quotes need it.
pub fn systemd_quote_exec(path: &Path) -> String {
    let text = path.to_string_lossy().to_string();
    let needs_quotes =
        text.chars().any(char::is_whitespace) || text.contains('"') || text.contains('\'');

    if !needs_quotes {
        return text;
    }

    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Renders the unit file for the given binary.
pub fn render_unit(executable: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=Wallpaper Fetcher (random wallpaper per monitor)\n\
         Documentation=https://github.com/gabriel-rivero/wallpaper-fetcher\n\
         PartOf=graphical-session.target\n\
         After=plasma-plasmashell.service\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec} --watch\n\
         Restart=on-failure\n\
         RestartSec=15\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n",
        exec = systemd_quote_exec(executable)
    )
}

/// Writes the unit and enables it for the next login (starting it now as well).
pub fn install(unit: &StartupUnit, executable: &Path) -> Result<(), String> {
    std::fs::create_dir_all(&unit.dir)
        .map_err(|err| format!("creating {} failed: {err}", unit.dir.display()))?;
    std::fs::write(&unit.file, render_unit(executable))
        .map_err(|err| format!("writing {} failed: {err}", unit.file.display()))?;

    run_systemctl(&["daemon-reload"])?;
    run_systemctl(&["enable", "--now", &unit.unit_name])
}

/// Disables and removes the unit.
pub fn uninstall(unit: &StartupUnit) -> Result<bool, String> {
    let mut removed = false;

    if unit.file.exists() {
        run_systemctl(&["disable", "--now", &unit.unit_name])?;
        std::fs::remove_file(&unit.file)
            .map_err(|err| format!("removing {} failed: {err}", unit.file.display()))?;
        removed = true;
    }

    run_systemctl(&["daemon-reload"])?;
    Ok(removed)
}

fn run_systemctl(args: &[&str]) -> Result<(), String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|err| format!("systemctl not available: {err}"))?;

    if output.status.success() {
        return Ok(());
    }

    Err(format!(
        "systemctl --user {} failed ({}): {}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_config_dir_when_resolving_the_unit_then_it_sits_in_the_systemd_user_dir() {
        let unit = unit_for_config_dir(Path::new("/home/kai/.config/wallpaper-fetcher"));

        assert_eq!(unit.dir, PathBuf::from("/home/kai/.config/systemd/user"));
        assert_eq!(
            unit.file,
            PathBuf::from("/home/kai/.config/systemd/user/wallpaper-fetcher.service")
        );
    }

    #[test]
    fn given_a_plain_path_when_quoting_for_systemd_then_it_is_left_alone() {
        assert_eq!(
            systemd_quote_exec(Path::new("/home/kai/.local/bin/wallpaper-fetcher")),
            "/home/kai/.local/bin/wallpaper-fetcher"
        );
    }

    #[test]
    fn given_a_path_with_spaces_when_quoting_for_systemd_then_it_is_double_quoted() {
        assert_eq!(
            systemd_quote_exec(Path::new("/home/kai/my tools/wallpaper-fetcher")),
            "\"/home/kai/my tools/wallpaper-fetcher\""
        );
    }

    #[test]
    fn given_an_executable_when_rendering_the_unit_then_watch_mode_and_the_session_wiring_are_set()
    {
        let unit = render_unit(Path::new("/usr/local/bin/wallpaper-fetcher"));

        assert!(unit.contains("ExecStart=/usr/local/bin/wallpaper-fetcher --watch"));
        assert!(unit.contains("PartOf=graphical-session.target"));
        assert!(unit.contains("WantedBy=graphical-session.target"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.starts_with("[Unit]\n"));
    }
}

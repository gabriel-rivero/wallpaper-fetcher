// Plasma 6 wallpaper backend: sets a wallpaper per screen through plasmashell's scripting D-Bus
// interface, the Linux equivalent of the Windows IDesktopWallpaper COM calls.

use crate::logging::Logger;
use crate::util::js_string;
use std::path::Path;

/// One Plasma containment (desktop) as reported by plasmashell.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct ScreenState {
    /// Qt screen number; matches the compositor's output order.
    pub screen: u32,
    pub plugin: String,
    pub image: String,
}

/// Plasma's image wallpaper plugin and its "preserve aspect ratio, crop to fill" fill mode.
const PLUGIN_NAME: &str = "org.kde.image";
const FILL_MODE_CROP: i32 = 2;

/// Builds the script that sets one screen's wallpaper image.
pub fn build_apply_script(screen: u32, image_url: &str) -> String {
    format!(
        "var target = {screen}; var image = {}; var written = 0; \
         desktops().forEach(function (desktop) {{ \
           if (desktop.screen !== target) return; \
           desktop.wallpaperPlugin = {plugin}; \
           desktop.currentConfigGroup = [\"Wallpaper\", {plugin}, \"General\"]; \
           desktop.writeConfig(\"Image\", image); \
           desktop.writeConfig(\"FillMode\", {fill_mode}); \
           written += 1; \
         }}); \
         print(written > 0 ? \"ok\" : \"no-screen\");",
        js_string(image_url),
        plugin = js_string(PLUGIN_NAME),
        fill_mode = FILL_MODE_CROP,
    )
}

/// Builds the script that reports every desktop's screen number and configured image.
pub fn build_read_script() -> String {
    format!(
        "print(JSON.stringify(desktops().map(function (desktop) {{ \
           desktop.currentConfigGroup = [\"Wallpaper\", {plugin}, \"General\"]; \
           return {{ screen: desktop.screen, \
                     plugin: String(desktop.wallpaperPlugin), \
                     image: String(desktop.readConfig(\"Image\")) }}; \
         }})));",
        plugin = js_string(PLUGIN_NAME),
    )
}

/// Parses the JSON the read script prints.
pub fn parse_screen_states(json: &str) -> Result<Vec<ScreenState>, String> {
    serde_json::from_str(json.trim()).map_err(|err| format!("unexpected plasmashell output: {err}"))
}

/// The image a screen currently shows, if any.
pub fn image_for_screen(states: &[ScreenState], screen: u32) -> Option<&str> {
    states
        .iter()
        .find(|state| state.screen == screen)
        .map(|state| state.image.as_str())
}

/// A session-scoped connection to org.kde.plasmashell.
pub struct PlasmaSession {
    connection: zbus::blocking::Connection,
    logger: Logger,
}

impl PlasmaSession {
    pub fn connect(logger: &Logger) -> Result<Self, String> {
        let connection = zbus::blocking::Connection::session()
            .map_err(|err| format!("no D-Bus session bus ({err}); is this a desktop session?"))?;

        Ok(Self {
            connection,
            logger: logger.clone(),
        })
    }

    /// Sets `image` as the wallpaper of `screen`.
    pub fn apply_wallpaper(&self, screen: u32, image: &Path) -> Result<(), String> {
        let image_url = crate::util::to_file_url(image);
        let reply = self.evaluate(&build_apply_script(screen, &image_url))?;

        match reply.trim() {
            "ok" => Ok(()),
            "no-screen" => Err(format!(
                "plasmashell has no desktop for screen {screen}; the monitor list may be stale"
            )),
            other => Err(format!("unexpected plasmashell reply: {other}")),
        }
    }

    /// Reads every screen's current wallpaper.
    pub fn read_screens(&self) -> Result<Vec<ScreenState>, String> {
        let reply = self.evaluate(&build_read_script())?;
        parse_screen_states(&reply)
    }

    /// Applies `image` to `screen` and confirms plasmashell kept it.
    pub fn apply_and_verify(&self, screen: u32, image: &Path) -> Result<(), String> {
        self.apply_wallpaper(screen, image)?;

        let expected = crate::util::to_file_url(image);
        let states = self.read_screens()?;
        match image_for_screen(&states, screen) {
            Some(current) if current == expected => Ok(()),
            Some(current) => {
                self.logger.log(format!(
                    "Screen {screen} reports '{current}' instead of '{expected}' after applying."
                ));
                Err(format!("screen {screen} did not keep the new wallpaper"))
            }
            None => Err(format!("plasmashell no longer lists screen {screen}")),
        }
    }

    fn evaluate(&self, script: &str) -> Result<String, String> {
        let reply = self
            .connection
            .call_method(
                Some("org.kde.plasmashell"),
                "/PlasmaShell",
                Some("org.kde.PlasmaShell"),
                "evaluateScript",
                &(script,),
            )
            .map_err(|err| {
                format!("plasmashell evaluateScript failed ({err}); is Plasma running?")
            })?;

        let body = reply.body();
        body.deserialize::<String>()
            .map_err(|err| format!("plasmashell returned a non-string reply: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_screen_and_image_when_building_the_apply_script_then_both_are_embedded() {
        let script = build_apply_script(1, "file:///tmp/my%20wall.jpg");

        assert!(script.contains("var target = 1;"));
        assert!(script.contains("var image = \"file:///tmp/my%20wall.jpg\";"));
        assert!(script.contains("desktop.screen !== target"));
        assert!(script.contains("writeConfig(\"Image\", image)"));
        assert!(script.contains("writeConfig(\"FillMode\", 2)"));
    }

    #[test]
    fn given_quotes_in_a_url_when_building_the_apply_script_then_the_literal_stays_intact() {
        let script = build_apply_script(0, "file:///tmp/a\"b.jpg");

        assert!(script.contains("var image = \"file:///tmp/a\\\"b.jpg\";"));
    }

    #[test]
    fn given_plasmashell_output_when_parsing_screen_states_then_every_screen_is_read() {
        let json = r#"[
            {"screen":0,"plugin":"org.kde.image","image":"file:///tmp/a.jpg"},
            {"screen":1,"plugin":"org.kde.image","image":""}
        ]"#;

        let states = parse_screen_states(json).expect("valid JSON");

        assert_eq!(states.len(), 2);
        assert_eq!(image_for_screen(&states, 0), Some("file:///tmp/a.jpg"));
        assert_eq!(image_for_screen(&states, 1), Some(""));
        assert_eq!(image_for_screen(&states, 7), None);
    }

    #[test]
    fn given_non_json_plasmashell_output_when_parsing_then_it_is_an_error() {
        assert!(parse_screen_states("undefined").is_err());
    }
}

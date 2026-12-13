// Plasma 6 wallpaper backend: sets a wallpaper per screen through plasmashell's scripting D-Bus
// interface, the Linux equivalent of the Windows IDesktopWallpaper COM calls.

use crate::display::OutputInfo;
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

/// Distinct screen numbers plasmashell reported, ascending.
pub fn distinct_screen_numbers(states: &[ScreenState]) -> Vec<u32> {
    let mut numbers: Vec<u32> = states.iter().map(|state| state.screen).collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

/// Pairs each attached display with a Plasma screen number.
///
/// Both lists come from the compositor, so they line up in order; pairing the sorted screen numbers
/// rather than the positions handles a containment left behind by a monitor that is no longer
/// attached, and a numbering gap, instead of writing to a screen number that does not exist.
pub fn pair_outputs_with_screens(
    active: &[OutputInfo],
    states: &[ScreenState],
) -> Vec<(u32, OutputInfo)> {
    distinct_screen_numbers(states)
        .into_iter()
        .zip(active.iter().cloned())
        .collect()
}

/// Interprets the apply script's reply.
pub fn parse_apply_reply(screen: u32, reply: &str) -> Result<(), String> {
    match reply.trim() {
        "ok" => Ok(()),
        "no-screen" => Err(format!(
            "plasmashell has no desktop for screen {screen}; the monitor list may be stale"
        )),
        other => Err(format!("unexpected plasmashell reply: {other}")),
    }
}

/// Confirms plasmashell reports `expected_url` for `screen` after a write.
pub fn verify_screen(
    states: &[ScreenState],
    screen: u32,
    expected_url: &str,
) -> Result<(), String> {
    match image_for_screen(states, screen) {
        Some(current) if current == expected_url => Ok(()),
        Some(current) => Err(format!(
            "screen {screen} reports '{current}' instead of '{expected_url}' after applying"
        )),
        None => Err(format!("plasmashell no longer lists screen {screen}")),
    }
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
        parse_apply_reply(screen, &reply)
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
        let verified = verify_screen(&states, screen, &expected);

        if verified.is_err() {
            self.logger.log(format!(
                "Screen {screen} did not keep '{expected}' after applying."
            ));
        }
        verified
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

    fn state(screen: u32, image: &str) -> ScreenState {
        ScreenState {
            screen,
            plugin: PLUGIN_NAME.to_string(),
            image: image.to_string(),
        }
    }

    fn output(name: &str, priority: u32) -> OutputInfo {
        OutputInfo {
            name: name.to_string(),
            width: 2560,
            height: 1440,
            position: (0, 0),
            is_enabled: true,
            is_connected: true,
            priority,
        }
    }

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

    #[test]
    fn given_each_apply_reply_when_interpreting_it_then_failures_name_the_screen() {
        assert_eq!(parse_apply_reply(0, "ok\n"), Ok(()));
        assert!(
            parse_apply_reply(3, "no-screen")
                .expect_err("no desktop")
                .contains("screen 3")
        );
        assert!(
            parse_apply_reply(0, "TypeError")
                .expect_err("unexpected")
                .contains("TypeError")
        );
    }

    #[test]
    fn given_the_expected_image_when_verifying_then_the_screen_passes() {
        let states = vec![state(0, "file:///tmp/new.jpg")];

        assert_eq!(verify_screen(&states, 0, "file:///tmp/new.jpg"), Ok(()));
    }

    #[test]
    fn given_a_different_image_when_verifying_then_the_mismatch_is_reported() {
        let states = vec![state(0, "file:///tmp/old.jpg")];

        let error = verify_screen(&states, 0, "file:///tmp/new.jpg").expect_err("mismatch");

        assert!(error.contains("file:///tmp/old.jpg"));
        assert!(error.contains("screen 0"));
    }

    #[test]
    fn given_a_screen_that_vanished_when_verifying_then_it_is_reported() {
        let states = vec![state(0, "file:///tmp/new.jpg")];

        let error = verify_screen(&states, 1, "file:///tmp/new.jpg").expect_err("screen gone");

        assert!(error.contains("no longer lists screen 1"));
    }

    #[test]
    fn given_more_compositor_outputs_than_plasma_desktops_when_pairing_then_the_extra_is_unused() {
        // The common case here: two containments, one attached display, screen 0 is the real one.
        let states = vec![state(0, "file:///tmp/a.jpg"), state(1, "")];
        let active = vec![output("DP-2", 1)];

        let pairs = pair_outputs_with_screens(&active, &states);

        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, 0);
        assert_eq!(pairs[0].1.name, "DP-2");
    }

    #[test]
    fn given_a_screen_number_gap_when_pairing_then_the_real_numbers_are_used() {
        let states = vec![state(0, ""), state(2, "")];
        let active = vec![output("DP-2", 1), output("HDMI-A-1", 0)];

        let pairs = pair_outputs_with_screens(&active, &states);

        assert_eq!(
            pairs.iter().map(|(screen, _)| *screen).collect::<Vec<_>>(),
            vec![0, 2],
            "never writes to a screen number plasmashell does not have"
        );
        assert_eq!(pairs[1].1.name, "HDMI-A-1");
    }

    #[test]
    fn given_the_display_then_the_screen_numbers_are_deduplicated_and_sorted() {
        let states = vec![state(1, ""), state(0, ""), state(1, "")];

        assert_eq!(distinct_screen_numbers(&states), vec![0, 1]);
    }
}

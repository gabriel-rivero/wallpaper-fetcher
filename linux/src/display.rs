// Monitor enumeration through kscreen-doctor's JSON output: which outputs are attached and
// enabled, the native pixel size each wallpaper must fill (rotation applied), and which one is the
// primary display.

use serde_json::Value;
use std::process::Command;

/// One attached output, as far as wallpaper sizing cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputInfo {
    pub name: String,
    pub width: u32,
    /// Offset in the layout; part of the layout signature because Plasma's screen numbers follow
    /// the compositor's order, which a rearrangement changes.
    pub position: (i32, i32),
    pub height: u32,
    pub is_enabled: bool,
    pub is_connected: bool,
    /// kscreen's primary marker: the primary output has the highest value (1 on Plasma 6).
    pub priority: u32,
}

/// Attached outputs that should receive a wallpaper, in screen order.
pub fn active_outputs(outputs: &[OutputInfo]) -> Vec<OutputInfo> {
    outputs
        .iter()
        .filter(|output| output.is_enabled && output.is_connected && output.width > 0)
        .cloned()
        .collect()
}

/// The display Plasma treats as primary (kscreen's highest priority), falling back to the first
/// active output when nothing is marked.
pub fn primary_output(active: &[OutputInfo]) -> Option<&OutputInfo> {
    let highest = active.iter().map(|output| output.priority).max()?;
    if highest == 0 {
        return active.first();
    }
    active.iter().find(|output| output.priority == highest)
}

/// A stable string describing the display layout; a change means a wallpaper pass is due. Order and
/// position count, because they decide which panel is which screen.
pub fn layout_signature(outputs: &[OutputInfo]) -> String {
    outputs
        .iter()
        .map(|output| {
            format!(
                "{}:{}+{}+{}x{}:{}:{}",
                output.name,
                output.position.0,
                output.position.1,
                output.width,
                output.height,
                output.is_enabled as u8,
                output.is_connected as u8
            )
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Parses `kscreen-doctor -j`. Outputs keep kscreen's order, which is the compositor's.
pub fn parse_outputs(json: &str) -> Result<Vec<OutputInfo>, String> {
    let root: Value = serde_json::from_str(json).map_err(|err| format!("kscreen JSON: {err}"))?;
    let outputs = root
        .get("outputs")
        .and_then(Value::as_array)
        .ok_or_else(|| "kscreen JSON has no outputs array".to_string())?;

    Ok(outputs
        .iter()
        .map(|output| {
            let name = output
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let layout_width = number_at(output, &["size", "width"]);
            let layout_height = number_at(output, &["size", "height"]);
            let rotation = number_at(output, &["rotation"]);

            // A 90/270 degree rotation swaps the layout size; the mode's own size is the pixel
            // count the panel really has, so prefer it when it is available.
            let (mode_width, mode_height) = current_mode_size(output);
            let (pixel_width, pixel_height) = match (mode_width, mode_height) {
                (Some(mode_w), Some(mode_h)) => (mode_w, mode_h),
                _ => (layout_width, layout_height),
            };
            let is_sideways = rotation == 2 || rotation == 8;
            let (width, height) = if is_sideways {
                (pixel_height, pixel_width)
            } else {
                (pixel_width, pixel_height)
            };

            OutputInfo {
                name,
                width,
                height,
                position: (
                    signed_number_at(output, &["pos", "x"]),
                    signed_number_at(output, &["pos", "y"]),
                ),
                is_enabled: output
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                is_connected: output
                    .get("connected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                priority: number_at(output, &["priority"]),
            }
        })
        .collect())
}

fn number_at(value: &Value, path: &[&str]) -> u32 {
    signed_number_at(value, path).max(0) as u32
}

fn signed_number_at(value: &Value, path: &[&str]) -> i32 {
    let mut cursor = value;
    for key in path {
        cursor = match cursor.get(*key) {
            Some(next) => next,
            None => return 0,
        };
    }
    cursor
        .as_i64()
        .and_then(|number| i32::try_from(number).ok())
        .unwrap_or(0)
}

/// Size of the mode kscreen reports as current, if it is listed with its own size.
fn current_mode_size(output: &Value) -> (Option<u32>, Option<u32>) {
    let Some(current_id) = output.get("currentModeId").map(mode_id_text) else {
        return (None, None);
    };
    let Some(modes) = output.get("modes").and_then(Value::as_array) else {
        return (None, None);
    };

    let current = modes
        .iter()
        .find(|mode| mode.get("id").map(mode_id_text).as_deref() == Some(current_id.as_str()));

    match current {
        Some(mode) => {
            let width = number_at(mode, &["size", "width"]);
            let height = number_at(mode, &["size", "height"]);
            ((width > 0).then_some(width), (height > 0).then_some(height))
        }
        None => (None, None),
    }
}

/// kscreen writes mode ids as strings, but some builds emit numbers; compare them as text either way.
fn mode_id_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Runs `kscreen-doctor -j` and parses the result.
pub fn load_outputs() -> Result<Vec<OutputInfo>, String> {
    let output = Command::new("kscreen-doctor")
        .arg("-j")
        .output()
        .map_err(|err| format!("kscreen-doctor not available: {err}"))?;

    if !output.status.success() {
        return Err(format!(
            "kscreen-doctor -j exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    parse_outputs(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_OUTPUTS: &str = r#"{
        "outputs": [
            {
                "name": "DP-2",
                "connected": true,
                "enabled": true,
                "currentModeId": "2",
                "rotation": 1,
                "priority": 1,
                "pos": { "x": 0, "y": 0 },
                "size": { "width": 2560, "height": 1440 },
                "modes": [
                    { "id": "1", "name": "2560x1440@60", "size": { "width": 2560, "height": 1440 } },
                    { "id": "2", "name": "2560x1440@180", "size": { "width": 2560, "height": 1440 } }
                ]
            },
            {
                "name": "HDMI-A-1",
                "connected": true,
                "enabled": true,
                "currentModeId": "4",
                "rotation": 2,
                "priority": 0,
                "pos": { "x": 2560, "y": 0 },
                "size": { "width": 1080, "height": 1920 },
                "modes": [
                    { "id": "4", "name": "1920x1080@60", "size": { "width": 1920, "height": 1080 } }
                ]
            }
        ]
    }"#;

    #[test]
    fn given_a_rotated_output_when_parsing_then_pixel_dims_follow_the_rotation() {
        let outputs = parse_outputs(TWO_OUTPUTS).expect("fixture parses");

        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].width, 2560);
        assert_eq!(outputs[0].height, 1440);
        // Rotation 2 is 90 degrees: a 1920x1080 panel becomes a 1080x1920 wallpaper target.
        assert_eq!(outputs[1].width, 1080);
        assert_eq!(outputs[1].height, 1920);
        assert_eq!(outputs[1].position, (2560, 0));
    }

    #[test]
    fn given_disabled_outputs_when_filtering_then_only_enabled_connected_ones_remain() {
        let mut outputs = parse_outputs(TWO_OUTPUTS).expect("fixture parses");
        outputs[1].is_enabled = false;

        let active = active_outputs(&outputs);

        assert_eq!(active.len(), 1);
        assert_eq!(active[0].name, "DP-2");
    }

    #[test]
    fn given_a_marked_primary_when_selecting_then_it_wins_over_list_position() {
        let outputs = parse_outputs(TWO_OUTPUTS).expect("fixture parses");
        let active = active_outputs(&outputs);

        let primary = primary_output(&active).expect("a primary");

        assert_eq!(primary.name, "DP-2");
    }

    #[test]
    fn given_the_primary_second_in_the_list_when_selecting_then_priority_decides() {
        let mut outputs = parse_outputs(TWO_OUTPUTS).expect("fixture parses");
        outputs[0].priority = 0;
        outputs[1].priority = 1;
        let active = active_outputs(&outputs);

        let primary = primary_output(&active).expect("a primary");

        assert_eq!(
            primary.name, "HDMI-A-1",
            "kscreen priority, not array position"
        );
    }

    #[test]
    fn given_no_priority_marks_when_selecting_then_the_first_active_output_is_used() {
        let mut outputs = parse_outputs(TWO_OUTPUTS).expect("fixture parses");
        outputs[0].priority = 0;
        outputs[1].priority = 0;
        let active = active_outputs(&outputs);

        assert_eq!(
            primary_output(&active).map(|o| o.name.as_str()),
            Some("DP-2")
        );
        assert_eq!(primary_output(&[]), None);
    }

    #[test]
    fn given_a_layout_when_computing_the_signature_then_position_and_order_count() {
        let outputs = parse_outputs(TWO_OUTPUTS).expect("fixture parses");
        let signature = layout_signature(&outputs);

        assert!(signature.starts_with("DP-2:0+0+2560x1440:1:1"));
        assert!(signature.contains("HDMI-A-1:2560+0+1080x1920:1:1"));

        // Reversed order is a different layout: it changes which panel is which screen.
        let mut reversed = outputs.clone();
        reversed.reverse();
        assert_ne!(layout_signature(&reversed), signature);

        // Swapping the displays left/right changes the signature even though the set is equal.
        let swapped: Vec<OutputInfo> = outputs
            .iter()
            .map(|output| OutputInfo {
                position: (-output.position.0, output.position.1),
                ..output.clone()
            })
            .collect();
        assert_ne!(layout_signature(&swapped), signature);

        // Unplugging a display changes it too.
        let unplugged: Vec<OutputInfo> = outputs
            .iter()
            .map(|output| OutputInfo {
                is_connected: output.name == "DP-2",
                ..output.clone()
            })
            .collect();
        assert_ne!(layout_signature(&unplugged), signature);
    }

    #[test]
    fn given_json_without_outputs_when_parsing_then_it_is_an_error() {
        assert!(parse_outputs("{}").is_err());
        assert!(parse_outputs("not json").is_err());
    }
}

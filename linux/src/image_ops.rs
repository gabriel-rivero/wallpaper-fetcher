// Image preparation: cover-fit crop/resize to a monitor's exact resolution, and average luminance
// used to match a candidate to the desktop's light/dark mode.

use image::imageops::FilterType;
use image::{ExtendedColorType, ImageEncoder};
use std::fs::File;
use std::path::Path;

/// JPEG quality for the prepared wallpaper, matching the Windows build.
const JPEG_QUALITY: u8 = 92;

/// Perceived luminance (0 = black, 255 = white) averaged over every pixel.
pub fn average_brightness(bytes: &[u8]) -> Result<f64, String> {
    let image = image::load_from_memory(bytes).map_err(|err| format!("decode failed: {err}"))?;
    let rgb = image.to_rgb8();

    let mut sum = 0.0f64;
    let mut count = 0u64;
    for pixel in rgb.pixels() {
        let [red, green, blue] = pixel.0;
        sum += 0.299 * f64::from(red) + 0.587 * f64::from(green) + 0.114 * f64::from(blue);
        count += 1;
    }

    if count == 0 {
        return Ok(128.0);
    }
    Ok(sum / count as f64)
}

/// Size the source must be scaled to so it covers the target completely (the larger ratio wins).
pub fn cover_scale_dims(
    source_width: u32,
    source_height: u32,
    target_width: u32,
    target_height: u32,
) -> (u32, u32) {
    if source_width == 0 || source_height == 0 {
        return (target_width, target_height);
    }

    let width_ratio = f64::from(target_width) / f64::from(source_width);
    let height_ratio = f64::from(target_height) / f64::from(source_height);
    let scale = width_ratio.max(height_ratio);

    let scaled_width = (f64::from(source_width) * scale).ceil().max(1.0) as u32;
    let scaled_height = (f64::from(source_height) * scale).ceil().max(1.0) as u32;

    (
        scaled_width.max(target_width),
        scaled_height.max(target_height),
    )
}

/// Top-left corner of the centred crop inside the scaled image.
pub fn center_crop_origin(
    scaled_width: u32,
    scaled_height: u32,
    target_width: u32,
    target_height: u32,
) -> (u32, u32) {
    (
        scaled_width.saturating_sub(target_width) / 2,
        scaled_height.saturating_sub(target_height) / 2,
    )
}

/// Scales `source` to cover `target_width` x `target_height`, centre-crops it, and writes the JPEG.
pub fn crop_resize_to_fill(
    source: &Path,
    destination: &Path,
    target_width: u32,
    target_height: u32,
) -> Result<(), String> {
    let image = image::ImageReader::open(source)
        .map_err(|err| format!("opening {} failed: {err}", source.display()))?
        .with_guessed_format()
        .map_err(|err| format!("detecting the format of {} failed: {err}", source.display()))?
        .decode()
        .map_err(|err| format!("decoding {} failed: {err}", source.display()))?;

    let (scaled_width, scaled_height) =
        cover_scale_dims(image.width(), image.height(), target_width, target_height);

    let scaled = image.resize_exact(scaled_width, scaled_height, FilterType::Lanczos3);
    let (origin_x, origin_y) =
        center_crop_origin(scaled_width, scaled_height, target_width, target_height);
    let cropped = scaled.crop_imm(origin_x, origin_y, target_width, target_height);

    let file = File::create(destination)
        .map_err(|err| format!("creating {} failed: {err}", destination.display()))?;
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(file, JPEG_QUALITY);
    encoder
        .write_image(
            cropped.to_rgb8().as_raw(),
            target_width,
            target_height,
            ExtendedColorType::Rgb8,
        )
        .map_err(|err| format!("encoding {} failed: {err}", destination.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_jpeg(width: u32, height: u32, level: u8) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([level, level, level]));
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95)
            .write_image(image.as_raw(), width, height, ExtendedColorType::Rgb8)
            .expect("encode fixture");
        bytes
    }

    #[test]
    fn given_a_wider_source_when_covering_a_target_then_width_ratio_wins() {
        // 16:9 source into a 4:3 target: scaled to 1920x1080 -> 2560x1440 for a 1920x1440 target.
        let (width, height) = cover_scale_dims(1920, 1080, 1920, 1440);

        assert_eq!((width, height), (2560, 1440));
    }

    #[test]
    fn given_a_taller_source_when_covering_a_target_then_height_ratio_wins() {
        // 9:16 source into a 16:9 target: 2560/1080 wins, 1920 * 2.371 rounds up to 4552.
        let (width, height) = cover_scale_dims(1080, 1920, 2560, 1440);

        assert_eq!((width, height), (2560, 4552));
    }

    #[test]
    fn given_a_source_smaller_than_the_target_when_covering_then_it_scales_up() {
        let (width, height) = cover_scale_dims(640, 480, 2560, 1440);

        assert!(width >= 2560 && height >= 1440);
        assert!(width > 640);
    }

    #[test]
    fn given_an_oversized_scaled_image_when_cropping_then_the_origin_is_centred() {
        assert_eq!(center_crop_origin(2560, 1440, 1920, 1440), (320, 0));
        assert_eq!(center_crop_origin(2560, 4551, 2560, 1440), (0, 1555));
        assert_eq!(center_crop_origin(1920, 1080, 1920, 1080), (0, 0));
    }

    #[test]
    fn given_a_dark_image_when_measuring_brightness_then_it_is_below_the_dark_threshold() {
        let brightness = average_brightness(&solid_jpeg(64, 64, 8)).expect("decodes");

        assert!(brightness < 20.0, "expected dark, measured {brightness}");
    }

    #[test]
    fn given_a_light_image_when_measuring_brightness_then_it_is_above_the_light_threshold() {
        let brightness = average_brightness(&solid_jpeg(64, 64, 245)).expect("decodes");

        assert!(brightness > 235.0, "expected light, measured {brightness}");
    }

    #[test]
    fn given_garbage_bytes_when_measuring_brightness_then_it_is_an_error() {
        assert!(average_brightness(b"not an image").is_err());
    }

    #[test]
    fn given_an_odd_source_when_cropping_to_fill_then_the_output_has_the_exact_target_size() {
        let dir = std::env::temp_dir().join(format!("wf-crop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let source = dir.join("source.jpg");
        let destination = dir.join("out.jpg");
        std::fs::write(&source, solid_jpeg(1600, 900, 120)).expect("write source");

        crop_resize_to_fill(&source, &destination, 2560, 1440).expect("crop succeeds");

        let prepared = image::ImageReader::open(&destination)
            .expect("open output")
            .decode()
            .expect("decode output");
        assert_eq!((prepared.width(), prepared.height()), (2560, 1440));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

use crate::compositor::RenderedTile;
use crate::error::RenderError;

/// Quantitative visual comparison metrics between two RGBA8 [`RenderedTile`]s
/// (or a sub-region thereof).
#[derive(Debug, Clone, PartialEq)]
pub struct VisualDiffReport {
    /// Width in pixels of the evaluated region.
    pub width: u32,
    /// Height in pixels of the evaluated region.
    pub height: u32,
    /// Maximum absolute per-channel difference across all evaluated RGBA channels.
    pub max_channel_diff: u8,
    /// Mean absolute error across all evaluated RGBA channel samples.
    pub mean_abs_error: f64,
    /// Peak signal-to-noise ratio in decibels (`f64::INFINITY` when MSE is zero).
    pub psnr_db: f64,
    /// Global luminance Structural Similarity Index (SSIM) in `[0.0, 1.0]`.
    pub ssim: f64,
    /// Number of pixels where at least one RGBA channel differs.
    pub differing_pixels: usize,
}

#[inline]
fn luminance(rgba: &[u8; 4]) -> f64 {
    0.299 * f64::from(rgba[0]) + 0.587 * f64::from(rgba[1]) + 0.114 * f64::from(rgba[2])
}

/// Compares two same-sized RGBA8 [`RenderedTile`]s over an optional `(x, y, width, height)`
/// sub-region (defaulting to the full image) and returns a [`VisualDiffReport`].
pub fn compare_tiles(
    a: &RenderedTile,
    b: &RenderedTile,
    region: Option<(u32, u32, u32, u32)>,
) -> Result<VisualDiffReport, RenderError> {
    if a.width != b.width || a.height != b.height {
        return Err(RenderError::Rasterize(format!(
            "tile dimension mismatch: a is {}x{} vs b is {}x{}",
            a.width, a.height, b.width, b.height
        )));
    }

    let expected_len = (a.width as usize)
        .checked_mul(a.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| RenderError::Rasterize("tile byte size overflow".to_owned()))?;

    if a.pixels_rgba.len() != expected_len || b.pixels_rgba.len() != expected_len {
        return Err(RenderError::Rasterize(format!(
            "tile buffer size mismatch: expected {expected_len} bytes, got a={} and b={}",
            a.pixels_rgba.len(),
            b.pixels_rgba.len()
        )));
    }

    let (rx, ry, rw, rh) = region.unwrap_or((0, 0, a.width, a.height));
    if rw == 0 || rh == 0 {
        return Err(RenderError::Rasterize(format!(
            "comparison region must be non-empty, got {rw}x{rh}"
        )));
    }

    let end_x = rx
        .checked_add(rw)
        .ok_or_else(|| RenderError::Rasterize("comparison region x + width overflow".to_owned()))?;
    let end_y = ry.checked_add(rh).ok_or_else(|| {
        RenderError::Rasterize("comparison region y + height overflow".to_owned())
    })?;

    if end_x > a.width || end_y > a.height {
        return Err(RenderError::Rasterize(format!(
            "comparison region ({rx}, {ry}, {rw}, {rh}) exceeds tile bounds ({}x{})",
            a.width, a.height
        )));
    }

    let stride = (a.width as usize) * 4;
    let x_start = (rx as usize) * 4;
    let x_end = (end_x as usize) * 4;

    let mut max_channel_diff: u8 = 0;
    let mut differing_pixels: usize = 0;
    let mut sum_abs_diff: u64 = 0;
    let mut sum_sq_diff: f64 = 0.0;
    let mut sum_ya: f64 = 0.0;
    let mut sum_yb: f64 = 0.0;
    let mut luma_identical = true;

    for y in ry..end_y {
        let row_off = (y as usize) * stride;
        let row_a = &a.pixels_rgba[row_off + x_start..row_off + x_end];
        let row_b = &b.pixels_rgba[row_off + x_start..row_off + x_end];

        for (pa, pb) in row_a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(row_b.as_chunks::<4>().0.iter())
        {
            let mut pixel_differs = false;
            for c in 0..4 {
                let diff = pa[c].abs_diff(pb[c]);
                if diff > 0 {
                    pixel_differs = true;
                }
                if diff > max_channel_diff {
                    max_channel_diff = diff;
                }
                sum_abs_diff += u64::from(diff);
                let df = f64::from(diff);
                sum_sq_diff += df * df;
            }
            if pixel_differs {
                differing_pixels += 1;
            }

            if pa[0] != pb[0] || pa[1] != pb[1] || pa[2] != pb[2] {
                luma_identical = false;
            }
            sum_ya += luminance(pa);
            sum_yb += luminance(pb);
        }
    }

    let pixel_count = (rw as usize) * (rh as usize);
    let n = pixel_count as f64;
    let channel_samples = (pixel_count * 4) as f64;

    let mean_abs_error = (sum_abs_diff as f64) / channel_samples;
    let mse = sum_sq_diff / channel_samples;
    let psnr_db = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * ((255.0 * 255.0) / mse).log10()
    };

    let ssim = if luma_identical {
        1.0
    } else {
        let mean_a = sum_ya / n;
        let mean_b = sum_yb / n;

        let mut sum_var_a = 0.0_f64;
        let mut sum_var_b = 0.0_f64;
        let mut sum_cov = 0.0_f64;

        for y in ry..end_y {
            let row_off = (y as usize) * stride;
            let row_a = &a.pixels_rgba[row_off + x_start..row_off + x_end];
            let row_b = &b.pixels_rgba[row_off + x_start..row_off + x_end];

            for (pa, pb) in row_a
                .as_chunks::<4>()
                .0
                .iter()
                .zip(row_b.as_chunks::<4>().0.iter())
            {
                let da = luminance(pa) - mean_a;
                let db = luminance(pb) - mean_b;
                sum_var_a += da * da;
                sum_var_b += db * db;
                sum_cov += da * db;
            }
        }

        let var_a = sum_var_a / n;
        let var_b = sum_var_b / n;
        let cov_ab = sum_cov / n;

        const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
        const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);

        let numerator = (2.0 * mean_a * mean_b + C1) * (2.0 * cov_ab + C2);
        let denominator = (mean_a * mean_a + mean_b * mean_b + C1) * (var_a + var_b + C2);
        if denominator == 0.0 {
            1.0
        } else {
            (numerator / denominator).clamp(0.0, 1.0)
        }
    };

    Ok(VisualDiffReport {
        width: rw,
        height: rh,
        max_channel_diff,
        mean_abs_error,
        psnr_db,
        ssim,
        differing_pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_tile(width: u32, height: u32, rgba: [u8; 4]) -> RenderedTile {
        let mut pixels_rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for _ in 0..(width * height) {
            pixels_rgba.extend_from_slice(&rgba);
        }
        RenderedTile {
            width,
            height,
            pixels_rgba,
        }
    }

    #[test]
    fn compare_tiles_identical_reports_perfect_match() {
        let a = make_solid_tile(16, 16, [240, 240, 240, 255]);
        let b = a.clone();

        let report = compare_tiles(&a, &b, None).expect("identical tiles compare cleanly");
        assert_eq!(report.width, 16);
        assert_eq!(report.height, 16);
        assert_eq!(report.max_channel_diff, 0);
        assert_eq!(report.mean_abs_error, 0.0);
        assert!(report.psnr_db.is_infinite());
        assert_eq!(report.ssim, 1.0);
        assert_eq!(report.differing_pixels, 0);
    }

    #[test]
    fn compare_tiles_modified_detects_differences() {
        let a = make_solid_tile(16, 16, [255, 255, 255, 255]);
        let mut b = a.clone();

        // Paint a 4x4 dark red patch in the top-left corner.
        for y in 0..4usize {
            for x in 0..4usize {
                let off = (y * 16 + x) * 4;
                b.pixels_rgba[off] = 180;
                b.pixels_rgba[off + 1] = 20;
                b.pixels_rgba[off + 2] = 20;
                b.pixels_rgba[off + 3] = 255;
            }
        }

        let report = compare_tiles(&a, &b, None).expect("modified tiles compare cleanly");
        assert_eq!(report.differing_pixels, 16);
        assert_eq!(report.max_channel_diff, 235);
        assert!(report.mean_abs_error > 0.0);
        assert!(report.psnr_db.is_finite());
        assert!(report.ssim < 1.0);
    }

    #[test]
    fn compare_tiles_subregion_isolates_untouched_area() {
        let a = make_solid_tile(16, 16, [255, 255, 255, 255]);
        let mut b = a.clone();

        // Modify only the top-left 4x4 pixels.
        for y in 0..4usize {
            for x in 0..4usize {
                let off = (y * 16 + x) * 4;
                b.pixels_rgba[off] = 0;
                b.pixels_rgba[off + 1] = 0;
                b.pixels_rgba[off + 2] = 0;
                b.pixels_rgba[off + 3] = 255;
            }
        }

        // Untouched bottom-right 8x8 region must still be a perfect match.
        let untouched =
            compare_tiles(&a, &b, Some((8, 8, 8, 8))).expect("untouched region compares cleanly");
        assert_eq!(untouched.width, 8);
        assert_eq!(untouched.height, 8);
        assert_eq!(untouched.differing_pixels, 0);
        assert_eq!(untouched.max_channel_diff, 0);
        assert_eq!(untouched.mean_abs_error, 0.0);
        assert!(untouched.psnr_db.is_infinite());
        assert_eq!(untouched.ssim, 1.0);

        // Modified top-left 4x4 region must report all 16 pixels differing.
        let modified =
            compare_tiles(&a, &b, Some((0, 0, 4, 4))).expect("modified region compares cleanly");
        assert_eq!(modified.differing_pixels, 16);
        assert!(modified.ssim < 1.0);
    }

    #[test]
    fn compare_tiles_rejects_invalid_inputs() {
        let a = make_solid_tile(8, 8, [255, 255, 255, 255]);
        let wrong_size = make_solid_tile(8, 4, [255, 255, 255, 255]);

        assert!(matches!(
            compare_tiles(&a, &wrong_size, None),
            Err(RenderError::Rasterize(_))
        ));
        assert!(matches!(
            compare_tiles(&a, &a, Some((4, 4, 8, 4))),
            Err(RenderError::Rasterize(_))
        ));
        assert!(matches!(
            compare_tiles(&a, &a, Some((0, 0, 0, 4))),
            Err(RenderError::Rasterize(_))
        ));
    }
}

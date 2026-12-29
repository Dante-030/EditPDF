use std::sync::Arc;

use editpdf_model::PageId;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::{RenderCache, RenderSettings, vello_cpu};
use rayon::prelude::*;

use crate::compositor::{RenderedTile, TileKey};
use crate::error::RenderError;

/// Default square tile dimension in device pixels for tiled page rasterization.
pub const DEFAULT_TILE_SIZE: u32 = 512;

/// Maximum rasterized dimension (width or height in device pixels) to prevent
/// `u16` overflow in `vello_cpu` and excessive memory allocation.
const MAX_RENDER_DIMENSION: f32 = 8192.0;

fn validate_tile_params(scale: f32, tile_size: u32) -> Result<(), RenderError> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(RenderError::Rasterize(format!(
            "invalid render scale: {scale}"
        )));
    }
    if tile_size == 0 {
        return Err(RenderError::Rasterize(
            "tile_size must be greater than zero".to_owned(),
        ));
    }
    Ok(())
}

fn compute_scaled_dimensions(
    base_width: f32,
    base_height: f32,
    page_index: usize,
    scale: f32,
) -> Result<(f32, u32, u32), RenderError> {
    let max_base_dim = base_width.max(base_height);
    if !max_base_dim.is_finite() || max_base_dim <= 0.0 {
        return Err(RenderError::Rasterize(format!(
            "page {page_index} has invalid dimensions ({base_width}x{base_height})"
        )));
    }

    let max_allowed_scale =
        (MAX_RENDER_DIMENSION / max_base_dim).min(f32::from(u16::MAX) / max_base_dim);
    let clamped_scale = scale.min(max_allowed_scale);

    let full_w = (base_width * clamped_scale)
        .round()
        .clamp(1.0, MAX_RENDER_DIMENSION) as u32;
    let full_h = (base_height * clamped_scale)
        .round()
        .clamp(1.0, MAX_RENDER_DIMENSION) as u32;

    Ok((clamped_scale, full_w, full_h))
}

/// Rasterizes a single clipped tile `(tile_x, tile_y)` of a PDF page into an
/// opaque-white-backed RGBA8 [`RenderedTile`].
pub fn render_page_tile_rgba(
    pdf_bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    page_index: usize,
    scale: f32,
    tile_x: u32,
    tile_y: u32,
    tile_size: u32,
) -> Result<RenderedTile, RenderError> {
    validate_tile_params(scale, tile_size)?;

    let pdf = Pdf::new_with_password(pdf_bytes, password.unwrap_or(""))
        .map_err(|err| RenderError::Rasterize(format!("failed to load PDF: {err:?}")))?;

    let pages = pdf.pages();
    let page = pages
        .get(page_index)
        .ok_or(RenderError::PageOutOfRange(page_index))?;

    let (base_width, base_height) = page.render_dimensions();
    let (clamped_scale, full_w, full_h) =
        compute_scaled_dimensions(base_width, base_height, page_index, scale)?;

    let ox = tile_x.checked_mul(tile_size).ok_or_else(|| {
        RenderError::Rasterize(format!("tile_x offset overflow ({tile_x} * {tile_size})"))
    })?;
    let oy = tile_y.checked_mul(tile_size).ok_or_else(|| {
        RenderError::Rasterize(format!("tile_y offset overflow ({tile_y} * {tile_size})"))
    })?;

    if ox >= full_w || oy >= full_h {
        return Err(RenderError::Rasterize(format!(
            "tile ({tile_x}, {tile_y}) at origin ({ox}, {oy}) is outside scaled page bounds ({full_w}x{full_h})"
        )));
    }

    let tw = tile_size.min(full_w - ox);
    let th = tile_size.min(full_h - oy);
    let tw_u16 = u16::try_from(tw)
        .map_err(|_| RenderError::Rasterize(format!("tile width {tw} exceeds u16::MAX")))?;
    let th_u16 = u16::try_from(th)
        .map_err(|_| RenderError::Rasterize(format!("tile height {th} exceeds u16::MAX")))?;

    let cache = RenderCache::new();
    let interpreter_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();

    let mut ctx = vello_cpu::RenderContext::new(tw_u16, th_u16);
    let transform = Affine::translate((-f64::from(ox), -f64::from(oy)))
        * Affine::scale(f64::from(clamped_scale))
        * page.initial_transform(true).to_kurbo();

    hayro::render_into(
        page,
        &cache,
        &interpreter_settings,
        &render_settings,
        &mut ctx,
        transform,
    );
    ctx.flush();

    let mut pixmap = vello_cpu::Pixmap::new(tw_u16, th_u16);
    ctx.render_with(
        &mut pixmap,
        &mut vello_cpu::Resources::default(),
        vello_cpu::RasterizerSettings {
            target_init: vello_cpu::TargetInit::Clear(vello_cpu::color::palette::css::WHITE),
            ..Default::default()
        },
    );

    Ok(RenderedTile {
        width: tw,
        height: th,
        pixels_rgba: pixmap.data_as_u8_slice().to_vec(),
    })
}

/// Rasterizes all tiles covering a scaled PDF page in parallel across Rayon worker threads.
///
/// Each worker thread instantiates its own thread-local `hayro::RenderCache` so no
/// non-`Send` state is shared across threads.
pub fn render_page_grid_parallel(
    pdf_bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    page_index: usize,
    scale: f32,
    tile_size: u32,
) -> Result<Vec<(TileKey, RenderedTile)>, RenderError> {
    validate_tile_params(scale, tile_size)?;

    let pdf = Pdf::new_with_password(Arc::clone(&pdf_bytes), password.unwrap_or(""))
        .map_err(|err| RenderError::Rasterize(format!("failed to load PDF: {err:?}")))?;

    let pages = pdf.pages();
    let page = pages
        .get(page_index)
        .ok_or(RenderError::PageOutOfRange(page_index))?;

    let (base_width, base_height) = page.render_dimensions();
    let (_clamped_scale, full_w, full_h) =
        compute_scaled_dimensions(base_width, base_height, page_index, scale)?;

    let cols = full_w.div_ceil(tile_size);
    let rows = full_h.div_ceil(tile_size);
    let page_id = PageId(page_index as u64 + 1);
    let zoom_bucket = (scale * 100.0).round() as u32;

    let mut coords = Vec::with_capacity((cols as usize).saturating_mul(rows as usize));
    for tile_y in 0..rows {
        for tile_x in 0..cols {
            coords.push((tile_x, tile_y));
        }
    }

    coords
        .into_par_iter()
        .map(|(tile_x, tile_y)| {
            let tile = render_page_tile_rgba(
                Arc::clone(&pdf_bytes),
                password,
                page_index,
                scale,
                tile_x,
                tile_y,
                tile_size,
            )?;
            let key = TileKey {
                page_id,
                zoom_bucket,
                tile_x,
                tile_y,
            };
            Ok((key, tile))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal valid 1-page PDF (600x400 pt) in memory with accurate xref offsets.
    fn minimal_valid_pdf_600x400() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");

        let obj1_offset = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        let obj2_offset = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let obj3_offset = out.len();
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 400] >>\nendobj\n",
        );

        let xref_offset = out.len();
        let xref = format!(
            "xref\n0 4\n0000000000 65535 f \n{obj1_offset:010} 00000 n \n{obj2_offset:010} 00000 n \n{obj3_offset:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        );
        out.extend_from_slice(xref.as_bytes());
        out
    }

    #[test]
    fn render_page_tile_rgba_clips_edge_tile() {
        let pdf_bytes = Arc::new(minimal_valid_pdf_600x400());
        // With a 600x400 page at scale 1.0 and DEFAULT_TILE_SIZE (512),
        // tile (1, 0) spans x=[512..600) (width 88) and y=[0..400) (height 400).
        let tile = render_page_tile_rgba(pdf_bytes, None, 0, 1.0, 1, 0, DEFAULT_TILE_SIZE)
            .expect("clipped edge tile should render");

        assert_eq!(tile.width, 88);
        assert_eq!(tile.height, 400);
        assert_eq!(tile.pixels_rgba.len(), (88 * 400 * 4) as usize);
    }

    #[test]
    fn render_page_tile_rgba_rejects_out_of_bounds_tile() {
        let pdf_bytes = Arc::new(minimal_valid_pdf_600x400());
        let err = render_page_tile_rgba(pdf_bytes, None, 0, 1.0, 2, 0, DEFAULT_TILE_SIZE);
        assert!(matches!(err, Err(RenderError::Rasterize(_))));
    }

    #[test]
    fn render_page_grid_parallel_renders_complete_grid() {
        let pdf_bytes = Arc::new(minimal_valid_pdf_600x400());
        // 600x400 at scale 1.0 with tile_size 256 -> 3 cols x 2 rows = 6 tiles.
        let tiles = render_page_grid_parallel(pdf_bytes, None, 0, 1.0, 256)
            .expect("parallel tile grid should render");

        assert_eq!(tiles.len(), 6);
        for (key, tile) in &tiles {
            assert_eq!(key.page_id, PageId(1));
            assert_eq!(key.zoom_bucket, 100);
            assert!(tile.width > 0 && tile.width <= 256);
            assert!(tile.height > 0 && tile.height <= 256);
            assert_eq!(
                tile.pixels_rgba.len(),
                (tile.width as usize) * (tile.height as usize) * 4
            );
        }
    }
}

use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender};
use editpdf_model::PageId;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

use crate::compositor::{RenderedTile, TileKey};
use crate::error::RenderError;

/// Maximum rasterized dimension (width or height in device pixels) to prevent
/// `u16` overflow in `hayro::Pixmap` and excessive memory allocation.
const MAX_RENDER_DIMENSION: f32 = 8192.0;

/// Request to rasterize a PDF page (or thumbnail) on the background render worker.
#[derive(Clone, Debug)]
pub struct RenderRequest {
    /// Logical identifier of the page in the scene model.
    pub page_id: PageId,
    /// Zero-based page index in the underlying PDF document.
    pub page_index: usize,
    /// Quantized zoom bucket used as part of the [`TileKey`].
    pub zoom_bucket: u32,
    /// Rasterization scale factor (1.0 = 72 DPI).
    pub scale: f32,
    /// Whether this render is for a sidebar thumbnail rather than the main viewport.
    pub is_thumbnail: bool,
}

/// Completed rasterization response produced by [`AsyncRenderWorker`].
#[derive(Debug)]
pub struct RenderResponse {
    /// Cache key identifying the rendered page/zoom tile.
    pub key: TileKey,
    /// Whether this response corresponds to a thumbnail request.
    pub is_thumbnail: bool,
    /// Rasterized RGBA8 pixel buffer, or an error if rendering failed.
    pub result: Result<RenderedTile, RenderError>,
}

/// Synchronously rasterizes a single PDF page to an opaque-white-backed RGBA8 [`RenderedTile`].
pub fn render_page_rgba(
    pdf_bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    page_index: usize,
    scale: f32,
) -> Result<RenderedTile, RenderError> {
    let pdf = Pdf::new_with_password(pdf_bytes, password.unwrap_or(""))
        .map_err(|err| RenderError::Rasterize(format!("failed to load PDF: {err:?}")))?;
    let cache = RenderCache::new();
    let interpreter_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();

    render_page_with_cache(
        &pdf,
        page_index,
        scale,
        &cache,
        &interpreter_settings,
        &render_settings,
    )
}

fn render_page_with_cache<'a>(
    pdf: &'a Pdf,
    page_index: usize,
    scale: f32,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
) -> Result<RenderedTile, RenderError> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(RenderError::Rasterize(format!(
            "invalid render scale: {scale}"
        )));
    }

    let pages = pdf.pages();
    let page = pages
        .get(page_index)
        .ok_or(RenderError::PageOutOfRange(page_index))?;

    let (base_width, base_height) = page.render_dimensions();
    let max_base_dim = base_width.max(base_height);
    if !max_base_dim.is_finite() || max_base_dim <= 0.0 {
        return Err(RenderError::Rasterize(format!(
            "page {page_index} has invalid dimensions ({base_width}x{base_height})"
        )));
    }

    let max_allowed_scale =
        (MAX_RENDER_DIMENSION / max_base_dim).min(f32::from(u16::MAX) / max_base_dim);
    let clamped_scale = scale.min(max_allowed_scale);

    let pixmap_settings = PixmapSettings {
        x_scale: clamped_scale,
        y_scale: clamped_scale,
        bg_color: hayro::vello_cpu::color::palette::css::WHITE,
    };

    let pixmap = hayro::render(
        page,
        cache,
        interpreter_settings,
        render_settings,
        &pixmap_settings,
    );

    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    if width == 0 || height == 0 {
        return Err(RenderError::Rasterize(format!(
            "page {page_index} rendered to zero-sized pixmap ({width}x{height})"
        )));
    }

    Ok(RenderedTile {
        width,
        height,
        pixels_rgba: pixmap.data_as_u8_slice().to_vec(),
    })
}

/// Dedicated background worker thread owning a non-`Send` `hayro::RenderCache` and
/// rasterizing [`RenderRequest`]s asynchronously.
#[derive(Debug)]
pub struct AsyncRenderWorker {
    request_tx: Sender<RenderRequest>,
    response_rx: Receiver<RenderResponse>,
    _worker_handle: Option<JoinHandle<()>>,
}

impl AsyncRenderWorker {
    /// Spawns a dedicated background render thread for `pdf_bytes`.
    ///
    /// Returns `Err(RenderError::Rasterize(_))` if the PDF cannot be opened with `password`
    /// or if the worker thread cannot be spawned.
    pub fn spawn(pdf_bytes: Arc<Vec<u8>>, password: Option<String>) -> Result<Self, RenderError> {
        let (request_tx, request_rx) = crossbeam_channel::unbounded::<RenderRequest>();
        let (response_tx, response_rx) = crossbeam_channel::unbounded::<RenderResponse>();
        let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<(), RenderError>>(1);

        let handle = thread::Builder::new()
            .name("editpdf-render".into())
            .spawn(move || {
                let pdf = match Pdf::new_with_password(pdf_bytes, password.as_deref().unwrap_or(""))
                {
                    Ok(pdf) => {
                        let _ = init_tx.send(Ok(()));
                        pdf
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(RenderError::Rasterize(format!(
                            "failed to load PDF: {err:?}"
                        ))));
                        return;
                    }
                };

                let cache = RenderCache::new();
                let interpreter_settings = InterpreterSettings::default();
                let render_settings = RenderSettings::default();

                while let Ok(req) = request_rx.recv() {
                    let result = render_page_with_cache(
                        &pdf,
                        req.page_index,
                        req.scale,
                        &cache,
                        &interpreter_settings,
                        &render_settings,
                    );

                    let response = RenderResponse {
                        key: TileKey {
                            page_id: req.page_id,
                            zoom_bucket: req.zoom_bucket,
                            tile_x: 0,
                            tile_y: 0,
                        },
                        is_thumbnail: req.is_thumbnail,
                        result,
                    };

                    if response_tx.send(response).is_err() {
                        tracing::trace!("render response channel disconnected; stopping worker");
                        break;
                    }
                }
            })
            .map_err(|err| {
                RenderError::Rasterize(format!("failed to spawn render worker thread: {err}"))
            })?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                request_tx,
                response_rx,
                _worker_handle: Some(handle),
            }),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(RenderError::Rasterize(
                "render worker thread terminated before initialization".into(),
            )),
        }
    }

    /// Enqueues a [`RenderRequest`] for background rasterization.
    pub fn request_render(&self, req: RenderRequest) {
        if let Err(err) = self.request_tx.send(req) {
            tracing::trace!(
                ?err,
                "failed to enqueue render request; worker disconnected"
            );
        }
    }

    /// Non-blockingly polls for the next completed [`RenderResponse`].
    pub fn try_recv(&self) -> Option<RenderResponse> {
        self.response_rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal valid 1-page PDF (200x100 pt) in memory with accurate xref offsets.
    fn minimal_valid_pdf() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");

        let obj1_offset = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        let obj2_offset = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let obj3_offset = out.len();
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>\nendobj\n",
        );

        let xref_offset = out.len();
        let xref = format!(
            "xref\n0 4\n0000000000 65535 f \n{obj1_offset:010} 00000 n \n{obj2_offset:010} 00000 n \n{obj3_offset:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        );
        out.extend_from_slice(xref.as_bytes());
        out
    }

    #[test]
    fn render_page_rgba_renders_minimal_pdf() {
        let pdf_bytes = Arc::new(minimal_valid_pdf());
        let tile = render_page_rgba(pdf_bytes, None, 0, 1.0).expect("page 0 should render");

        assert!(tile.width > 0);
        assert!(tile.height > 0);
        assert_eq!(
            tile.pixels_rgba.len(),
            (tile.width * tile.height * 4) as usize
        );
    }
}

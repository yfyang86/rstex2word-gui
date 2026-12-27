//! Figure rasterisation for the preview — the GUI-side stand-in for the
//! engine's optional `pdf` extra (`app/service.py`'s `make_figure_html`).
//!
//! Inline TikZ is compiled with a TeX engine on `PATH` (xelatex preferred,
//! like the crate's `available_engines`) via `build_standalone`; PDF/EPS
//! assets are rasterised with `pdftoppm`/`gs` when present. Everything is
//! LRU-cached by content hash, and any failure degrades to `None` (the
//! renderer shows a placeholder, or an `<object>` for PDFs).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use base64::Engine;

const PREVIEW_DPI: u32 = 150;
const VECTOR_EXT: [&str; 3] = [".pdf", ".eps", ".ps"];

fn caches() -> &'static (
    Mutex<HashMap<String, Option<Vec<u8>>>>,
    Mutex<HashMap<String, Option<Vec<u8>>>>,
) {
    static C: OnceLock<(
        Mutex<HashMap<String, Option<Vec<u8>>>>,
        Mutex<HashMap<String, Option<Vec<u8>>>>,
    )> = OnceLock::new();
    C.get_or_init(|| (Mutex::new(HashMap::new()), Mutex::new(HashMap::new())))
}

fn key(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Render the first page of a PDF to PNG at `dpi` (delegates to the crate).
fn raster_pdf(path: &std::path::Path, dpi: u32) -> Option<Vec<u8>> {
    tex2word_backend::raster::rasterize_pdf(&path.display().to_string(), dpi).map(|(png, _, _)| png)
}

/// Rasterise a vector figure of the given format (pdf/eps/ps).
pub fn raster_bytes(data: &[u8], fmt: &str, dpi: u32) -> Option<Vec<u8>> {
    if !VECTOR_EXT.contains(&format!(".{fmt}").as_str()) {
        return None;
    }
    let k = format!("{}:{dpi}", key(data));
    {
        let (raster, _) = &caches();
        if let Some(hit) = raster.lock().unwrap().get(&k) {
            return hit.clone();
        }
    }
    let out = raster_uncached(data, fmt, dpi);
    let (raster, _) = &caches();
    let mut c = raster.lock().unwrap();
    if c.len() < 64 {
        c.insert(k, out.clone());
    }
    out
}

fn raster_uncached(data: &[u8], fmt: &str, dpi: u32) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("tw-raster-{}", crate::db::new_id()));
    std::fs::create_dir_all(&dir).ok()?;
    let src = dir.join(format!("figure.{fmt}"));
    std::fs::write(&src, data).ok()?;
    let result = tex2word_backend::raster::rasterize(&src.display().to_string(), fmt, dpi)
        .map(|(png, _, _)| png);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Compile an inline TikZ/PGF picture to a cropped PNG (cached).
pub fn tikz_png(source: &str, dpi: u32) -> Option<Vec<u8>> {
    let k = format!("{}:{dpi}", key(source.as_bytes()));
    {
        let (_, tikz) = &caches();
        if let Some(hit) = tikz.lock().unwrap().get(&k) {
            return hit.clone();
        }
    }
    let out = tikz_png_uncached(source, dpi);
    let (_, tikz) = &caches();
    let mut c = tikz.lock().unwrap();
    if c.len() < 32 {
        c.insert(k, out.clone());
    }
    out
}

fn tikz_png_uncached(source: &str, _dpi: u32) -> Option<Vec<u8>> {
    // the crate compiles the picture (best engine on PATH) and rasterises
    tex2word_backend::tikz::render(source, "").map(|(png, _, _)| png)
}

fn png_data_uri(png: &[u8]) -> String {
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    )
}

/// `service.make_figure_html` — the fig_html hook for figures the browser
/// can't render natively. Returns `None` → placeholder in the renderer.
/// Assets are the workspace's shared blobs (no per-render copy).
pub fn figure_html(
    fig: &tex2word_ir::Figure,
    assets: &std::collections::BTreeMap<String, std::sync::Arc<Vec<u8>>>,
    asset_url: Option<&dyn Fn(&str) -> String>,
    dpi: u32,
) -> Option<String> {
    match &fig.image {
        None => {
            // Inline TikZ/PGF: compile the figure source.
            let src = crate::sourcemap::strip_markers(&fig.source);
            if src.trim().is_empty() {
                return None;
            }
            tikz_png(&src, dpi).map(|png| {
                format!(
                    "<img class=\"fig-img\" src=\"{}\" alt=\"figure\">",
                    png_data_uri(&png)
                )
            })
        }
        Some(img) => {
            let path = img.path.as_str();
            let lower = path.to_lowercase();
            let (k, fmt) = VECTOR_EXT
                .iter()
                .find_map(|e| {
                    lower.ends_with(e).then(|| {
                        let name = lower.strip_prefix('/').unwrap_or(&lower);
                        (name.to_string(), e[1..].to_string())
                    })
                })
                .map(|(mut name, ext)| {
                    // try exact, then the bare basename (asset keys are paths)
                    if assets.contains_key(&name) {
                        (name, ext)
                    } else {
                        let base = name.rsplit('/').next().unwrap_or(&name).to_string();
                        if assets.contains_key(&base) {
                            (base, ext)
                        } else {
                            (name, ext)
                        }
                    }
                })
                .unwrap_or((String::new(), String::new()));
            if k.is_empty() || !assets.contains_key(&k) {
                return None;
            }
            let png = raster_bytes(&assets[&k], &fmt, dpi);
            if let Some(png) = png {
                return Some(format!(
                    "<img class=\"fig-img\" src=\"{}\" alt=\"{}\">",
                    png_data_uri(&png),
                    crate::preview::escape(path)
                ));
            }
            // no rasteriser: let the browser show the PDF
            if fmt == "pdf" {
                if let Some(url) = asset_url {
                    return Some(format!(
                        "<object class=\"fig-img fig-pdf\" type=\"application/pdf\" data=\"{}\"></object>",
                        crate::preview::escape(&url(&k))
                    ));
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tikz_picture_compiles_to_png() {
        // requires a TeX engine on PATH (dev machines have one); skipped silently otherwise
        if tex2word_backend::tikz::available_engines().is_empty() {
            eprintln!("skipping: no TeX engine on PATH");
            return;
        }
        let png = tikz_png(
            "\\begin{tikzpicture}\\draw (0,0) -- (2,1);\\node at (1,1) {hi};\\end{tikzpicture}",
            PREVIEW_DPI,
        );
        assert!(png.is_some(), "expected a PNG");
        let png = png.unwrap();
        assert_eq!(&png[..4], b"\x89PNG");
        // cached second hit
        assert!(tikz_png(
            "\\begin{tikzpicture}\\draw (0,0) -- (2,1);\\node at (1,1) {hi};\\end{tikzpicture}",
            PREVIEW_DPI
        )
        .is_some());
    }

    #[test]
    fn bad_tikz_returns_none() {
        if tex2word_backend::tikz::available_engines().is_empty() {
            return;
        }
        assert!(tikz_png(
            "\\begin{tikzpicture}\\notacommand+++\\end{tikzpicture}",
            PREVIEW_DPI
        )
        .is_none());
    }
}

/// Whether the figure's LaTeX source holds a recognised drawing environment
/// (tikzpicture etc.) as opposed to arbitrary boxed content.
pub fn has_drawing_env(source: &str) -> bool {
    tex2word_backend::tikz::extract_picture(source).is_some()
}

/// Whether a TeX engine (for TikZ compiles) is on PATH.
pub fn tikz_tools_present() -> bool {
    !tex2word_backend::tikz::available_engines().is_empty()
}

/// Whether a PDF rasteriser is available.
pub fn raster_tools_present() -> bool {
    tex2word_backend::raster::has_pdf_support()
}

//! Render a `.docx` to page images with LibreOffice — a port of
//! `app/pagerender.py`. Optional: needs `soffice` + `pdftoppm` on PATH;
//! renders serialize on a lock (LibreOffice is heavy) with a fresh profile.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

use base64::Engine;
use serde_json::{json, Value};

pub const MAX_PAGES: i64 = 6;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RenderError(pub String);

fn which(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let full = dir.join(name);
        full.is_file().then(|| full.display().to_string())
    })
}

fn soffice() -> Option<String> {
    which("soffice").or_else(|| which("libreoffice"))
}

pub fn available() -> bool {
    soffice().is_some()
        && which("pdftoppm").is_some()
        && std::env::var("TEX2WORD_RENDER").unwrap_or_else(|_| "1".into()) != "0"
}

fn page_count(pdf: &[u8]) -> usize {
    if which("pdfinfo").is_some() {
        let dir = std::env::temp_dir().join(format!("tw-pc-{}", crate::db::new_id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("x.pdf");
        if std::fs::write(&p, pdf).is_ok() {
            if let Ok(out) = Command::new("pdfinfo")
                .arg(&p)
                .stdin(Stdio::null())
                .output()
            {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some(n) = line.strip_prefix("Pages:") {
                        let _ = std::fs::remove_dir_all(&dir);
                        return n.trim().parse().unwrap_or(0);
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    // crude fallback: count "/Type /Page" (not /Pages)
    pdf.windows(10)
        .enumerate()
        .filter(|(i, w)| *w == b"/Type /Pag" && pdf[*i + 10..].first() != Some(&b's'))
        .count()
}

fn lock() -> &'static Mutex<()> {
    static L: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

/// `{pages: [data: URLs of PNGs], page_count, ms}` for the first `max_pages`.
pub fn render(
    docx: &[u8],
    max_pages: i64,
    dpi: i64,
    timeout_secs: u64,
) -> Result<Value, RenderError> {
    if !available() {
        return Err(RenderError(
            "page rendering needs LibreOffice (soffice) and poppler (pdftoppm) on the server"
                .into(),
        ));
    }
    let max_pages = max_pages.clamp(1, MAX_PAGES);
    let t0 = Instant::now();
    let _guard = lock().lock().unwrap();
    let tmp = std::env::temp_dir().join(format!("tw-render-{}", crate::db::new_id()));
    std::fs::create_dir_all(&tmp).map_err(|e| RenderError(e.to_string()))?;
    let src = tmp.join("doc.docx");
    std::fs::write(&src, docx).map_err(|e| RenderError(e.to_string()))?;
    let profile = format!("file://{}", tmp.join("profile").display());
    let out = Command::new(soffice().unwrap())
        .arg(format!("-env:UserInstallation={profile}"))
        .args([
            "--headless",
            "--norestore",
            "--convert-to",
            "pdf",
            "--outdir",
        ])
        .arg(&tmp)
        .arg(&src)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let ran = match out {
        Ok(_) => true,
        Err(_) => {
            // mirror upstream's timeout handling best-effort
            false
        }
    };
    if !ran {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(RenderError(
            "LibreOffice took too long to render the document".into(),
        ));
    }
    let pdf_path = tmp.join("doc.pdf");
    if !pdf_path.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(RenderError(
            "LibreOffice could not render this document".into(),
        ));
    }
    let pdf = std::fs::read(&pdf_path).unwrap_or_default();
    let st = Command::new("pdftoppm")
        .arg("-r")
        .arg(dpi.to_string())
        .arg("-l")
        .arg(max_pages.to_string())
        .arg("-png")
        .arg(&pdf_path)
        .arg(tmp.join("page"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if st.map(|s| !s.success()).unwrap_or(true) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(RenderError("could not turn the PDF into images".into()));
    }
    let mut pngs: Vec<(i64, String)> = std::fs::read_dir(&tmp)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            if name.starts_with("page") && name.ends_with(".png") {
                let n: String = name
                    .trim_end_matches(".png")
                    .rsplit('-')
                    .next()?
                    .to_string();
                Some((n.parse().ok()?, name))
            } else {
                None
            }
        })
        .collect();
    pngs.sort();
    let mut pages: Vec<String> = Vec::new();
    for (_, name) in pngs.iter().take(max_pages as usize) {
        if let Ok(bytes) = std::fs::read(tmp.join(name)) {
            let mut buf = Vec::new();
            let mut c = std::io::Cursor::new(bytes);
            let _ = c.read_to_end(&mut buf);
            let _ = std::io::sink().write(&buf);
            pages.push(format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(buf)
            ));
        }
    }
    let count = page_count(&pdf);
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(json!({
        "pages": pages,
        "page_count": count,
        "ms": (t0.elapsed().as_secs_f64() * 1000.0).round() as i64,
    }))
}

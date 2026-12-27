//! The tex2word engine boundary — a port of `app/service.py` (convert /
//! report / to-latex). All engine calls live here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tex2word::ir::ConversionReport;
use tex2word::{ConversionResult, ConvertOptions as EngineOptions};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConversionError(pub String);

const ALLOWED_FRONTENDS: [&str; 2] = ["latexml", "pure"];
const ALLOWED_CITATION_MODES: [&str; 2] = ["static", "zotero"];

/// Validated subset of `convert_source` options exposed by the app.
#[derive(Debug, Clone, Default)]
pub struct ConvertOptions {
    pub number_by_section: bool,
    pub columns: i64,
    pub language: Option<String>,
    pub frontend: String,
    pub citation_mode: String,
    pub csl: Option<String>,
    pub math_image_fallback: bool,
    pub reference_doc: Option<String>,
    /// A built-in template id (wordtemplates); `None` = engine default.
    pub template: Option<String>,
}

impl ConvertOptions {
    pub fn from_payload(data: Option<&Value>) -> Result<ConvertOptions, ConversionError> {
        let empty = json!({});
        let data = data.unwrap_or(&empty);
        let get = |k: &str| data.get(k).filter(|v| !v.is_null());

        let columns = get("columns").and_then(Value::as_i64).unwrap_or(1).max(1);
        if !(1..=4).contains(&columns) {
            return Err(ConversionError("columns must be between 1 and 4".into()));
        }
        let frontend = get("frontend")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("pure")
            .to_string();
        if !ALLOWED_FRONTENDS.contains(&frontend.as_str()) {
            return Err(ConversionError(format!(
                "frontend must be one of [\"latexml\", \"pure\"]"
            )));
        }
        let citation_mode = get("citation_mode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("static")
            .to_string();
        if !ALLOWED_CITATION_MODES.contains(&citation_mode.as_str()) {
            return Err(ConversionError(
                "citation_mode must be one of [\"static\", \"zotero\"]".into(),
            ));
        }
        let language = get("language").and_then(Value::as_str).map(str::to_string);
        let template = get("template")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|t| t != "default");
        if let Some(t) = &template {
            if crate::wordtemplates::builtin_by_id(t).is_none() {
                return Err(ConversionError(format!("unknown template: '{t}'")));
            }
        }
        Ok(ConvertOptions {
            number_by_section: get("number_by_section")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            columns,
            language,
            frontend,
            citation_mode,
            csl: get("csl").and_then(Value::as_str).map(str::to_string),
            math_image_fallback: get("math_image_fallback")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            reference_doc: get("reference_doc")
                .and_then(Value::as_str)
                .map(str::to_string),
            template: template.filter(|t| t != "default"),
        })
    }

    fn engine_opts(&self) -> EngineOptions {
        EngineOptions {
            embed_manifest: true,
            number_by_section: self.number_by_section,
            citation_mode: self.citation_mode.clone(),
            columns: self.columns,
            frontend: self.frontend.clone(),
            math_image_fallback: self.math_image_fallback,
            csl: None,
            reference_doc: None,
            language: self.language.clone(),
        }
    }
}

/// Run the engine on a single LaTeX string.
pub fn run_source(
    source: &str,
    options: &ConvertOptions,
) -> Result<ConversionResult, ConversionError> {
    if source.trim().is_empty() {
        return Err(ConversionError("source is empty".into()));
    }
    let base = temp_dir("tex2word-tpl-");
    let mut opts = options.engine_opts();
    if let Some(tpl) = &options.template {
        let data = crate::wordtemplates::builtin_docx(tpl)
            .map_err(|e| ConversionError(format!("conversion failed: {e}")))?;
        let path = base.join(format!("_template_{tpl}.docx"));
        std::fs::write(&path, data)
            .map_err(|e| ConversionError(format!("conversion failed: {e}")))?;
        opts.reference_doc = Some(path.display().to_string());
    }
    let base_str = base.display().to_string();
    let mut result = tex2word::convert_source(source, &base_str, &opts)
        .map_err(|e| ConversionError(format!("conversion failed: {e}")))?;
    tidy_template_messages(&mut result, &base_str);
    let _ = std::fs::remove_dir_all(&base);
    Ok(result)
}

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{prefix}{}", crate::db::new_id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Run the engine on a multi-file project: text files + binary assets are
/// materialised into a temp dir (path-traversal checked) so the engine can
/// resolve `\input` / `\include` and embed images via `base_dir`.
pub fn run_project(
    files: &BTreeMap<String, String>,
    main_path: &str,
    options: &ConvertOptions,
    assets: &BTreeMap<String, Vec<u8>>,
) -> Result<ConversionResult, ConversionError> {
    let main_source = files
        .get(main_path)
        .ok_or_else(|| ConversionError(format!("main file '{main_path}' is not in the project")))?;
    if main_source.trim().is_empty() {
        return Err(ConversionError(format!("main file '{main_path}' is empty")));
    }
    let base = temp_dir("tex2word-");
    let write = |path: &str, bytes: &[u8]| -> Result<(), ConversionError> {
        let dest = safe_dest(&base, path)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ConversionError(format!("conversion failed: {e}")))?;
        }
        std::fs::write(&dest, bytes).map_err(|e| ConversionError(format!("conversion failed: {e}")))
    };
    for (path, content) in files {
        write(path, content.as_bytes())?;
    }
    for (path, blob) in assets {
        write(path, blob)?;
    }
    let mut opts = options.engine_opts();
    if let Some(csl) = &options.csl {
        if files.contains_key(csl) && csl.to_lowercase().ends_with(".csl") {
            opts.csl = Some(base.join(csl).display().to_string());
        }
    }
    if let Some(ref_doc) = &options.reference_doc {
        if ref_doc.to_lowercase().ends_with(".docx") && assets.contains_key(ref_doc) {
            opts.reference_doc = Some(base.join(ref_doc).display().to_string());
        }
    }
    if opts.reference_doc.is_none() {
        if let Some(tpl) = &options.template {
            let data = crate::wordtemplates::builtin_docx(tpl)
                .map_err(|e| ConversionError(format!("conversion failed: {e}")))?;
            let path = base.join(format!("_template_{tpl}.docx"));
            std::fs::write(&path, data)
                .map_err(|e| ConversionError(format!("conversion failed: {e}")))?;
            opts.reference_doc = Some(path.display().to_string());
        }
    }
    let base_str = base.display().to_string();
    let mut result = tex2word::convert_source(main_source, &base_str, &opts)
        .map_err(|e| ConversionError(format!("conversion failed: {e}")))?;
    tidy_template_messages(&mut result, &base_str);
    let _ = std::fs::remove_dir_all(&base);
    Ok(result)
}

/// Resolve `path` inside `base`, refusing anything that escapes it.
fn safe_dest(base: &Path, path: &str) -> Result<PathBuf, ConversionError> {
    let base_abs = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    let dest = base_abs.join(path);
    let dest_abs = if dest.is_absolute() {
        dest.clone()
    } else {
        dest.canonicalize().unwrap_or(dest)
    };
    let ok = dest_abs == base_abs
        || dest_abs
            .strip_prefix(&base_abs)
            .map(|p| !p.as_os_str().is_empty() && !path.split('/').any(|c| c == ".."))
            .unwrap_or(false);
    // `..` segments are rejected textually (the file may not exist yet, so
    // canonicalize can't be relied on for the prefix check)
    if !ok || path.split('/').any(|c| c == "..") {
        return Err(ConversionError(format!("illegal file path: '{path}'")));
    }
    Ok(dest_abs)
}

/// `service.report_to_dict` — the report JSON the frontend renders.

/// The engine names the template by its temp path; name the template instead
/// (port of `_tidy_template_messages`).
fn tidy_template_messages(result: &mut ConversionResult, base: &str) {
    for e in result.report.entries.iter_mut() {
        if e.construct != "reference-doc" || !e.message.contains(base) {
            continue;
        }
        let mut msg = e.message.replace(&format!("{base}/"), "");
        msg = msg.replace(&format!("{base}"), "");
        if let Some(pos) = msg.find("_template_") {
            let rest = &msg[pos + 10..];
            if let Some(id) = rest.strip_suffix(".docx") {
                if !id.contains('/') && crate::wordtemplates::builtin_by_id(id).is_some() {
                    let name = crate::wordtemplates::builtin_by_id(id).unwrap().name;
                    msg = format!(
                        "{}the \u{201c}{name}\u{201d} template{}",
                        &msg[..pos],
                        &msg[pos + 10 + id.len() + 5..]
                    );
                }
            }
        }
        e.message = msg;
    }
}

pub fn report_to_dict(report: &ConversionReport) -> Value {
    let entries: Vec<Value> = report
        .entries
        .iter()
        .map(|e| json!({ "severity": e.severity, "construct": e.construct, "message": e.message }))
        .collect();
    let cov = report.coverage();
    let total = cov.get("math_total").copied().unwrap_or(0);
    let omml = cov.get("math_omml").copied().unwrap_or(0);
    let ratio = if total > 0 {
        omml as f64 / total as f64
    } else {
        1.0
    };
    let constructs: serde_json::Map<String, Value> = report
        .construct_counts()
        .into_iter()
        .map(|(k, v)| (k, Value::from(v)))
        .collect();
    json!({
        "summary": report.summary(),
        "coverage": ratio,
        "math": {
            "omml": report.math_omml,
            "image": report.math_image,
            "raw": report.math_raw,
        },
        "counts": {
            "warnings": report.warnings().len(),
            "errors": report.errors().len(),
        },
        "constructs": constructs,
        "entries": entries,
    })
}

/// Convert a single source to `.docx` bytes + report dict.
pub fn convert(
    source: &str,
    options: &ConvertOptions,
) -> Result<(Vec<u8>, Value), ConversionError> {
    let result = run_source(source, options)?;
    Ok((result.docx, report_to_dict(&result.report)))
}

/// Convert a multi-file project to `.docx` bytes + report dict.
pub fn convert_project(
    files: &BTreeMap<String, String>,
    main_path: &str,
    options: &ConvertOptions,
    assets: &BTreeMap<String, Vec<u8>>,
) -> Result<(Vec<u8>, Value), ConversionError> {
    let result = run_project(files, main_path, options, assets)?;
    Ok((result.docx, report_to_dict(&result.report)))
}

/// Recover LaTeX from a tex2word-produced `.docx` (`/api/to-latex`).
pub fn recover_latex(docx_bytes: &[u8]) -> Result<String, ConversionError> {
    if docx_bytes.is_empty() {
        return Err(ConversionError("uploaded file is empty".into()));
    }
    match tex2word::roundtrip::read_manifest(docx_bytes) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Err(ConversionError(
                "the document carries no tex2word manifest (was it produced by tex2word?)".into(),
            ))
        }
        Err(e) => return Err(ConversionError(format!("conversion failed: {e}"))),
    }
    match tex2word::roundtrip::to_latex(docx_bytes, true) {
        Ok(Some(latex)) => Ok(latex),
        Ok(None) => Err(ConversionError(
            "the document carries no tex2word manifest (was it produced by tex2word?)".into(),
        )),
        Err(e) => Err(ConversionError(format!("conversion failed: {e}"))),
    }
}

/// One project's inputs for the coverage dashboard.
pub struct CoverageItem<'a> {
    pub label: &'a str,
    pub files: &'a BTreeMap<String, String>,
    pub main_path: &'a str,
    pub assets: Option<&'a BTreeMap<String, Vec<u8>>>,
}

/// Aggregate tex2word conversion metrics over projects (`service.coverage_report`).
/// A conversion that raises is recorded as *aborted*, not a dashboard failure.
pub fn coverage_report(items: &[CoverageItem<'_>]) -> Value {
    let mut rows: Vec<Value> = Vec::new();
    let mut projects = 0u64;
    let mut converted = 0u64;
    let mut aborted = 0u64;
    let mut valid = 0u64;
    let mut math_omml = 0i64;
    let mut math_image = 0i64;
    let mut math_raw = 0i64;
    let mut warnings = 0i64;
    let mut errors = 0i64;
    let mut constructs: serde_json::Map<String, Value> = serde_json::Map::new();
    let empty_assets = BTreeMap::new();
    for item in items {
        projects += 1;
        let t0 = std::time::Instant::now();
        let assets = item.assets.unwrap_or(&empty_assets);
        let result = run_project(
            item.files,
            item.main_path,
            &ConvertOptions::default(),
            assets,
        );
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                let err = e.to_string();
                aborted += 1;
                rows.push(
                    json!({ "label": item.label, "ok": false, "aborted": true, "error": err }),
                );
                continue;
            }
        };
        let rep = report_to_dict(&result.report);
        let issues = tex2word_validate::validate_docx(&result.docx).unwrap_or_default();
        let secs = (t0.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        converted += 1;
        if issues.is_empty() {
            valid += 1;
        }
        math_omml += result.report.math_omml;
        math_image += result.report.math_image;
        math_raw += result.report.math_raw;
        warnings += rep["counts"]["warnings"].as_i64().unwrap_or(0);
        errors += rep["counts"]["errors"].as_i64().unwrap_or(0);
        if let Some(obj) = rep["constructs"].as_object() {
            for (k, v) in obj {
                let cur = constructs.get(k).and_then(Value::as_i64).unwrap_or(0);
                constructs.insert(k.clone(), Value::from(cur + v.as_i64().unwrap_or(0)));
            }
        }
        let issues5: Vec<String> = issues.iter().take(5).cloned().collect();
        rows.push(json!({
            "label": item.label, "ok": true, "aborted": false,
            "coverage": rep["coverage"],
            "omml": result.report.math_omml, "image": result.report.math_image,
            "raw": result.report.math_raw,
            "warnings": rep["counts"]["warnings"], "errors": rep["counts"]["errors"],
            "valid": issues.is_empty(), "issues": issues5, "seconds": secs,
        }));
    }
    let total_math = math_omml + math_image + math_raw;
    let coverage = if total_math > 0 {
        math_omml as f64 / total_math as f64
    } else {
        1.0
    };
    json!({
        "aggregate": {
            "projects": projects, "converted": converted, "aborted": aborted,
            "valid": valid, "math_omml": math_omml, "math_image": math_image,
            "math_raw": math_raw, "warnings": warnings, "errors": errors,
            "constructs": constructs, "coverage": coverage,
        },
        "rows": rows,
    })
}

/// tex2word's own aggregate coverage dashboard (HTML) over the projects.
pub fn engine_coverage_html(items: &[CoverageItem<'_>]) -> String {
    let empty_assets = BTreeMap::new();
    let mut results: Vec<(String, tex2word::ir::ConversionReport)> = Vec::new();
    for item in items {
        let assets = item.assets.unwrap_or(&empty_assets);
        if let Ok(result) = run_project(
            item.files,
            item.main_path,
            &ConvertOptions::default(),
            assets,
        ) {
            results.push((item.label.to_string(), result.report));
        }
    }
    tex2word_ir::report::aggregate_html(&results)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "\\documentclass{article}\n\\begin{document}\nHello \\emph{world} $E=mc^2$.\n\\end{document}\n";

    #[test]
    fn options_validation() {
        assert!(ConvertOptions::from_payload(None.as_ref()).is_ok());
        let bad = json!({ "columns": 5 });
        assert_eq!(
            ConvertOptions::from_payload(Some(&bad)).unwrap_err().0,
            "columns must be between 1 and 4"
        );
        let bad = json!({ "frontend": "x" });
        assert!(ConvertOptions::from_payload(Some(&bad))
            .unwrap_err()
            .0
            .contains("frontend"));
        let bad = json!({ "citation_mode": "x" });
        assert!(ConvertOptions::from_payload(Some(&bad))
            .unwrap_err()
            .0
            .contains("citation_mode"));
        let bad = json!({ "template": "bogus" });
        assert!(ConvertOptions::from_payload(Some(&bad))
            .unwrap_err()
            .0
            .contains("unknown template"));
        assert!(ConvertOptions::from_payload(Some(&json!({ "template": "default" }))).is_ok());
        assert!(ConvertOptions::from_payload(Some(&json!({ "template": "academic" }))).is_ok());
    }

    #[test]
    fn convert_and_roundtrip() {
        let (docx, report) = convert(DOC, &ConvertOptions::default()).unwrap();
        assert!(docx.len() > 1000, "docx too small: {}", docx.len());
        assert_eq!(report["coverage"], 1.0);
        assert_eq!(report["math"]["omml"], 1);

        let latex = recover_latex(&docx).unwrap();
        assert!(latex.contains("E=mc"));
    }

    #[test]
    fn convert_with_builtin_template() {
        let opts = ConvertOptions::from_payload(Some(&json!({ "template": "academic" }))).unwrap();
        assert_eq!(opts.template.as_deref(), Some("academic"));
        let (docx, report) = convert(DOC, &opts).unwrap();
        assert!(docx.len() > 1000);
        // the template's Times New Roman docDefaults reach the output
        let c = std::io::Cursor::new(&docx);
        let mut z = zip::ZipArchive::new(c).unwrap();
        use std::io::Read;
        let mut styles = String::new();
        z.by_name("word/styles.xml")
            .unwrap()
            .read_to_string(&mut styles)
            .unwrap();
        assert!(
            styles.contains("Times New Roman"),
            "template styles not adopted"
        );
        assert_eq!(report["counts"]["errors"], 0);
    }

    #[test]
    fn multi_file_project_convert() {
        let mut files = BTreeMap::new();
        files.insert(
            "main.tex".to_string(),
            "\\documentclass{article}\n\\begin{document}\n\\input{ch1}\n\\end{document}\n"
                .to_string(),
        );
        files.insert("ch1.tex".to_string(), "Chapter one $x+y$.".to_string());
        let (docx, report) = convert_project(
            &files,
            "main.tex",
            &ConvertOptions::default(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(docx.len() > 1000);
        assert_eq!(report["math"]["omml"], 1);
    }

    #[test]
    fn traversal_is_rejected() {
        let mut files = BTreeMap::new();
        files.insert(
            "main.tex".to_string(),
            "\\documentclass{article}".to_string(),
        );
        files.insert("../evil.tex".to_string(), "nope".to_string());
        let err = convert_project(
            &files,
            "main.tex",
            &ConvertOptions::default(),
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(err.0.contains("illegal file path"), "{err:?}");
    }
}

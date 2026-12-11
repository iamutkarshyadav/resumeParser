use std::path::{Path, PathBuf};

use crate::error::{ParserError, Result};
use crate::extractors::ocr::OcrEngineWrapper;
use crate::extractors::semantic::map_raw_to_parsed_resume;
use crate::llm::{LlmConfig, LlmRefiner};
use crate::parsers::{detect_input_format, docx, image, pdf};
use crate::schemas::{InputFormat, ResumeParseOutput};

#[derive(Debug, Clone, Default)]
pub struct ParseOptions {
    pub output_dir: Option<PathBuf>,
    pub include_base64: bool,
    pub use_llm: bool,
}

pub async fn parse_file(path: &Path, opts: &ParseOptions) -> Result<ResumeParseOutput> {
    let bytes = tokio::fs::read(path).await?;
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string());
    parse_bytes(&bytes, filename.as_deref(), opts).await
}

pub async fn parse_bytes(
    bytes: &[u8],
    filename: Option<&str>,
    opts: &ParseOptions,
) -> Result<ResumeParseOutput> {
    let format = detect_input_format(filename, bytes).ok_or_else(|| {
        ParserError::UnsupportedFormat(
            filename
                .unwrap_or("unknown binary payload")
                .to_string(),
        )
    })?;

    if let Some(dir) = &opts.output_dir {
        tokio::fs::create_dir_all(dir).await?;
    }

    let owned_bytes = bytes.to_vec();
    let owned_name = filename.map(|s| s.to_string());
    let out_dir = opts.output_dir.clone();
    let include_base64 = opts.include_base64;

    let raw_document = tokio::task::spawn_blocking(move || -> Result<_> {
        let ocr_engine = OcrEngineWrapper::discover();
        match format {
            InputFormat::Pdf => pdf::parse_pdf_bytes(
                &owned_bytes,
                owned_name.as_deref(),
                out_dir.as_deref(),
                include_base64,
                &ocr_engine,
            ),
            InputFormat::Image => image::parse_image_bytes(
                &owned_bytes,
                owned_name.as_deref(),
                out_dir.as_deref(),
                include_base64,
                &ocr_engine,
            ),
            InputFormat::Docx => docx::parse_docx_bytes(
                &owned_bytes,
                owned_name.as_deref(),
                out_dir.as_deref(),
                include_base64,
                &ocr_engine,
            ),
        }
    })
    .await
    .map_err(|e| ParserError::Io(std::io::Error::other(format!("Blocking task panicked: {e}"))))??;

    let mut parsed_resume = map_raw_to_parsed_resume(&raw_document);

    if opts.use_llm {
        let cfg = LlmConfig::from_env();
        if cfg.enabled {
            match LlmRefiner::new(cfg) {
                Ok(refiner) => match refiner.refine(&raw_document, &parsed_resume).await {
                    Ok(refined) => parsed_resume = refined,
                    Err(e) => tracing::warn!("LLM refinement skipped due to error: {e}"),
                },
                Err(e) => tracing::warn!("LLM client init failed: {e}"),
            }
        }
    }

    let output = ResumeParseOutput {
        raw_document,
        parsed_resume,
    };

    if let Some(dir) = &opts.output_dir {
        let json_path = dir.join("parsed_resume.json");
        let json_str = serde_json::to_string_pretty(&output)?;
        tokio::fs::write(&json_path, json_str).await?;
    }

    Ok(output)
}

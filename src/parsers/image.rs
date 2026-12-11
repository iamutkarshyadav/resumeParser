use std::path::Path;

use crate::error::{ParserError, Result};
use crate::extractors::images::{finalize_encoded_image_bytes, ImageSaveOptions};
use crate::extractors::layout::{reconstruct_page_layout, LayoutPageInput};
use crate::extractors::links::dedupe_links;
use crate::extractors::ocr::OcrEngineWrapper;
use crate::extractors::tables::detect_borderless_tables;
use crate::schemas::{
    BlockType, DocumentMetadata, InputFormat, RawBlock, RawDocument, RawPage, TextSpan,
};

pub fn parse_image_bytes(
    bytes: &[u8],
    filename: Option<&str>,
    output_dir: Option<&Path>,
    include_base64: bool,
    ocr_engine: &OcrEngineWrapper,
) -> Result<RawDocument> {
    let format = image::guess_format(bytes)
        .map(|f| format!("{f:?}").to_ascii_lowercase())
        .unwrap_or_else(|_| "png".to_string());

    let decoded = image::load_from_memory(bytes)
        .map_err(|e| ParserError::Image(format!("Failed to decode image resume: {e}")))?;

    let width = decoded.width() as f32;
    let height = decoded.height() as f32;

    let opts = ImageSaveOptions {
        output_dir,
        include_base64,
        run_ocr: true,
    };

    let extracted_img = finalize_encoded_image_bytes(
        "p1_img1".to_string(),
        1,
        [0.0, 0.0, width, height],
        decoded.width(),
        decoded.height(),
        &format,
        bytes,
        Some(&decoded),
        filename.map(|s| s.to_string()),
        Some(ocr_engine),
        &opts,
    )?;

    let mut spans = Vec::new();
    if !extracted_img.ocr_blocks.is_empty() {
        for w in &extracted_img.ocr_blocks {
            spans.push(TextSpan {
                text: w.text.clone(),
                bbox: w.bbox,
                font: None,
                link_url: None,
            });
        }
    } else if let Some(txt) = &extracted_img.ocr_text {
        let lines: Vec<&str> = txt.lines().collect();
        let line_h = (height / (lines.len().max(1) as f32)).clamp(12.0, 28.0);
        for (idx, line) in lines.into_iter().enumerate() {
            if !line.trim().is_empty() {
                let y0 = idx as f32 * line_h;
                spans.push(TextSpan {
                    text: line.to_string(),
                    bbox: [10.0, y0, (width - 10.0).max(20.0), y0 + line_h * 0.85],
                    font: None,
                    link_url: None,
                });
            }
        }
    }

    let tables = detect_borderless_tables(1, &spans, &[], 0);
    let mut layout_out = reconstruct_page_layout(
        LayoutPageInput {
            page_number: 1,
            width,
            height,
            spans,
            tables: tables.clone(),
            images: vec![extracted_img.clone()],
            explicit_links: Vec::new(),
        },
        0,
    );

    // Ensure the source image itself is always preserved even if OCR yielded empty text
    if layout_out.blocks.is_empty() {
        layout_out.blocks.push(RawBlock {
            id: "p1_img1".to_string(),
            block_type: BlockType::Image,
            text: extracted_img.ocr_text.clone().unwrap_or_default(),
            bbox: [0.0, 0.0, width, height],
            page_number: 1,
            reading_order: 0,
            column_index: None,
            heading_level: None,
            list_level: None,
            list_marker: None,
            font: None,
            spans: Vec::new(),
            table: None,
            image: Some(extracted_img.clone()),
            links: Vec::new(),
            children: Vec::new(),
        });
    }

    let verbatim_full_text = collect_verbatim_text(&layout_out.blocks);
    let all_links = dedupe_links(layout_out.all_page_links.clone());

    let page = RawPage {
        page_number: 1,
        width,
        height,
        unit: "px".to_string(),
        is_scanned: true,
        column_count: layout_out.column_count,
        blocks: layout_out.blocks,
        tables: tables.clone(),
        images: vec![extracted_img.clone()],
        links: all_links.clone(),
    };

    let mut metadata = DocumentMetadata::default();
    metadata.extra.insert(
        "ocr_backend".to_string(),
        ocr_engine.active_backend_name().to_string(),
    );

    Ok(RawDocument {
        document_id: uuid::Uuid::new_v4().to_string(),
        source_filename: filename.map(|s| s.to_string()),
        input_format: InputFormat::Image,
        parser_backend: format!("image-ocr({})", ocr_engine.active_backend_name()),
        page_count: 1,
        metadata,
        pages: vec![page],
        all_links,
        all_images: vec![extracted_img],
        all_tables: tables,
        verbatim_full_text,
    })
}

pub fn collect_verbatim_text(blocks: &[RawBlock]) -> String {
    let mut parts = Vec::new();
    fn walk(b: &RawBlock, out: &mut Vec<String>) {
        if !b.text.is_empty() && b.block_type != BlockType::Table {
            out.push(b.text.clone());
        } else if b.block_type == BlockType::Table && !b.text.is_empty() {
            out.push(b.text.clone());
        }
        for c in &b.children {
            walk(c, out);
        }
    }
    for b in blocks {
        walk(b, &mut parts);
    }
    parts.join("\n")
}

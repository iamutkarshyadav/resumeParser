use lopdf::{Document, Object, content::Content};
use pdfium_render::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::{ParserError, Result};
use crate::extractors::images::{
    finalize_encoded_image_bytes, finalize_extracted_image, ImageSaveOptions,
};
use crate::extractors::layout::{reconstruct_page_layout, LayoutPageInput};
use crate::extractors::links::{classify_link, dedupe_links};
use crate::extractors::ocr::OcrEngineWrapper;
use crate::extractors::tables::{
    build_table_from_grid, detect_borderless_tables, detect_vector_table_grids, LineSegment,
};
use crate::parsers::image::collect_verbatim_text;
use crate::schemas::{
    DocumentMetadata, ExtractedImage, ExtractedLink, ExtractedTable, FontMetadata, InputFormat,
    RawDocument, RawPage, TextSpan,
};

pub fn parse_pdf_bytes(
    bytes: &[u8],
    filename: Option<&str>,
    output_dir: Option<&Path>,
    include_base64: bool,
    ocr_engine: &OcrEngineWrapper,
) -> Result<RawDocument> {
    if let Some(pdfium) = try_bind_pdfium() {
        tracing::info!("Using PDFium primary backend for PDF extraction");
        return parse_with_pdfium(
            &pdfium,
            bytes,
            filename,
            output_dir,
            include_base64,
            ocr_engine,
        );
    }

    tracing::info!("PDFium library not found; using pure-Rust lopdf layout backend");
    parse_with_lopdf(bytes, filename, output_dir, include_base64, ocr_engine)
}

pub fn try_bind_pdfium() -> Option<Pdfium> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(env_path) = std::env::var("PDFIUM_PATH") {
        if !env_path.trim().is_empty() {
            candidates.push(PathBuf::from(env_path));
        }
    }
    let lib_name = if cfg!(windows) {
        "pdfium.dll"
    } else if cfg!(target_os = "macos") {
        "libpdfium.dylib"
    } else {
        "libpdfium.so"
    };
    candidates.push(PathBuf::from(lib_name));
    candidates.push(PathBuf::from("lib").join(lib_name));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(lib_name));
        }
    }

    for cand in candidates {
        let path_to_try = if cand.is_dir() {
            Pdfium::pdfium_platform_library_name_at_path(&cand)
        } else {
            cand.clone()
        };
        if path_to_try.is_file() {
            if let Ok(bindings) = Pdfium::bind_to_library(&path_to_try) {
                return Some(Pdfium::new(bindings));
            }
        }
    }

    Pdfium::bind_to_system_library().ok().map(Pdfium::new)
}

fn parse_with_pdfium(
    pdfium: &Pdfium,
    bytes: &[u8],
    filename: Option<&str>,
    output_dir: Option<&Path>,
    include_base64: bool,
    ocr_engine: &OcrEngineWrapper,
) -> Result<RawDocument> {
    let document = pdfium
        .load_pdf_from_byte_slice(bytes, None)
        .map_err(|e| ParserError::Pdf(format!("PDFium failed to load PDF: {e}")))?;

    let meta_tags = document.metadata();
    let mut metadata = DocumentMetadata::default();
    let get_meta = |t: PdfDocumentMetadataTagType| -> Option<String> {
        meta_tags
            .get(t)
            .map(|tag| tag.value().trim().to_string())
            .filter(|s| !s.is_empty())
    };
    metadata.title = get_meta(PdfDocumentMetadataTagType::Title);
    metadata.author = get_meta(PdfDocumentMetadataTagType::Author);
    metadata.subject = get_meta(PdfDocumentMetadataTagType::Subject);
    metadata.creator = get_meta(PdfDocumentMetadataTagType::Creator);
    metadata.producer = get_meta(PdfDocumentMetadataTagType::Producer);
    metadata.keywords = get_meta(PdfDocumentMetadataTagType::Keywords);
    metadata.creation_date = get_meta(PdfDocumentMetadataTagType::CreationDate);
    metadata.modified_date = get_meta(PdfDocumentMetadataTagType::ModificationDate);

    let page_count = document.pages().len() as usize;
    let mut raw_pages = Vec::with_capacity(page_count);
    let mut all_links = Vec::new();
    let mut all_images = Vec::new();
    let mut all_tables = Vec::new();
    let mut reading_order = 0usize;

    for (p_idx, page) in document.pages().iter().enumerate() {
        let page_num = p_idx + 1;
        let width = page.width().value;
        let height = page.height().value;

        let pdf_y_to_top_left = |bottom: f32, top: f32| -> (f32, f32) {
            let y0 = (height - top).clamp(0.0, height);
            let y1 = (height - bottom).clamp(0.0, height);
            if y0 <= y1 { (y0, y1) } else { (y1, y0) }
        };

        // 1. Extract clickable links from page.links()
        let mut explicit_links = Vec::new();
        for link in page.links().iter() {
            if let Some(action) = link.action() {
                if let Some(uri_action) = action.as_uri_action() {
                    if let Ok(url) = uri_action.uri() {
                        if let Ok(rect) = link.rect() {
                            let (y0, y1) = pdf_y_to_top_left(rect.bottom().value, rect.top().value);
                            explicit_links.push(ExtractedLink {
                                anchor_text: String::new(),
                                link_type: classify_link(&url),
                                url,
                                page_number: page_num,
                                bbox: [rect.left().value, y0, rect.right().value, y1],
                            });
                        }
                    }
                }
            }
        }

        // 2. Extract page objects (text spans, vector paths for tables, embedded images)
        let mut spans: Vec<TextSpan> = Vec::new();
        let mut line_segments: Vec<LineSegment> = Vec::new();
        let mut page_images: Vec<ExtractedImage> = Vec::new();
        let mut img_seq = 0usize;

        for obj in page.objects().iter() {
            match obj {
                PdfPageObject::Text(text_obj) => {
                    let txt = text_obj.text();
                    if txt.is_empty() {
                        continue;
                    }
                    if let Ok(bounds) = text_obj.bounds() {
                        let (y0, y1) = pdf_y_to_top_left(bounds.bottom().value, bounds.top().value);
                        let bbox = [bounds.left().value, y0, bounds.right().value, y1];
                        let font = text_obj.font();
                        let fname = font.name();
                        let lower_name = fname.to_ascii_lowercase();
                        let weight = font.weight().ok().map(|w| match w {
                            PdfFontWeight::Weight100 => 100,
                            PdfFontWeight::Weight200 => 200,
                            PdfFontWeight::Weight300 => 300,
                            PdfFontWeight::Weight400Normal => 400,
                            PdfFontWeight::Weight500 => 500,
                            PdfFontWeight::Weight600 => 600,
                            PdfFontWeight::Weight700Bold => 700,
                            PdfFontWeight::Weight800 => 800,
                            PdfFontWeight::Weight900 => 900,
                            PdfFontWeight::Custom(v) => v as u16,
                        });
                        let is_bold = font.is_bold_reenforced()
                            || weight.map(|w| w >= 600).unwrap_or(false)
                            || lower_name.contains("bold")
                            || lower_name.contains("black")
                            || lower_name.contains("heavy");
                        let is_italic = font.is_italic()
                            || lower_name.contains("italic")
                            || lower_name.contains("oblique");
                        let color_hex = text_obj
                            .fill_color()
                            .ok()
                            .map(|c| format!("#{:02X}{:02X}{:02X}", c.red(), c.green(), c.blue()));

                        let link_url = explicit_links
                            .iter()
                            .find(|l| rects_overlap(bbox, l.bbox))
                            .map(|l| l.url.clone());

                        spans.push(TextSpan {
                            text: txt,
                            bbox,
                            font: Some(FontMetadata {
                                family: if fname.is_empty() { None } else { Some(fname) },
                                size_pt: Some(text_obj.scaled_font_size().value),
                                weight,
                                is_bold,
                                is_italic,
                                is_underline: false,
                                is_monospace: font.is_fixed_pitch(),
                                color_hex,
                            }),
                            link_url,
                        });
                    }
                }
                PdfPageObject::Path(path_obj) => {
                    if let Ok(bounds) = path_obj.bounds() {
                        let (y0, y1) = pdf_y_to_top_left(bounds.bottom().value, bounds.top().value);
                        let x0 = bounds.left().value;
                        let x1 = bounds.right().value;
                        let w = (x1 - x0).abs();
                        let h = (y1 - y0).abs();
                        // Single horizontal or vertical line
                        if h <= 2.5 && w >= 20.0 {
                            line_segments.push(LineSegment { x0, y0, x1, y1 });
                        } else if w <= 2.5 && h >= 12.0 {
                            line_segments.push(LineSegment { x0, y0, x1, y1 });
                        } else if w >= 20.0 && h >= 12.0 {
                            // Rectangle border -> add 4 edges
                            line_segments.push(LineSegment { x0, y0, x1, y1: y0 });
                            line_segments.push(LineSegment { x0, y0: y1, x1, y1 });
                            line_segments.push(LineSegment { x0, y0, x1: x0, y1 });
                            line_segments.push(LineSegment { x0: x1, y0, x1, y1 });
                        }
                    }
                }
                PdfPageObject::Image(img_obj) => {
                    if let Ok(bounds) = img_obj.bounds() {
                        let (y0, y1) = pdf_y_to_top_left(bounds.bottom().value, bounds.top().value);
                        let bbox = [bounds.left().value, y0, bounds.right().value, y1];
                        if let Ok(dyn_img) = img_obj
                            .get_processed_image(&document)
                            .or_else(|_| img_obj.get_raw_image())
                        {
                            img_seq += 1;
                            let id = format!("p{page_num}_img{img_seq}");
                            let opts = ImageSaveOptions {
                                output_dir,
                                include_base64,
                                run_ocr: true,
                            };
                            if let Ok(extracted) = finalize_extracted_image(
                                id,
                                page_num,
                                bbox,
                                &dyn_img,
                                None,
                                Some(ocr_engine),
                                &opts,
                            ) {
                                page_images.push(extracted);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Check if page is scanned (little or no selectable text)
        let char_count: usize = spans.iter().map(|s| s.text.trim().len()).sum();
        let mut is_scanned = false;

        if char_count < 15 && ocr_engine.has_backend() {
            is_scanned = true;
            // Render whole page at 1600px width for crisp OCR
            let cfg = PdfRenderConfig::new().set_target_width(1600);
            if let Ok(bitmap) = page.render_with_config(&cfg) {
                if let Ok(dyn_img) = bitmap.as_image() {
                    let scale_x = width / dyn_img.width().max(1) as f32;
                    let scale_y = height / dyn_img.height().max(1) as f32;
                    if let Ok(ocr_res) = ocr_engine.recognize_image(&dyn_img) {
                        for w in ocr_res.words {
                            spans.push(TextSpan {
                                text: w.text,
                                bbox: [
                                    w.bbox[0] * scale_x,
                                    w.bbox[1] * scale_y,
                                    w.bbox[2] * scale_x,
                                    w.bbox[3] * scale_y,
                                ],
                                font: None,
                                link_url: None,
                            });
                        }
                    }
                }
            }
        } else if char_count < 15 && !page_images.is_empty() {
            is_scanned = true;
        }

        // Match anchor text onto explicit_links
        for link in &mut explicit_links {
            if link.anchor_text.is_empty() {
                let overlapping: Vec<&str> = spans
                    .iter()
                    .filter(|s| rects_overlap(s.bbox, link.bbox))
                    .map(|s| s.text.trim())
                    .filter(|t| !t.is_empty())
                    .collect();
                if !overlapping.is_empty() {
                    link.anchor_text = overlapping.join(" ");
                }
            }
        }

        // Detect bordered + borderless tables
        let mut page_tables: Vec<ExtractedTable> = Vec::new();
        let grids = detect_vector_table_grids(&line_segments);
        for (idx, g) in grids.iter().enumerate() {
            let tid = format!("p{page_num}_t{}", idx + 1);
            if let Some(tbl) = build_table_from_grid(tid, page_num, g, &spans) {
                page_tables.push(tbl);
            }
        }
        let excluded: Vec<[f32; 4]> = page_tables.iter().map(|t| t.bbox).collect();
        let borderless = detect_borderless_tables(page_num, &spans, &excluded, page_tables.len());
        page_tables.extend(borderless);

        let layout_out = reconstruct_page_layout(
            LayoutPageInput {
                page_number: page_num,
                width,
                height,
                spans,
                tables: page_tables.clone(),
                images: page_images.clone(),
                explicit_links,
            },
            reading_order,
        );
        reading_order = layout_out.next_reading_order;

        all_links.extend(layout_out.all_page_links.clone());
        all_images.extend(page_images.clone());
        all_tables.extend(page_tables.clone());

        raw_pages.push(RawPage {
            page_number: page_num,
            width,
            height,
            unit: "pt".to_string(),
            is_scanned,
            column_count: layout_out.column_count,
            blocks: layout_out.blocks,
            tables: page_tables,
            images: page_images,
            links: layout_out.all_page_links,
        });
    }

    let verbatim_full_text = raw_pages
        .iter()
        .map(|p| collect_verbatim_text(&p.blocks))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    Ok(RawDocument {
        document_id: uuid::Uuid::new_v4().to_string(),
        source_filename: filename.map(|s| s.to_string()),
        input_format: InputFormat::Pdf,
        parser_backend: "pdfium".to_string(),
        page_count,
        metadata,
        pages: raw_pages,
        all_links: dedupe_links(all_links),
        all_images,
        all_tables,
        verbatim_full_text,
    })
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let cx = (a[0] + a[2]) * 0.5;
    let cy = (a[1] + a[3]) * 0.5;
    (cx >= b[0] - 2.0 && cx <= b[2] + 2.0 && cy >= b[1] - 2.0 && cy <= b[3] + 2.0)
        || ((a[2].min(b[2]) - a[0].max(b[0])) > 1.0 && (a[3].min(b[3]) - a[1].max(b[1])) > 1.0)
}

// ============================================================================
// Pure-Rust lopdf fallback parser (when pdfium.dll is unavailable)
// ============================================================================

#[derive(Debug, Clone, Default)]
struct LopdfFontInfo {
    family: Option<String>,
    is_bold: bool,
    is_italic: bool,
    is_monospace: bool,
}

fn parse_with_lopdf(
    bytes: &[u8],
    filename: Option<&str>,
    output_dir: Option<&Path>,
    include_base64: bool,
    ocr_engine: &OcrEngineWrapper,
) -> Result<RawDocument> {
    let doc = Document::load_mem(bytes)
        .map_err(|e| ParserError::Pdf(format!("lopdf failed to load PDF: {e}")))?;

    let metadata = extract_lopdf_metadata(&doc);
    let pages_map = doc.get_pages();
    let page_count = pages_map.len();

    let mut raw_pages = Vec::with_capacity(page_count);
    let mut all_links = Vec::new();
    let mut all_images = Vec::new();
    let mut all_tables = Vec::new();
    let mut reading_order = 0usize;

    for (page_num_u32, page_id) in pages_map {
        let page_num = page_num_u32 as usize;
        let (width, height) = get_lopdf_page_size(&doc, page_id);
        let fonts = get_lopdf_page_fonts(&doc, page_id);
        let mut explicit_links = get_lopdf_page_links(&doc, page_id, page_num, height);

        let content_bytes = doc.get_page_content(page_id);
        let (mut spans, line_segments, xobj_placements) =
            interpret_lopdf_content(&content_bytes, &fonts, height, &explicit_links);

        // Extract embedded XObject images
        let mut page_images = extract_lopdf_page_images(
            &doc,
            page_id,
            page_num,
            height,
            &xobj_placements,
            output_dir,
            include_base64,
            ocr_engine,
        )?;

        // Check scanned PDF fallback: if no selectable text and an image exists with OCR text, lift OCR words into spans!
        let char_count: usize = spans.iter().map(|s| s.text.trim().len()).sum();
        let mut is_scanned = false;
        if char_count < 15 && !page_images.is_empty() {
            is_scanned = true;
            for img in &mut page_images {
                if !img.ocr_blocks.is_empty() {
                    let sx = (img.bbox[2] - img.bbox[0]).max(1.0) / img.width_px.max(1) as f32;
                    let sy = (img.bbox[3] - img.bbox[1]).max(1.0) / img.height_px.max(1) as f32;
                    for w in &img.ocr_blocks {
                        spans.push(TextSpan {
                            text: w.text.clone(),
                            bbox: [
                                img.bbox[0] + w.bbox[0] * sx,
                                img.bbox[1] + w.bbox[1] * sy,
                                img.bbox[0] + w.bbox[2] * sx,
                                img.bbox[1] + w.bbox[3] * sy,
                            ],
                            font: None,
                            link_url: None,
                        });
                    }
                } else if let Some(txt) = &img.ocr_text {
                    let lines: Vec<&str> = txt.lines().collect();
                    let lh = ((img.bbox[3] - img.bbox[1]) / lines.len().max(1) as f32).clamp(10.0, 24.0);
                    for (idx, line) in lines.into_iter().enumerate() {
                        if !line.trim().is_empty() {
                            let y0 = img.bbox[1] + idx as f32 * lh;
                            spans.push(TextSpan {
                                text: line.to_string(),
                                bbox: [img.bbox[0] + 4.0, y0, img.bbox[2] - 4.0, y0 + lh * 0.85],
                                font: None,
                                link_url: None,
                            });
                        }
                    }
                }
            }
        }

        // Fill anchor texts on explicit_links
        for link in &mut explicit_links {
            if link.anchor_text.is_empty() {
                let overlapping: Vec<&str> = spans
                    .iter()
                    .filter(|s| rects_overlap(s.bbox, link.bbox))
                    .map(|s| s.text.trim())
                    .filter(|t| !t.is_empty())
                    .collect();
                if !overlapping.is_empty() {
                    link.anchor_text = overlapping.join(" ");
                }
            }
        }

        // Bordered & borderless table detection
        let mut page_tables = Vec::new();
        let grids = detect_vector_table_grids(&line_segments);
        for (idx, g) in grids.iter().enumerate() {
            let tid = format!("p{page_num}_t{}", idx + 1);
            if let Some(tbl) = build_table_from_grid(tid, page_num, g, &spans) {
                page_tables.push(tbl);
            }
        }
        let excluded: Vec<[f32; 4]> = page_tables.iter().map(|t| t.bbox).collect();
        page_tables.extend(detect_borderless_tables(
            page_num,
            &spans,
            &excluded,
            page_tables.len(),
        ));

        let layout_out = reconstruct_page_layout(
            LayoutPageInput {
                page_number: page_num,
                width,
                height,
                spans,
                tables: page_tables.clone(),
                images: page_images.clone(),
                explicit_links,
            },
            reading_order,
        );
        reading_order = layout_out.next_reading_order;

        all_links.extend(layout_out.all_page_links.clone());
        all_images.extend(page_images.clone());
        all_tables.extend(page_tables.clone());

        raw_pages.push(RawPage {
            page_number: page_num,
            width,
            height,
            unit: "pt".to_string(),
            is_scanned,
            column_count: layout_out.column_count,
            blocks: layout_out.blocks,
            tables: page_tables,
            images: page_images,
            links: layout_out.all_page_links,
        });
    }

    let verbatim_full_text = raw_pages
        .iter()
        .map(|p| collect_verbatim_text(&p.blocks))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    Ok(RawDocument {
        document_id: uuid::Uuid::new_v4().to_string(),
        source_filename: filename.map(|s| s.to_string()),
        input_format: InputFormat::Pdf,
        parser_backend: "lopdf-fallback".to_string(),
        page_count,
        metadata,
        pages: raw_pages,
        all_links: dedupe_links(all_links),
        all_images,
        all_tables,
        verbatim_full_text,
    })
}

fn obj_to_string(obj: &Object) -> Option<String> {
    match obj {
        Object::String(bytes, _) => {
            if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 2 {
                let u16s: Vec<u16> = bytes[2..]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                Some(String::from_utf16_lossy(&u16s))
            } else if let Ok(s) = std::str::from_utf8(bytes) {
                Some(s.to_string())
            } else {
                // WinAnsi / Windows-1252 single-byte fallback so bullets (0x95) and dashes (0x96/0x97) stay verbatim
                let decoded: String = bytes
                    .iter()
                    .map(|&b| match b {
                        0x80 => '€',
                        0x82 => '‚',
                        0x84 => '„',
                        0x85 => '…',
                        0x91 => '‘',
                        0x92 => '’',
                        0x93 => '“',
                        0x94 => '”',
                        0x95 => '•',
                        0x96 => '–',
                        0x97 => '—',
                        0x99 => '™',
                        _ => b as char,
                    })
                    .collect();
                Some(decoded)
            }
        }
        Object::Name(n) => Some(String::from_utf8_lossy(n).to_string()),
        _ => None,
    }
}

fn obj_to_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Real(v) => Some(*v as f32),
        Object::Integer(v) => Some(*v as f32),
        _ => None,
    }
}

fn extract_lopdf_metadata(doc: &Document) -> DocumentMetadata {
    let mut meta = DocumentMetadata::default();
    if let Ok(info_ref) = doc.trailer.get(b"Info") {
        if let Ok(info_id) = info_ref.as_reference() {
            if let Ok(Object::Dictionary(dict)) = doc.get_object(info_id) {
                let get_k = |k: &[u8]| -> Option<String> {
                    dict.get(k).ok().and_then(obj_to_string).filter(|s| !s.trim().is_empty())
                };
                meta.title = get_k(b"Title");
                meta.author = get_k(b"Author");
                meta.subject = get_k(b"Subject");
                meta.creator = get_k(b"Creator");
                meta.producer = get_k(b"Producer");
                meta.keywords = get_k(b"Keywords");
                meta.creation_date = get_k(b"CreationDate");
                meta.modified_date = get_k(b"ModDate");
            }
        }
    }
    meta
}

fn get_lopdf_page_size(doc: &Document, page_id: lopdf::ObjectId) -> (f32, f32) {
    let mut curr_id = Some(page_id);
    while let Some(id) = curr_id {
        if let Ok(Object::Dictionary(dict)) = doc.get_object(id) {
            if let Ok(Object::Array(arr)) = dict.get(b"CropBox").or_else(|_| dict.get(b"MediaBox")) {
                if arr.len() == 4 {
                    let x0 = obj_to_f32(&arr[0]).unwrap_or(0.0);
                    let y0 = obj_to_f32(&arr[1]).unwrap_or(0.0);
                    let x1 = obj_to_f32(&arr[2]).unwrap_or(612.0);
                    let y1 = obj_to_f32(&arr[3]).unwrap_or(792.0);
                    return ((x1 - x0).abs(), (y1 - y0).abs());
                }
            }
            curr_id = dict.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
        } else {
            break;
        }
    }
    (612.0, 792.0)
}

fn get_lopdf_page_fonts(doc: &Document, page_id: lopdf::ObjectId) -> HashMap<String, LopdfFontInfo> {
    let mut map = HashMap::new();
    let Ok((res_opt, _)) = doc.get_page_resources(page_id) else {
        return map;
    };
    let Some(res_dict) = res_opt else {
        return map;
    };
    let Ok(font_obj) = res_dict.get(b"Font") else {
        return map;
    };
    let font_dict = match font_obj {
        Object::Dictionary(d) => d.clone(),
        Object::Reference(r) => match doc.get_object(*r) {
            Ok(Object::Dictionary(d)) => d.clone(),
            _ => return map,
        },
        _ => return map,
    };

    for (name, val) in font_dict.iter() {
        let key = String::from_utf8_lossy(name).to_string();
        let resolved = match val {
            Object::Reference(r) => doc.get_object(*r).ok(),
            other => Some(other),
        };
        if let Some(Object::Dictionary(fdict)) = resolved {
            let base_font = fdict.get(b"BaseFont").ok().and_then(obj_to_string);
            let low = base_font.as_deref().unwrap_or("").to_ascii_lowercase();
            let is_bold = low.contains("bold") || low.contains("black") || low.contains("heavy");
            let is_italic = low.contains("italic") || low.contains("oblique");
            let is_monospace = low.contains("courier") || low.contains("mono");
            map.insert(
                key,
                LopdfFontInfo {
                    family: base_font,
                    is_bold,
                    is_italic,
                    is_monospace,
                },
            );
        }
    }
    map
}

fn get_lopdf_page_links(
    doc: &Document,
    page_id: lopdf::ObjectId,
    page_num: usize,
    page_height: f32,
) -> Vec<ExtractedLink> {
    let mut links = Vec::new();
    let Ok(Object::Dictionary(page_dict)) = doc.get_object(page_id) else {
        return links;
    };
    let Ok(annots_obj) = page_dict.get(b"Annots") else {
        return links;
    };
    let annots_arr = match annots_obj {
        Object::Array(a) => a.clone(),
        Object::Reference(r) => match doc.get_object(*r) {
            Ok(Object::Array(a)) => a.clone(),
            _ => return links,
        },
        _ => return links,
    };

    for a in annots_arr {
        let annot_dict = match &a {
            Object::Reference(r) => match doc.get_object(*r) {
                Ok(Object::Dictionary(d)) => d,
                _ => continue,
            },
            Object::Dictionary(d) => d,
            _ => continue,
        };
        let is_link = annot_dict
            .get(b"Subtype")
            .ok()
            .and_then(obj_to_string)
            .map(|s| s == "Link")
            .unwrap_or(false);
        if !is_link {
            continue;
        }
        let rect = match annot_dict.get(b"Rect") {
            Ok(Object::Array(r)) if r.len() == 4 => {
                let x0 = obj_to_f32(&r[0]).unwrap_or(0.0);
                let b0 = obj_to_f32(&r[1]).unwrap_or(0.0);
                let x1 = obj_to_f32(&r[2]).unwrap_or(0.0);
                let b1 = obj_to_f32(&r[3]).unwrap_or(0.0);
                let y0 = (page_height - b0.max(b1)).max(0.0);
                let y1 = (page_height - b0.min(b1)).max(y0);
                [x0.min(x1), y0, x0.max(x1), y1]
            }
            _ => [0.0, 0.0, 0.0, 0.0],
        };

        if let Ok(action_obj) = annot_dict.get(b"A") {
            let action_dict = match action_obj {
                Object::Reference(r) => match doc.get_object(*r) {
                    Ok(Object::Dictionary(d)) => Some(d),
                    _ => None,
                },
                Object::Dictionary(d) => Some(d),
                _ => None,
            };
            if let Some(ad) = action_dict {
                if let Some(uri) = ad.get(b"URI").ok().and_then(obj_to_string) {
                    links.push(ExtractedLink {
                        anchor_text: String::new(),
                        link_type: classify_link(&uri),
                        url: uri,
                        page_number: page_num,
                        bbox: rect,
                    });
                }
            }
        }
    }

    links
}

#[derive(Debug, Clone)]
struct XObjPlacement {
    name: String,
    bbox: [f32; 4],
}

fn mat_mul(m1: [f32; 6], m2: [f32; 6]) -> [f32; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

fn apply_mat(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn interpret_lopdf_content(
    content_bytes: &[u8],
    fonts: &HashMap<String, LopdfFontInfo>,
    page_height: f32,
    explicit_links: &[ExtractedLink],
) -> (Vec<TextSpan>, Vec<LineSegment>, Vec<XObjPlacement>) {
    let mut spans = Vec::new();
    let mut segments = Vec::new();
    let mut xobjs = Vec::new();

    let Ok(content) = Content::decode(content_bytes) else {
        return (spans, segments, xobjs);
    };

    let mut ctm_stack: Vec<[f32; 6]> = vec![[1.0, 0.0, 0.0, 1.0, 0.0, 0.0]];
    let mut tm: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut tlm: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut leading: f32 = 14.0;
    let mut font_key = String::new();
    let mut font_size: f32 = 10.5;
    let mut cur_path_pt: Option<(f32, f32)> = None;

    for op in &content.operations {
        let args = &op.operands;
        match op.operator.as_str() {
            "q" => {
                let top = *ctm_stack.last().unwrap();
                ctm_stack.push(top);
            }
            "Q" => {
                if ctm_stack.len() > 1 {
                    ctm_stack.pop();
                }
            }
            "cm" if args.len() == 6 => {
                let m = [
                    obj_to_f32(&args[0]).unwrap_or(1.0),
                    obj_to_f32(&args[1]).unwrap_or(0.0),
                    obj_to_f32(&args[2]).unwrap_or(0.0),
                    obj_to_f32(&args[3]).unwrap_or(1.0),
                    obj_to_f32(&args[4]).unwrap_or(0.0),
                    obj_to_f32(&args[5]).unwrap_or(0.0),
                ];
                let top = ctm_stack.last_mut().unwrap();
                *top = mat_mul(m, *top);
            }
            "BT" => {
                tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                tlm = tm;
            }
            "Tf" if args.len() >= 2 => {
                if let Some(k) = obj_to_string(&args[0]) {
                    font_key = k;
                }
                if let Some(sz) = obj_to_f32(&args[1]) {
                    font_size = sz.abs().max(1.0);
                }
            }
            "TL" if !args.is_empty() => {
                leading = obj_to_f32(&args[0]).unwrap_or(14.0);
            }
            "Tm" if args.len() == 6 => {
                tm = [
                    obj_to_f32(&args[0]).unwrap_or(1.0),
                    obj_to_f32(&args[1]).unwrap_or(0.0),
                    obj_to_f32(&args[2]).unwrap_or(0.0),
                    obj_to_f32(&args[3]).unwrap_or(1.0),
                    obj_to_f32(&args[4]).unwrap_or(0.0),
                    obj_to_f32(&args[5]).unwrap_or(0.0),
                ];
                tlm = tm;
            }
            "Td" if args.len() == 2 => {
                let tx = obj_to_f32(&args[0]).unwrap_or(0.0);
                let ty = obj_to_f32(&args[1]).unwrap_or(0.0);
                tlm = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                tm = tlm;
            }
            "TD" if args.len() == 2 => {
                let tx = obj_to_f32(&args[0]).unwrap_or(0.0);
                let ty = obj_to_f32(&args[1]).unwrap_or(0.0);
                leading = -ty;
                tlm = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                tm = tlm;
            }
            "T*" => {
                tlm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -leading], tlm);
                tm = tlm;
            }
            "Tj" | "'" | "\"" if !args.is_empty() => {
                if op.operator == "'" || op.operator == "\"" {
                    tlm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -leading], tlm);
                    tm = tlm;
                }
                let text_arg = args.last().unwrap();
                if let Some(txt) = obj_to_string(text_arg) {
                    emit_lopdf_span(
                        txt,
                        &mut tm,
                        *ctm_stack.last().unwrap(),
                        font_size,
                        fonts.get(&font_key),
                        page_height,
                        explicit_links,
                        &mut spans,
                    );
                }
            }
            "TJ" if !args.is_empty() => {
                if let Object::Array(arr) = &args[0] {
                    let mut combined = String::new();
                    for item in arr {
                        match item {
                            Object::String(_, _) => {
                                if let Some(s) = obj_to_string(item) {
                                    combined.push_str(&s);
                                }
                            }
                            Object::Integer(kern) if *kern < -180 => combined.push(' '),
                            Object::Real(kern) if *kern < -180.0 => combined.push(' '),
                            _ => {}
                        }
                    }
                    if !combined.is_empty() {
                        emit_lopdf_span(
                            combined,
                            &mut tm,
                            *ctm_stack.last().unwrap(),
                            font_size,
                            fonts.get(&font_key),
                            page_height,
                            explicit_links,
                            &mut spans,
                        );
                    }
                }
            }
            "m" if args.len() == 2 => {
                let x = obj_to_f32(&args[0]).unwrap_or(0.0);
                let y = obj_to_f32(&args[1]).unwrap_or(0.0);
                let ctm = *ctm_stack.last().unwrap();
                cur_path_pt = Some(apply_mat(ctm, x, y));
            }
            "l" if args.len() == 2 => {
                let x = obj_to_f32(&args[0]).unwrap_or(0.0);
                let y = obj_to_f32(&args[1]).unwrap_or(0.0);
                let ctm = *ctm_stack.last().unwrap();
                let (nx, ny) = apply_mat(ctm, x, y);
                if let Some((px, py)) = cur_path_pt {
                    let y0 = (page_height - py.max(ny)).max(0.0);
                    let y1 = (page_height - py.min(ny)).max(y0);
                    segments.push(LineSegment {
                        x0: px.min(nx),
                        y0,
                        x1: px.max(nx),
                        y1,
                    });
                }
                cur_path_pt = Some((nx, ny));
            }
            "re" if args.len() == 4 => {
                let x = obj_to_f32(&args[0]).unwrap_or(0.0);
                let y = obj_to_f32(&args[1]).unwrap_or(0.0);
                let w = obj_to_f32(&args[2]).unwrap_or(0.0);
                let h = obj_to_f32(&args[3]).unwrap_or(0.0);
                let ctm = *ctm_stack.last().unwrap();
                let (p0x, p0y) = apply_mat(ctm, x, y);
                let (p1x, p1y) = apply_mat(ctm, x + w, y + h);
                let x0 = p0x.min(p1x);
                let x1 = p0x.max(p1x);
                let y0 = (page_height - p0y.max(p1y)).max(0.0);
                let y1 = (page_height - p0y.min(p1y)).max(y0);
                let rw = x1 - x0;
                let rh = y1 - y0;
                if rh <= 2.5 && rw >= 20.0 {
                    segments.push(LineSegment { x0, y0, x1, y1 });
                } else if rw <= 2.5 && rh >= 12.0 {
                    segments.push(LineSegment { x0, y0, x1, y1 });
                } else if rw >= 20.0 && rh >= 12.0 {
                    segments.push(LineSegment { x0, y0, x1, y1: y0 });
                    segments.push(LineSegment { x0, y0: y1, x1, y1 });
                    segments.push(LineSegment { x0, y0, x1: x0, y1 });
                    segments.push(LineSegment { x0: x1, y0, x1, y1 });
                }
            }
            "Do" if !args.is_empty() => {
                if let Some(name) = obj_to_string(&args[0]) {
                    let ctm = *ctm_stack.last().unwrap();
                    let (p0x, p0y) = apply_mat(ctm, 0.0, 0.0);
                    let (p1x, p1y) = apply_mat(ctm, 1.0, 1.0);
                    let x0 = p0x.min(p1x);
                    let x1 = p0x.max(p1x);
                    let y0 = (page_height - p0y.max(p1y)).max(0.0);
                    let y1 = (page_height - p0y.min(p1y)).max(y0);
                    xobjs.push(XObjPlacement {
                        name,
                        bbox: [x0, y0, x1, y1],
                    });
                }
            }
            _ => {}
        }
    }

    (spans, segments, xobjs)
}

fn estimate_proportional_width(text: &str, font_size: f32) -> f32 {
    let units: f32 = text
        .chars()
        .map(|c| match c {
            ' ' | 'i' | 'l' | 'I' | 'j' | 't' | 'f' | 'r' | '.' | ',' | ':' | ';' | '|' | '!' => 0.28,
            'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.72,
            c if c.is_ascii_uppercase() => 0.56,
            _ => 0.42,
        })
        .sum();
    (units * font_size).max(2.0)
}

#[allow(clippy::too_many_arguments)]
fn emit_lopdf_span(
    text: String,
    tm: &mut [f32; 6],
    ctm: [f32; 6],
    font_size: f32,
    font_info: Option<&LopdfFontInfo>,
    page_height: f32,
    explicit_links: &[ExtractedLink],
    out: &mut Vec<TextSpan>,
) {
    if text.is_empty() {
        return;
    }
    let combined = mat_mul(*tm, ctm);
    let eff_size = (font_size * (combined[0].hypot(combined[1])).max(0.5)).max(4.0);
    let x0 = combined[4];
    let baseline_y = combined[5];
    let est_w = estimate_proportional_width(&text, eff_size);
    let y1 = (page_height - (baseline_y - eff_size * 0.2)).clamp(0.0, page_height);
    let y0 = (page_height - (baseline_y + eff_size * 0.85)).clamp(0.0, y1);
    let bbox = [x0, y0, x0 + est_w, y1];

    // Advance Tm horizontally
    tm[4] += est_w / (ctm[0].abs().max(0.5));

    let link_url = explicit_links
        .iter()
        .find(|l| rects_overlap(bbox, l.bbox))
        .map(|l| l.url.clone());

    out.push(TextSpan {
        text,
        bbox,
        font: Some(FontMetadata {
            family: font_info.and_then(|f| f.family.clone()),
            size_pt: Some(eff_size),
            weight: font_info.map(|f| if f.is_bold { 700 } else { 400 }),
            is_bold: font_info.map(|f| f.is_bold).unwrap_or(false),
            is_italic: font_info.map(|f| f.is_italic).unwrap_or(false),
            is_underline: false,
            is_monospace: font_info.map(|f| f.is_monospace).unwrap_or(false),
            color_hex: None,
        }),
        link_url,
    });
}

#[allow(clippy::too_many_arguments)]
fn extract_lopdf_page_images(
    doc: &Document,
    page_id: lopdf::ObjectId,
    page_num: usize,
    _page_height: f32,
    placements: &[XObjPlacement],
    output_dir: Option<&Path>,
    include_base64: bool,
    ocr_engine: &OcrEngineWrapper,
) -> Result<Vec<ExtractedImage>> {
    let mut out = Vec::new();
    let Ok((res_opt, _)) = doc.get_page_resources(page_id) else {
        return Ok(out);
    };
    let Some(res_dict) = res_opt else {
        return Ok(out);
    };
    let Ok(xobj_entry) = res_dict.get(b"XObject") else {
        return Ok(out);
    };
    let xobj_dict = match xobj_entry {
        Object::Dictionary(d) => d.clone(),
        Object::Reference(r) => match doc.get_object(*r) {
            Ok(Object::Dictionary(d)) => d.clone(),
            _ => return Ok(out),
        },
        _ => return Ok(out),
    };

    let mut img_seq = 0usize;
    for (name_bytes, val) in xobj_dict.iter() {
        let name = String::from_utf8_lossy(name_bytes).to_string();
        let stream = match val {
            Object::Reference(r) => match doc.get_object(*r) {
                Ok(Object::Stream(s)) => s,
                _ => continue,
            },
            Object::Stream(s) => s,
            _ => continue,
        };
        let is_img = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(obj_to_string)
            .map(|s| s == "Image")
            .unwrap_or(false);
        if !is_img {
            continue;
        }

        let w_px = stream
            .dict
            .get(b"Width")
            .ok()
            .and_then(obj_to_f32)
            .unwrap_or(0.0) as u32;
        let h_px = stream
            .dict
            .get(b"Height")
            .ok()
            .and_then(obj_to_f32)
            .unwrap_or(0.0) as u32;
        if w_px == 0 || h_px == 0 {
            continue;
        }

        let filter = stream.dict.get(b"Filter").ok().and_then(obj_to_string);
        let bbox = placements
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.bbox)
            .unwrap_or([0.0, 0.0, w_px as f32, h_px as f32]);

        let opts = ImageSaveOptions {
            output_dir,
            include_base64,
            run_ocr: true,
        };

        img_seq += 1;
        let id = format!("p{page_num}_img{img_seq}");

        if filter.as_deref() == Some("DCTDecode") {
            let decoded = image::load_from_memory(&stream.content).ok();
            let extracted = finalize_encoded_image_bytes(
                id,
                page_num,
                bbox,
                w_px,
                h_px,
                "jpeg",
                &stream.content,
                decoded.as_ref(),
                None,
                Some(ocr_engine),
                &opts,
            )?;
            out.push(extracted);
        } else if let Ok(raw) = stream.decompressed_content() {
            // Reconstruct RGB / Grayscale image from decompressed stream bytes
            let cs = stream
                .dict
                .get(b"ColorSpace")
                .ok()
                .and_then(obj_to_string)
                .unwrap_or_else(|| "DeviceRGB".to_string());
            let dyn_img = if cs.contains("Gray") && raw.len() >= (w_px * h_px) as usize {
                image::GrayImage::from_raw(w_px, h_px, raw[..(w_px * h_px) as usize].to_vec())
                    .map(image::DynamicImage::ImageLuma8)
            } else if raw.len() >= (w_px * h_px * 3) as usize {
                image::RgbImage::from_raw(w_px, h_px, raw[..(w_px * h_px * 3) as usize].to_vec())
                    .map(image::DynamicImage::ImageRgb8)
            } else {
                None
            };

            if let Some(img) = dyn_img {
                let extracted = finalize_extracted_image(
                    id,
                    page_num,
                    bbox,
                    &img,
                    None,
                    Some(ocr_engine),
                    &opts,
                )?;
                out.push(extracted);
            }
        }
    }

    Ok(out)
}

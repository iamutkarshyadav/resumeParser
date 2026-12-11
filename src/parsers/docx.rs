use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read};
use std::path::Path;
use zip::ZipArchive;

use crate::error::{ParserError, Result};
use crate::extractors::hierarchy::{classify_block, detect_list_marker, ClassificationContext};
use crate::extractors::images::{finalize_encoded_image_bytes, ImageSaveOptions};
use crate::extractors::layout::{assign_reading_order, build_block_tree};
use crate::extractors::links::{classify_link, dedupe_links, extract_inline_links};
use crate::extractors::ocr::OcrEngineWrapper;
use crate::parsers::image::collect_verbatim_text;
use crate::schemas::{
    BlockType, DocumentMetadata, ExtractedImage, ExtractedLink, ExtractedTable, FontMetadata,
    InputFormat, RawBlock, RawDocument, RawPage, TableCell, TableDetectionMethod, TextSpan,
};

#[derive(Debug, Clone, Default)]
struct StyleDef {
    name: Option<String>,
    based_on: Option<String>,
    is_bold: Option<bool>,
    is_italic: Option<bool>,
    size_pt: Option<f32>,
    font_family: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct NumberingLevel {
    num_fmt: String,
    lvl_text: String,
}

#[derive(Debug, Clone)]
enum DocxElement {
    Paragraph(DocxParagraph),
    Table(DocxTable),
}

#[derive(Debug, Clone, Default)]
struct DocxParagraph {
    style_id: Option<String>,
    num_id: Option<String>,
    ilvl: Option<u8>,
    runs: Vec<DocxRun>,
    images: Vec<DocxImageRef>,
}

#[derive(Debug, Clone, Default)]
struct DocxRun {
    text: String,
    font: FontMetadata,
    link_url: Option<String>,
}

#[derive(Debug, Clone)]
struct DocxImageRef {
    rel_id: String,
    width_pt: f32,
    height_pt: f32,
    alt_text: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct DocxTable {
    has_borders: bool,
    rows: Vec<DocxTableRow>,
}

#[derive(Debug, Clone, Default)]
struct DocxTableRow {
    is_header: bool,
    cells: Vec<DocxTableCell>,
}

#[derive(Debug, Clone, Default)]
struct DocxTableCell {
    col_span: usize,
    v_merge: Option<String>,
    paragraphs: Vec<DocxParagraph>,
}

pub fn parse_docx_bytes(
    bytes: &[u8],
    filename: Option<&str>,
    output_dir: Option<&Path>,
    include_base64: bool,
    ocr_engine: &OcrEngineWrapper,
) -> Result<RawDocument> {
    let reader = Cursor::new(bytes);
    let mut archive =
        ZipArchive::new(reader).map_err(|e| ParserError::Zip(format!("Invalid DOCX zip: {e}")))?;

    let metadata = parse_docx_metadata(&mut archive);
    let styles = parse_styles(&mut archive);
    let numbering = parse_numbering(&mut archive);
    let doc_rels = parse_rels(&mut archive, "word/_rels/document.xml.rels");

    let mut all_images: Vec<ExtractedImage> = Vec::new();
    let mut all_tables: Vec<ExtractedTable> = Vec::new();
    let mut all_links: Vec<ExtractedLink> = Vec::new();
    let mut flat_blocks: Vec<RawBlock> = Vec::new();

    let page_width = 612.0_f32;
    let page_height = 792.0_f32;
    let mut cursor_y = 48.0_f32;
    let mut img_seq = 0usize;
    let mut tbl_seq = 0usize;
    let mut blk_seq = 0usize;

    // 1. Headers (`word/header*.xml`)
    let header_names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            let name = archive.by_index(i).ok()?.name().to_string();
            if name.starts_with("word/header") && name.ends_with(".xml") {
                Some(name)
            } else {
                None
            }
        })
        .collect();

    for hname in header_names {
        let rel_path = rels_path_for(&hname);
        let hrels = parse_rels(&mut archive, &rel_path);
        if let Some(xml) = read_zip_string(&mut archive, &hname) {
            let elems = parse_xml_elements(&xml, &hrels);
            for elem in elems {
                if let DocxElement::Paragraph(p) = elem {
                    if let Some(block) = paragraph_to_raw_block(
                        &p,
                        Some(BlockType::Header),
                        &styles,
                        &numbering,
                        &hrels,
                        &mut archive,
                        output_dir,
                        include_base64,
                        ocr_engine,
                        &mut cursor_y,
                        &mut blk_seq,
                        &mut img_seq,
                        &mut all_images,
                        &mut all_links,
                    )? {
                        flat_blocks.push(block);
                    }
                }
            }
        }
    }

    // 2. Main `word/document.xml`
    let doc_xml = read_zip_string(&mut archive, "word/document.xml")
        .ok_or_else(|| ParserError::Docx("Missing word/document.xml inside DOCX".to_string()))?;
    let body_elements = parse_xml_elements(&doc_xml, &doc_rels);

    // Estimate median body font size across runs
    let median_size = estimate_docx_median_size(&body_elements, &styles);

    for elem in body_elements {
        match elem {
            DocxElement::Paragraph(p) => {
                // First emit any embedded images inside the paragraph
                for img_ref in &p.images {
                    if let Some(target) = doc_rels.get(&img_ref.rel_id) {
                        let media_path = resolve_word_target(target);
                        if let Some(raw_img) = read_zip_bytes(&mut archive, &media_path) {
                            img_seq += 1;
                            let id = format!("p1_img{img_seq}");
                            let w_pt = if img_ref.width_pt > 1.0 { img_ref.width_pt } else { 120.0 };
                            let h_pt = if img_ref.height_pt > 1.0 { img_ref.height_pt } else { 120.0 };
                            let bbox = [54.0, cursor_y, 54.0 + w_pt, cursor_y + h_pt];
                            cursor_y += h_pt + 8.0;

                            let (w_px, h_px, fmt) = probe_image_info(&raw_img, &media_path);
                            let opts = ImageSaveOptions {
                                output_dir,
                                include_base64,
                                run_ocr: true,
                            };
                            let extracted = finalize_encoded_image_bytes(
                                id.clone(),
                                1,
                                bbox,
                                w_px,
                                h_px,
                                &fmt,
                                &raw_img,
                                None,
                                img_ref.alt_text.clone(),
                                Some(ocr_engine),
                                &opts,
                            )?;

                            let img_text = extracted
                                .ocr_text
                                .clone()
                                .or_else(|| extracted.alt_text.clone())
                                .unwrap_or_default();
                            if !img_text.is_empty() {
                                all_links.extend(extract_inline_links(&img_text, 1, bbox));
                            }
                            all_images.push(extracted.clone());
                            blk_seq += 1;
                            flat_blocks.push(RawBlock {
                                id,
                                block_type: BlockType::Image,
                                text: img_text,
                                bbox,
                                page_number: 1,
                                reading_order: 0,
                                column_index: None,
                                heading_level: None,
                                list_level: None,
                                list_marker: None,
                                font: None,
                                spans: Vec::new(),
                                table: None,
                                image: Some(extracted),
                                links: Vec::new(),
                                children: Vec::new(),
                            });
                        }
                    }
                }

                if let Some(mut block) = paragraph_to_raw_block(
                    &p,
                    None,
                    &styles,
                    &numbering,
                    &doc_rels,
                    &mut archive,
                    output_dir,
                    include_base64,
                    ocr_engine,
                    &mut cursor_y,
                    &mut blk_seq,
                    &mut img_seq,
                    &mut all_images,
                    &mut all_links,
                )? {
                    // Refine classification using document median size & context
                    let ctx = ClassificationContext {
                        median_body_size: median_size,
                        page_height,
                        page_number: 1,
                        block_index_on_page: flat_blocks.len(),
                        column_left_x: 54.0,
                    };
                    let (btype, hlevel, list_info) =
                        classify_block(&block.text, block.bbox, block.font.as_ref(), &ctx);

                    // Respect explicit DOCX Heading styles first
                    if block.block_type == BlockType::Paragraph {
                        block.block_type = btype;
                        block.heading_level = hlevel;
                        if let Some(li) = list_info {
                            block.list_level = Some(li.indent_level);
                            block.list_marker = Some(li.marker);
                        }
                    }
                    flat_blocks.push(block);
                }
            }
            DocxElement::Table(tbl) => {
                tbl_seq += 1;
                let tid = format!("p1_t{tbl_seq}");
                if let Some(extracted_tbl) =
                    build_docx_table(tid.clone(), &tbl, &styles, &numbering, &mut cursor_y)
                {
                    let mut ttext = String::new();
                    for r in &extracted_tbl.rows {
                        if !ttext.is_empty() {
                            ttext.push('\n');
                        }
                        ttext.push_str(&r.join(" | "));
                    }
                    let tlinks: Vec<ExtractedLink> =
                        extracted_tbl.cells.iter().flat_map(|c| c.links.clone()).collect();
                    all_links.extend(tlinks.clone());
                    all_tables.push(extracted_tbl.clone());
                    blk_seq += 1;
                    flat_blocks.push(RawBlock {
                        id: tid,
                        block_type: BlockType::Table,
                        text: ttext,
                        bbox: extracted_tbl.bbox,
                        page_number: 1,
                        reading_order: 0,
                        column_index: None,
                        heading_level: None,
                        list_level: None,
                        list_marker: None,
                        font: None,
                        spans: Vec::new(),
                        table: Some(extracted_tbl),
                        image: None,
                        links: dedupe_links(tlinks),
                        children: Vec::new(),
                    });
                }
            }
        }
    }

    // 3. Footers (`word/footer*.xml`)
    let footer_names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            let name = archive.by_index(i).ok()?.name().to_string();
            if name.starts_with("word/footer") && name.ends_with(".xml") {
                Some(name)
            } else {
                None
            }
        })
        .collect();

    for fname in footer_names {
        let rel_path = rels_path_for(&fname);
        let frels = parse_rels(&mut archive, &rel_path);
        if let Some(xml) = read_zip_string(&mut archive, &fname) {
            let elems = parse_xml_elements(&xml, &frels);
            for elem in elems {
                if let DocxElement::Paragraph(p) = elem {
                    if let Some(block) = paragraph_to_raw_block(
                        &p,
                        Some(BlockType::Footer),
                        &styles,
                        &numbering,
                        &frels,
                        &mut archive,
                        output_dir,
                        include_base64,
                        ocr_engine,
                        &mut cursor_y,
                        &mut blk_seq,
                        &mut img_seq,
                        &mut all_images,
                        &mut all_links,
                    )? {
                        flat_blocks.push(block);
                    }
                }
            }
        }
    }

    let mut tree = build_block_tree(flat_blocks);
    let mut order = 0usize;
    assign_reading_order(&mut tree, &mut order);

    let verbatim_full_text = collect_verbatim_text(&tree);
    let deduped_links = dedupe_links(all_links);

    let page = RawPage {
        page_number: 1,
        width: page_width,
        height: cursor_y.max(page_height),
        unit: "pt".to_string(),
        is_scanned: false,
        column_count: 1,
        blocks: tree,
        tables: all_tables.clone(),
        images: all_images.clone(),
        links: deduped_links.clone(),
    };

    Ok(RawDocument {
        document_id: uuid::Uuid::new_v4().to_string(),
        source_filename: filename.map(|s| s.to_string()),
        input_format: InputFormat::Docx,
        parser_backend: "docx-ooxml".to_string(),
        page_count: 1,
        metadata,
        pages: vec![page],
        all_links: deduped_links,
        all_images,
        all_tables,
        verbatim_full_text,
    })
}

fn rels_path_for(part_path: &str) -> String {
    if let Some((dir, file)) = part_path.rsplit_once('/') {
        format!("{dir}/_rels/{file}.rels")
    } else {
        format!("_rels/{part_path}.rels")
    }
}

fn resolve_word_target(target: &str) -> String {
    let clean = target.trim_start_matches('/');
    if clean.starts_with("word/") {
        clean.to_string()
    } else if clean.starts_with("../") {
        clean.trim_start_matches("../").to_string()
    } else {
        format!("word/{clean}")
    }
}

fn read_zip_string(archive: &mut ZipArchive<Cursor<&[u8]>>, path: &str) -> Option<String> {
    let mut file = archive.by_name(path).ok()?;
    let mut s = String::new();
    file.read_to_string(&mut s).ok()?;
    Some(s)
}

fn read_zip_bytes(archive: &mut ZipArchive<Cursor<&[u8]>>, path: &str) -> Option<Vec<u8>> {
    let mut file = archive.by_name(path).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn probe_image_info(bytes: &[u8], path: &str) -> (u32, u32, String) {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "png".to_string());
    if let Ok(img) = image::load_from_memory(bytes) {
        (img.width(), img.height(), ext)
    } else {
        (0, 0, ext)
    }
}

fn parse_docx_metadata(archive: &mut ZipArchive<Cursor<&[u8]>>) -> DocumentMetadata {
    let mut meta = DocumentMetadata::default();
    if let Some(core_xml) = read_zip_string(archive, "docProps/core.xml") {
        let mut reader = Reader::from_str(&core_xml);
        reader.config_mut().trim_text(false);
        let mut current_tag = String::new();
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    current_tag = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                }
                Ok(Event::Text(e)) => {
                    let val = e.unescape().unwrap_or_default().trim().to_string();
                    if !val.is_empty() {
                        match current_tag.as_str() {
                            "title" => meta.title = Some(val),
                            "creator" => meta.author = Some(val),
                            "subject" => meta.subject = Some(val),
                            "keywords" => meta.keywords = Some(val),
                            "created" => meta.creation_date = Some(val),
                            "modified" => meta.modified_date = Some(val),
                            _ => {}
                        }
                    }
                }
                Ok(Event::End(_)) => current_tag.clear(),
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    if let Some(app_xml) = read_zip_string(archive, "docProps/app.xml") {
        let mut reader = Reader::from_str(&app_xml);
        let mut current_tag = String::new();
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    current_tag = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                }
                Ok(Event::Text(e)) => {
                    let val = e.unescape().unwrap_or_default().trim().to_string();
                    if !val.is_empty() && current_tag == "Application" {
                        meta.creator = Some(val);
                    }
                }
                Ok(Event::End(_)) => current_tag.clear(),
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    meta
}

fn parse_rels(archive: &mut ZipArchive<Cursor<&[u8]>>, path: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(xml) = read_zip_string(archive, path) else {
        return map;
    };
    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) => {
                if e.local_name().as_ref() == b"Relationship" {
                    let mut id = None;
                    let mut target = None;
                    for attr in e.attributes().flatten() {
                        match attr.key.local_name().as_ref() {
                            b"Id" => id = Some(String::from_utf8_lossy(&attr.value).to_string()),
                            b"Target" => {
                                target = Some(String::from_utf8_lossy(&attr.value).to_string())
                            }
                            _ => {}
                        }
                    }
                    if let (Some(i), Some(t)) = (id, target) {
                        map.insert(i, t);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

fn parse_styles(archive: &mut ZipArchive<Cursor<&[u8]>>) -> HashMap<String, StyleDef> {
    let mut map = HashMap::new();
    let Some(xml) = read_zip_string(archive, "word/styles.xml") else {
        return map;
    };
    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut current_id: Option<String> = None;
    let mut current = StyleDef::default();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"style" => {
                    current_id = attr_val(&e, b"styleId");
                    current = StyleDef::default();
                }
                b"name" if current_id.is_some() => {
                    current.name = attr_val(&e, b"val");
                }
                b"basedOn" if current_id.is_some() => {
                    current.based_on = attr_val(&e, b"val");
                }
                b"b" if current_id.is_some() => {
                    let val = attr_val(&e, b"val");
                    current.is_bold = Some(val.as_deref() != Some("0") && val.as_deref() != Some("false"));
                }
                b"i" if current_id.is_some() => {
                    let val = attr_val(&e, b"val");
                    current.is_italic = Some(val.as_deref() != Some("0") && val.as_deref() != Some("false"));
                }
                b"sz" if current_id.is_some() => {
                    if let Some(v) = attr_val(&e, b"val").and_then(|s| s.parse::<f32>().ok()) {
                        current.size_pt = Some(v * 0.5);
                    }
                }
                b"rFonts" if current_id.is_some() => {
                    current.font_family = attr_val(&e, b"ascii").or_else(|| attr_val(&e, b"hAnsi"));
                }
                _ => {}
            },
            Ok(Event::Empty(e)) if current_id.is_some() => match e.local_name().as_ref() {
                b"name" => current.name = attr_val(&e, b"val"),
                b"basedOn" => current.based_on = attr_val(&e, b"val"),
                b"b" => {
                    let val = attr_val(&e, b"val");
                    current.is_bold = Some(val.as_deref() != Some("0") && val.as_deref() != Some("false"));
                }
                b"i" => {
                    let val = attr_val(&e, b"val");
                    current.is_italic = Some(val.as_deref() != Some("0") && val.as_deref() != Some("false"));
                }
                b"sz" => {
                    if let Some(v) = attr_val(&e, b"val").and_then(|s| s.parse::<f32>().ok()) {
                        current.size_pt = Some(v * 0.5);
                    }
                }
                b"rFonts" => {
                    current.font_family = attr_val(&e, b"ascii").or_else(|| attr_val(&e, b"hAnsi"));
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref() == b"style" => {
                if let Some(id) = current_id.take() {
                    map.insert(id, current.clone());
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

fn parse_numbering(archive: &mut ZipArchive<Cursor<&[u8]>>) -> HashMap<(String, u8), NumberingLevel> {
    let mut out = HashMap::new();
    let Some(xml) = read_zip_string(archive, "word/numbering.xml") else {
        return out;
    };
    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut abstract_levels: HashMap<(String, u8), NumberingLevel> = HashMap::new();
    let mut num_to_abstract: HashMap<String, String> = HashMap::new();

    let mut cur_abs: Option<String> = None;
    let mut cur_lvl: Option<u8> = None;
    let mut cur_def = NumberingLevel::default();
    let mut cur_num: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"abstractNum" => cur_abs = attr_val(&e, b"abstractNumId"),
                b"lvl" if cur_abs.is_some() => {
                    cur_lvl = attr_val(&e, b"ilvl").and_then(|s| s.parse::<u8>().ok());
                    cur_def = NumberingLevel::default();
                }
                b"numFmt" if cur_lvl.is_some() => {
                    cur_def.num_fmt = attr_val(&e, b"val").unwrap_or_default();
                }
                b"lvlText" if cur_lvl.is_some() => {
                    cur_def.lvl_text = attr_val(&e, b"val").unwrap_or_default();
                }
                b"num" => cur_num = attr_val(&e, b"numId"),
                b"abstractNumId" if cur_num.is_some() => {
                    if let (Some(nid), Some(aid)) = (cur_num.as_ref(), attr_val(&e, b"val")) {
                        num_to_abstract.insert(nid.clone(), aid);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                b"numFmt" if cur_lvl.is_some() => {
                    cur_def.num_fmt = attr_val(&e, b"val").unwrap_or_default();
                }
                b"lvlText" if cur_lvl.is_some() => {
                    cur_def.lvl_text = attr_val(&e, b"val").unwrap_or_default();
                }
                b"abstractNumId" if cur_num.is_some() => {
                    if let (Some(nid), Some(aid)) = (cur_num.as_ref(), attr_val(&e, b"val")) {
                        num_to_abstract.insert(nid.clone(), aid);
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"lvl" => {
                    if let (Some(aid), Some(ilvl)) = (cur_abs.as_ref(), cur_lvl.take()) {
                        abstract_levels.insert((aid.clone(), ilvl), cur_def.clone());
                    }
                }
                b"abstractNum" => cur_abs = None,
                b"num" => cur_num = None,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    for (num_id, abs_id) in num_to_abstract {
        for ((aid, ilvl), def) in &abstract_levels {
            if aid == &abs_id {
                out.insert((num_id.clone(), *ilvl), def.clone());
            }
        }
    }
    out
}

fn attr_val(e: &quick_xml::events::BytesStart<'_>, local: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == local {
            return Some(String::from_utf8_lossy(&attr.value).to_string());
        }
    }
    None
}

fn parse_xml_elements(xml: &str, rels: &HashMap<String, String>) -> Vec<DocxElement> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut elements = Vec::new();

    // Table state
    let mut in_table: Option<DocxTable> = None;
    let mut in_row: Option<DocxTableRow> = None;
    let mut in_cell: Option<DocxTableCell> = None;

    // Paragraph & Run state
    let mut in_para: Option<DocxParagraph> = None;
    let mut in_run: Option<DocxRun> = None;
    let mut in_text = false;
    let mut in_instr_text = false;
    let mut active_link_url: Option<String> = None;
    let mut field_hyperlink_url: Option<String> = None;
    let mut pending_extent: Option<(f32, f32)> = None;
    let mut pending_alt: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    b"tbl" if in_table.is_none() => {
                        in_table = Some(DocxTable::default());
                    }
                    b"tblBorders" if in_table.is_some() => {
                        if let Some(t) = &mut in_table {
                            t.has_borders = true;
                        }
                    }
                    b"tr" if in_table.is_some() => {
                        in_row = Some(DocxTableRow::default());
                    }
                    b"tblHeader" if in_row.is_some() => {
                        if let Some(r) = &mut in_row {
                            r.is_header = true;
                        }
                    }
                    b"tc" if in_row.is_some() => {
                        in_cell = Some(DocxTableCell {
                            col_span: 1,
                            ..Default::default()
                        });
                    }
                    b"gridSpan" if in_cell.is_some() => {
                        if let Some(c) = &mut in_cell {
                            c.col_span = attr_val(&e, b"val")
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(1)
                                .max(1);
                        }
                    }
                    b"vMerge" if in_cell.is_some() => {
                        if let Some(c) = &mut in_cell {
                            c.v_merge = Some(attr_val(&e, b"val").unwrap_or_else(|| "continue".to_string()));
                        }
                    }
                    b"p" => {
                        in_para = Some(DocxParagraph::default());
                    }
                    b"pStyle" if in_para.is_some() => {
                        if let Some(p) = &mut in_para {
                            p.style_id = attr_val(&e, b"val");
                        }
                    }
                    b"ilvl" if in_para.is_some() => {
                        if let Some(p) = &mut in_para {
                            p.ilvl = attr_val(&e, b"val").and_then(|s| s.parse::<u8>().ok());
                        }
                    }
                    b"numId" if in_para.is_some() => {
                        if let Some(p) = &mut in_para {
                            p.num_id = attr_val(&e, b"val");
                        }
                    }
                    b"hyperlink" => {
                        if let Some(rid) = attr_val(&e, b"id") {
                            active_link_url = rels.get(&rid).cloned();
                        }
                    }
                    b"fldSimple" => {
                        if let Some(instr) = attr_val(&e, b"instr") {
                            active_link_url = extract_hyperlink_instr(&instr);
                        }
                    }
                    b"r" if in_para.is_some() => {
                        in_run = Some(DocxRun {
                            link_url: active_link_url.clone().or_else(|| field_hyperlink_url.clone()),
                            ..Default::default()
                        });
                    }
                    b"b" if in_run.is_some() => {
                        let v = attr_val(&e, b"val");
                        if let Some(r) = &mut in_run {
                            r.font.is_bold = v.as_deref() != Some("0") && v.as_deref() != Some("false");
                        }
                    }
                    b"i" if in_run.is_some() => {
                        let v = attr_val(&e, b"val");
                        if let Some(r) = &mut in_run {
                            r.font.is_italic = v.as_deref() != Some("0") && v.as_deref() != Some("false");
                        }
                    }
                    b"u" if in_run.is_some() => {
                        let v = attr_val(&e, b"val");
                        if let Some(r) = &mut in_run {
                            r.font.is_underline = v.as_deref() != Some("none");
                        }
                    }
                    b"sz" if in_run.is_some() => {
                        if let (Some(r), Some(v)) = (
                            &mut in_run,
                            attr_val(&e, b"val").and_then(|s| s.parse::<f32>().ok()),
                        ) {
                            r.font.size_pt = Some(v * 0.5);
                        }
                    }
                    b"rFonts" if in_run.is_some() => {
                        if let Some(r) = &mut in_run {
                            r.font.family = attr_val(&e, b"ascii").or_else(|| attr_val(&e, b"hAnsi"));
                        }
                    }
                    b"color" if in_run.is_some() => {
                        if let (Some(r), Some(v)) = (&mut in_run, attr_val(&e, b"val")) {
                            if v != "auto" {
                                r.font.color_hex = Some(format!("#{v}"));
                            }
                        }
                    }
                    b"t" if in_run.is_some() => in_text = true,
                    b"instrText" => in_instr_text = true,
                    b"extent" if in_para.is_some() => {
                        let cx = attr_val(&e, b"cx").and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                        let cy = attr_val(&e, b"cy").and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                        pending_extent = Some((cx / 12700.0, cy / 12700.0));
                    }
                    b"docPr" if in_para.is_some() => {
                        pending_alt = attr_val(&e, b"descr").or_else(|| attr_val(&e, b"name"));
                    }
                    b"blip" if in_para.is_some() => {
                        if let (Some(p), Some(rid)) = (
                            &mut in_para,
                            attr_val(&e, b"embed").or_else(|| attr_val(&e, b"link")),
                        ) {
                            let (w_pt, h_pt) = pending_extent.unwrap_or((100.0, 100.0));
                            p.images.push(DocxImageRef {
                                rel_id: rid,
                                width_pt: w_pt,
                                height_pt: h_pt,
                                alt_text: pending_alt.take(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    b"tblBorders" if in_table.is_some() => {
                        if let Some(t) = &mut in_table {
                            t.has_borders = true;
                        }
                    }
                    b"tblHeader" if in_row.is_some() => {
                        if let Some(r) = &mut in_row {
                            r.is_header = true;
                        }
                    }
                    b"gridSpan" if in_cell.is_some() => {
                        if let Some(c) = &mut in_cell {
                            c.col_span = attr_val(&e, b"val")
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(1)
                                .max(1);
                        }
                    }
                    b"vMerge" if in_cell.is_some() => {
                        if let Some(c) = &mut in_cell {
                            c.v_merge = Some(attr_val(&e, b"val").unwrap_or_else(|| "continue".to_string()));
                        }
                    }
                    b"pStyle" if in_para.is_some() => {
                        if let Some(p) = &mut in_para {
                            p.style_id = attr_val(&e, b"val");
                        }
                    }
                    b"ilvl" if in_para.is_some() => {
                        if let Some(p) = &mut in_para {
                            p.ilvl = attr_val(&e, b"val").and_then(|s| s.parse::<u8>().ok());
                        }
                    }
                    b"numId" if in_para.is_some() => {
                        if let Some(p) = &mut in_para {
                            p.num_id = attr_val(&e, b"val");
                        }
                    }
                    b"b" if in_run.is_some() => {
                        let v = attr_val(&e, b"val");
                        if let Some(r) = &mut in_run {
                            r.font.is_bold = v.as_deref() != Some("0") && v.as_deref() != Some("false");
                        }
                    }
                    b"i" if in_run.is_some() => {
                        let v = attr_val(&e, b"val");
                        if let Some(r) = &mut in_run {
                            r.font.is_italic = v.as_deref() != Some("0") && v.as_deref() != Some("false");
                        }
                    }
                    b"u" if in_run.is_some() => {
                        let v = attr_val(&e, b"val");
                        if let Some(r) = &mut in_run {
                            r.font.is_underline = v.as_deref() != Some("none");
                        }
                    }
                    b"sz" if in_run.is_some() => {
                        if let (Some(r), Some(v)) = (
                            &mut in_run,
                            attr_val(&e, b"val").and_then(|s| s.parse::<f32>().ok()),
                        ) {
                            r.font.size_pt = Some(v * 0.5);
                        }
                    }
                    b"rFonts" if in_run.is_some() => {
                        if let Some(r) = &mut in_run {
                            r.font.family = attr_val(&e, b"ascii").or_else(|| attr_val(&e, b"hAnsi"));
                        }
                    }
                    b"color" if in_run.is_some() => {
                        if let (Some(r), Some(v)) = (&mut in_run, attr_val(&e, b"val")) {
                            if v != "auto" {
                                r.font.color_hex = Some(format!("#{v}"));
                            }
                        }
                    }
                    b"tab" if in_run.is_some() => {
                        if let Some(r) = &mut in_run {
                            r.text.push('\t');
                        }
                    }
                    b"br" | b"cr" if in_run.is_some() => {
                        if let Some(r) = &mut in_run {
                            r.text.push('\n');
                        }
                    }
                    b"fldChar" => {
                        let ftype = attr_val(&e, b"fldCharType");
                        if ftype.as_deref() == Some("end") {
                            field_hyperlink_url = None;
                        }
                    }
                    b"extent" if in_para.is_some() => {
                        let cx = attr_val(&e, b"cx").and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                        let cy = attr_val(&e, b"cy").and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                        pending_extent = Some((cx / 12700.0, cy / 12700.0));
                    }
                    b"docPr" if in_para.is_some() => {
                        pending_alt = attr_val(&e, b"descr").or_else(|| attr_val(&e, b"name"));
                    }
                    b"blip" if in_para.is_some() => {
                        if let (Some(p), Some(rid)) = (
                            &mut in_para,
                            attr_val(&e, b"embed").or_else(|| attr_val(&e, b"link")),
                        ) {
                            let (w_pt, h_pt) = pending_extent.unwrap_or((100.0, 100.0));
                            p.images.push(DocxImageRef {
                                rel_id: rid,
                                width_pt: w_pt,
                                height_pt: h_pt,
                                alt_text: pending_alt.take(),
                            });
                        }
                    }
                    b"imagedata" if in_para.is_some() => {
                        if let (Some(p), Some(rid)) = (&mut in_para, attr_val(&e, b"id")) {
                            p.images.push(DocxImageRef {
                                rel_id: rid,
                                width_pt: 100.0,
                                height_pt: 100.0,
                                alt_text: None,
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(e)) => {
                if in_text {
                    if let Some(r) = &mut in_run {
                        r.text.push_str(&e.unescape().unwrap_or_default());
                    }
                } else if in_instr_text {
                    let instr = e.unescape().unwrap_or_default();
                    if let Some(url) = extract_hyperlink_instr(&instr) {
                        field_hyperlink_url = Some(url);
                    }
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_text = false,
                b"instrText" => in_instr_text = false,
                b"r" => {
                    if let (Some(p), Some(r)) = (&mut in_para, in_run.take()) {
                        if !r.text.is_empty() {
                            p.runs.push(r);
                        }
                    }
                }
                b"hyperlink" | b"fldSimple" => active_link_url = None,
                b"p" => {
                    if let Some(p) = in_para.take() {
                        pending_extent = None;
                        pending_alt = None;
                        if let Some(c) = &mut in_cell {
                            c.paragraphs.push(p);
                        } else {
                            elements.push(DocxElement::Paragraph(p));
                        }
                    }
                }
                b"tc" => {
                    if let (Some(row), Some(cell)) = (&mut in_row, in_cell.take()) {
                        row.cells.push(cell);
                    }
                }
                b"tr" => {
                    if let (Some(tbl), Some(row)) = (&mut in_table, in_row.take()) {
                        tbl.rows.push(row);
                    }
                }
                b"tbl" => {
                    if let Some(tbl) = in_table.take() {
                        elements.push(DocxElement::Table(tbl));
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    elements
}

fn extract_hyperlink_instr(instr: &str) -> Option<String> {
    let trimmed = instr.trim();
    let idx = trimmed.to_ascii_uppercase().find("HYPERLINK")?;
    let after = trimmed[idx + 9..].trim();
    if let Some(stripped) = after.strip_prefix('"') {
        if let Some(end) = stripped.find('"') {
            return Some(stripped[..end].to_string());
        }
    }
    after.split_whitespace().next().map(|s| s.trim_matches('"').to_string())
}

fn resolve_style_font(style_id: Option<&str>, styles: &HashMap<String, StyleDef>) -> (Option<String>, FontMetadata) {
    let mut font = FontMetadata::default();
    let mut style_name = None;
    let mut curr = style_id.map(str::to_string);
    let mut depth = 0;

    while let Some(id) = curr {
        if depth > 6 {
            break;
        }
        depth += 1;
        if let Some(def) = styles.get(&id) {
            if style_name.is_none() {
                style_name = def.name.clone().or_else(|| Some(id.clone()));
            }
            if font.size_pt.is_none() {
                font.size_pt = def.size_pt;
            }
            if font.family.is_none() {
                font.family = def.font_family.clone();
            }
            if let Some(b) = def.is_bold {
                if !font.is_bold {
                    font.is_bold = b;
                }
            }
            if let Some(it) = def.is_italic {
                if !font.is_italic {
                    font.is_italic = it;
                }
            }
            curr = def.based_on.clone();
        } else {
            break;
        }
    }
    (style_name, font)
}

fn estimate_docx_median_size(elems: &[DocxElement], styles: &HashMap<String, StyleDef>) -> f32 {
    let mut sizes: Vec<(f32, usize)> = Vec::new();
    for el in elems {
        if let DocxElement::Paragraph(p) = el {
            let (_, style_font) = resolve_style_font(p.style_id.as_deref(), styles);
            for r in &p.runs {
                let sz = r.font.size_pt.or(style_font.size_pt).unwrap_or(11.0);
                let len = r.text.trim().len();
                if len > 0 {
                    sizes.push((sz, len));
                }
            }
        }
    }
    if sizes.is_empty() {
        return 11.0;
    }
    sizes.sort_by(|a, b| a.0.total_cmp(&b.0));
    let target: usize = sizes.iter().map(|(_, l)| *l).sum::<usize>() / 2;
    let mut acc = 0usize;
    for (sz, l) in sizes {
        acc += l;
        if acc >= target {
            return sz;
        }
    }
    11.0
}

#[allow(clippy::too_many_arguments)]
fn paragraph_to_raw_block(
    p: &DocxParagraph,
    forced_type: Option<BlockType>,
    styles: &HashMap<String, StyleDef>,
    numbering: &HashMap<(String, u8), NumberingLevel>,
    _rels: &HashMap<String, String>,
    _archive: &mut ZipArchive<Cursor<&[u8]>>,
    _output_dir: Option<&Path>,
    _include_base64: bool,
    _ocr_engine: &OcrEngineWrapper,
    cursor_y: &mut f32,
    blk_seq: &mut usize,
    _img_seq: &mut usize,
    _all_images: &mut Vec<ExtractedImage>,
    all_links: &mut Vec<ExtractedLink>,
) -> Result<Option<RawBlock>> {
    let (style_name, style_font) = resolve_style_font(p.style_id.as_deref(), styles);

    let mut raw_text = String::new();
    for r in &p.runs {
        raw_text.push_str(&r.text);
    }

    if raw_text.trim().is_empty() {
        return Ok(None);
    }

    // Determine explicit numbering / bullet prefix from OOXML <w:numPr> if not already in text
    let mut list_level = p.ilvl;
    let mut list_marker = None;
    let mut is_ooxml_list = false;

    if let Some(num_id) = &p.num_id {
        if num_id != "0" {
            is_ooxml_list = true;
            let ilvl = p.ilvl.unwrap_or(0);
            list_level = Some(ilvl);
            let marker = numbering
                .get(&(num_id.clone(), ilvl))
                .map(|def| {
                    if def.num_fmt == "bullet" {
                        if def.lvl_text.is_empty() {
                            "•".to_string()
                        } else {
                            // Map Wingdings/Symbol private-use bullets cleanly if needed, otherwise preserve verbatim
                            let ch = def.lvl_text.chars().next().unwrap_or('•');
                            if ('\u{F000}'..='\u{F0FF}').contains(&ch) {
                                "•".to_string()
                            } else {
                                def.lvl_text.clone()
                            }
                        }
                    } else {
                        "1.".to_string()
                    }
                })
                .unwrap_or_else(|| "•".to_string());

            if detect_list_marker(&raw_text, 54.0, 54.0).is_none() {
                raw_text = format!("{marker} {raw_text}");
            }
            list_marker = Some(marker);
        }
    }

    // Dominant font metadata across runs
    let mut dom_font = style_font.clone();
    if let Some(longest) = p.runs.iter().max_by_key(|r| r.text.trim().len()) {
        if longest.font.family.is_some() {
            dom_font.family = longest.font.family.clone();
        }
        if longest.font.size_pt.is_some() {
            dom_font.size_pt = longest.font.size_pt;
        }
        if longest.font.is_bold {
            dom_font.is_bold = true;
        }
        if longest.font.is_italic {
            dom_font.is_italic = true;
        }
        if longest.font.is_underline {
            dom_font.is_underline = true;
        }
        if longest.font.color_hex.is_some() {
            dom_font.color_hex = longest.font.color_hex.clone();
        }
    }
    if dom_font.size_pt.is_none() {
        dom_font.size_pt = Some(11.0);
    }

    let font_sz = dom_font.size_pt.unwrap_or(11.0);
    let indent_x = 54.0 + (list_level.unwrap_or(0) as f32) * 18.0;
    let est_lines = ((raw_text.len() as f32 * font_sz * 0.5) / 500.0).ceil().max(1.0);
    let block_h = est_lines * (font_sz * 1.35);
    let bbox = [indent_x, *cursor_y, 558.0, *cursor_y + block_h];
    *cursor_y += block_h + 4.0;

    let mut spans = Vec::new();
    let mut run_x = indent_x;
    for r in &p.runs {
        let rw = (r.text.len() as f32 * font_sz * 0.5).max(4.0);
        let r_bbox = [run_x, bbox[1], (run_x + rw).min(558.0), bbox[3]];
        run_x += rw;

        let mut rf = dom_font.clone();
        if r.font.is_bold {
            rf.is_bold = true;
        }
        if r.font.is_italic {
            rf.is_italic = true;
        }
        if r.font.size_pt.is_some() {
            rf.size_pt = r.font.size_pt;
        }
        if r.font.family.is_some() {
            rf.family = r.font.family.clone();
        }

        spans.push(TextSpan {
            text: r.text.clone(),
            bbox: r_bbox,
            font: Some(rf),
            link_url: r.link_url.clone(),
        });
    }

    let mut block_links = extract_inline_links(&raw_text, 1, bbox);
    for r in &p.runs {
        if let Some(url) = &r.link_url {
            block_links.push(ExtractedLink {
                anchor_text: r.text.trim().to_string(),
                url: url.clone(),
                link_type: classify_link(url),
                page_number: 1,
                bbox,
            });
        }
    }
    let block_links = dedupe_links(block_links);
    all_links.extend(block_links.clone());

    let mut block_type = forced_type.unwrap_or(BlockType::Paragraph);
    let mut heading_level = None;

    if forced_type.is_none() {
        if is_ooxml_list {
            block_type = BlockType::ListItem;
        } else if let Some(sname) = &style_name {
            let low = sname.to_ascii_lowercase();
            if low == "title" {
                block_type = BlockType::Title;
                heading_level = Some(1);
            } else if low.contains("heading 1") || low == "heading1" {
                block_type = BlockType::Heading;
                heading_level = Some(2);
            } else if low.contains("heading 2") || low == "heading2" || low == "subtitle" {
                block_type = BlockType::Subheading;
                heading_level = Some(3);
            } else if low.contains("heading") {
                block_type = BlockType::Heading;
                heading_level = Some(2);
            }
        }
    }

    *blk_seq += 1;
    Ok(Some(RawBlock {
        id: format!("p1_b{}", *blk_seq),
        block_type,
        text: raw_text,
        bbox,
        page_number: 1,
        reading_order: 0,
        column_index: None,
        heading_level,
        list_level,
        list_marker,
        font: Some(dom_font),
        spans,
        table: None,
        image: None,
        links: block_links,
        children: Vec::new(),
    }))
}

fn build_docx_table(
    table_id: String,
    tbl: &DocxTable,
    styles: &HashMap<String, StyleDef>,
    numbering: &HashMap<(String, u8), NumberingLevel>,
    cursor_y: &mut f32,
) -> Option<ExtractedTable> {
    if tbl.rows.is_empty() {
        return None;
    }

    let col_count = tbl
        .rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.col_span.max(1)).sum::<usize>())
        .max()
        .unwrap_or(0);
    if col_count == 0 {
        return None;
    }
    let row_count = tbl.rows.len();

    let mut grid = vec![vec![String::new(); col_count]; row_count];
    let mut cells: Vec<TableCell> = Vec::new();
    let mut vmerge_anchor: BTreeMap<usize, usize> = BTreeMap::new();

    let table_x0 = 54.0_f32;
    let table_w = 504.0_f32;
    let col_w = table_w / col_count as f32;
    let start_y = *cursor_y;

    for (r_idx, row) in tbl.rows.iter().enumerate() {
        let row_y0 = *cursor_y;
        let row_y1 = row_y0 + 22.0;
        let mut c_idx = 0usize;

        for tc in &row.cells {
            if c_idx >= col_count {
                break;
            }
            let span = tc.col_span.max(1).min(col_count - c_idx);
            let mut cell_lines = Vec::new();
            let mut cell_links = Vec::new();
            let cell_bbox = [
                table_x0 + c_idx as f32 * col_w,
                row_y0,
                table_x0 + (c_idx + span) as f32 * col_w,
                row_y1,
            ];

            for p in &tc.paragraphs {
                let mut p_text = String::new();
                for run in &p.runs {
                    p_text.push_str(&run.text);
                    if let Some(url) = &run.link_url {
                        cell_links.push(ExtractedLink {
                            anchor_text: run.text.trim().to_string(),
                            url: url.clone(),
                            link_type: classify_link(url),
                            page_number: 1,
                            bbox: cell_bbox,
                        });
                    }
                }
                if let Some(num_id) = &p.num_id {
                    if num_id != "0" && !p_text.trim().is_empty() {
                        let ilvl = p.ilvl.unwrap_or(0);
                        let marker = numbering
                            .get(&(num_id.clone(), ilvl))
                            .map(|d| if d.num_fmt == "bullet" { "•" } else { "1." })
                            .unwrap_or("•");
                        p_text = format!("{marker} {p_text}");
                    }
                }
                let _ = resolve_style_font(p.style_id.as_deref(), styles);
                if !p_text.trim().is_empty() {
                    cell_links.extend(extract_inline_links(&p_text, 1, cell_bbox));
                    cell_lines.push(p_text);
                }
            }

            let text = cell_lines.join("\n");
            let is_vmerge_cont = tc.v_merge.as_deref() == Some("continue");

            if is_vmerge_cont {
                if let Some(&anchor_row) = vmerge_anchor.get(&c_idx) {
                    if let Some(anchor_cell) = cells
                        .iter_mut()
                        .find(|c| c.row == anchor_row && c.col == c_idx)
                    {
                        anchor_cell.row_span += 1;
                        anchor_cell.bbox[3] = row_y1;
                    }
                    grid[r_idx][c_idx] = grid[anchor_row][c_idx].clone();
                }
            } else {
                if tc.v_merge.as_deref() == Some("restart") {
                    vmerge_anchor.insert(c_idx, r_idx);
                } else {
                    vmerge_anchor.remove(&c_idx);
                }
                for offset in 0..span {
                    grid[r_idx][c_idx + offset] = text.clone();
                }
                cells.push(TableCell {
                    row: r_idx,
                    col: c_idx,
                    row_span: 1,
                    col_span: span,
                    text,
                    is_header: row.is_header || r_idx == 0,
                    bbox: cell_bbox,
                    links: dedupe_links(cell_links),
                });
            }

            c_idx += span;
        }
        *cursor_y += 22.0;
    }

    *cursor_y += 8.0;
    let headers = grid.first().cloned().unwrap_or_default();

    Some(ExtractedTable {
        id: table_id,
        page_number: 1,
        bbox: [table_x0, start_y, table_x0 + table_w, *cursor_y - 8.0],
        detection_method: TableDetectionMethod::DocxXml,
        has_borders: tbl.has_borders,
        row_count,
        col_count,
        headers,
        rows: grid,
        cells,
    })
}

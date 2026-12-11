use std::collections::HashSet;

use crate::extractors::hierarchy::{classify_block, detect_list_marker, ClassificationContext};
use crate::extractors::links::{classify_link, dedupe_links, extract_inline_links};
use crate::schemas::{
    BlockType, ExtractedImage, ExtractedLink, ExtractedTable, FontMetadata, RawBlock, TextSpan,
};

#[derive(Debug, Clone)]
pub struct PositionedFragment {
    pub text: String,
    pub bbox: [f32; 4],
    pub font: Option<FontMetadata>,
    pub spans: Vec<TextSpan>,
    pub column_index: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct LayoutPageInput {
    pub page_number: usize,
    pub width: f32,
    pub height: f32,
    pub spans: Vec<TextSpan>,
    pub tables: Vec<ExtractedTable>,
    pub images: Vec<ExtractedImage>,
    pub explicit_links: Vec<ExtractedLink>,
}

#[derive(Debug, Clone)]
pub struct LayoutPageOutput {
    pub blocks: Vec<RawBlock>,
    pub column_count: usize,
    pub all_page_links: Vec<ExtractedLink>,
    pub next_reading_order: usize,
}

fn center_in_any_bbox(bbox: [f32; 4], boxes: &[[f32; 4]]) -> bool {
    let cx = (bbox[0] + bbox[2]) * 0.5;
    let cy = (bbox[1] + bbox[3]) * 0.5;
    boxes
        .iter()
        .any(|b| cx >= b[0] - 2.0 && cx <= b[2] + 2.0 && cy >= b[1] - 2.0 && cy <= b[3] + 2.0)
}

fn compute_median_body_size(spans: &[TextSpan]) -> f32 {
    let mut weighted: Vec<(f32, usize)> = spans
        .iter()
        .filter_map(|s| {
            let len = s.text.trim().len();
            let sz = s.font.as_ref().and_then(|f| f.size_pt)?;
            if len > 0 && sz > 2.0 {
                Some((sz, len))
            } else {
                None
            }
        })
        .collect();
    if weighted.is_empty() {
        return 10.5;
    }
    weighted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_chars: usize = weighted.iter().map(|(_, l)| *l).sum();
    let target = total_chars / 2;
    let mut acc = 0usize;
    for (sz, len) in weighted {
        acc += len;
        if acc >= target {
            return sz;
        }
    }
    10.5
}

/// Groups raw spans into visual line fragments, splitting across large horizontal gaps
/// (`>= gap_threshold`) so multi-column text on the same baseline stays separate.
fn spans_to_line_fragments(spans: Vec<TextSpan>, median_size: f32) -> Vec<PositionedFragment> {
    if spans.is_empty() {
        return Vec::new();
    }

    let mut sorted = spans;
    sorted.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]).then_with(|| a.bbox[0].total_cmp(&b.bbox[0])));

    let mut baselines: Vec<Vec<TextSpan>> = Vec::new();
    for s in sorted {
        let cy = (s.bbox[1] + s.bbox[3]) * 0.5;
        let h = (s.bbox[3] - s.bbox[1]).abs().max(median_size * 0.8);
        if let Some(last) = baselines.last_mut() {
            let lcy = (last[0].bbox[1] + last[0].bbox[3]) * 0.5;
            if (cy - lcy).abs() <= (h * 0.48).max(3.5) {
                last.push(s);
                continue;
            }
        }
        baselines.push(vec![s]);
    }

    let col_gap_threshold = (median_size * 1.45).max(16.0);
    let mut fragments = Vec::new();

    for mut line in baselines {
        line.sort_by(|a, b| a.bbox[0].total_cmp(&b.bbox[0]));

        let mut clusters: Vec<Vec<TextSpan>> = Vec::new();
        for s in line {
            if let Some(last) = clusters.last_mut() {
                let prev_x1 = last.last().unwrap().bbox[2];
                if s.bbox[0] - prev_x1 < col_gap_threshold {
                    last.push(s);
                    continue;
                }
            }
            clusters.push(vec![s]);
        }

        for cluster in clusters {
            let mut text = String::new();
            let mut prev_x1: Option<f32> = None;
            let mut dominant_font: Option<FontMetadata> = None;
            let mut max_span_len = 0usize;

            for s in &cluster {
                let sz = s
                    .font
                    .as_ref()
                    .and_then(|f| f.size_pt)
                    .unwrap_or(median_size);
                if let Some(px1) = prev_x1 {
                    let gap = s.bbox[0] - px1;
                    if gap > (sz * 0.16).max(1.2)
                        && !text.ends_with(char::is_whitespace)
                        && !s.text.starts_with(char::is_whitespace)
                    {
                        text.push(' ');
                    }
                }
                text.push_str(&s.text);
                prev_x1 = Some(s.bbox[2]);

                let slen = s.text.trim().len();
                if slen >= max_span_len && s.font.is_some() {
                    max_span_len = slen;
                    dominant_font = s.font.clone();
                }
            }

            if text.trim().is_empty() {
                continue;
            }

            let x0 = cluster.iter().map(|s| s.bbox[0]).fold(f32::INFINITY, f32::min);
            let y0 = cluster.iter().map(|s| s.bbox[1]).fold(f32::INFINITY, f32::min);
            let x1 = cluster.iter().map(|s| s.bbox[2]).fold(f32::NEG_INFINITY, f32::max);
            let y1 = cluster.iter().map(|s| s.bbox[3]).fold(f32::NEG_INFINITY, f32::max);

            fragments.push(PositionedFragment {
                text: text.trim_matches('\r').to_string(),
                bbox: [x0, y0, x1, y1],
                font: dominant_font,
                spans: cluster,
                column_index: None,
            });
        }
    }

    fragments
}

/// Detects horizontal column intervals within a slice of fragments using X-projection.
fn detect_columns_in_band(frags: &[PositionedFragment], page_width: f32, median_size: f32) -> Vec<(f32, f32)> {
    if frags.len() < 3 || page_width <= 0.0 {
        return vec![(0.0, page_width)];
    }

    let min_gutter = (median_size * 1.05).max(10.0);
    let mut intervals: Vec<(f32, f32)> = frags
        .iter()
        .filter(|f| (f.bbox[2] - f.bbox[0]) < page_width * 0.72)
        .map(|f| (f.bbox[0], f.bbox[2]))
        .collect();

    if intervals.len() < 3 {
        return vec![(0.0, page_width)];
    }

    intervals.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut merged: Vec<(f32, f32, usize)> = Vec::new();
    for (x0, x1) in intervals {
        if let Some(last) = merged.last_mut() {
            if x0 <= last.1 + min_gutter {
                last.1 = last.1.max(x1);
                last.2 += 1;
                continue;
            }
        }
        merged.push((x0, x1, 1));
    }

    // Filter out tiny single-glyph artifacts
    let valid_cols: Vec<(f32, f32)> = merged
        .into_iter()
        .filter(|(_, _, count)| *count >= 2)
        .map(|(x0, x1, _)| (x0, x1))
        .collect();

    if valid_cols.len() >= 2 {
        valid_cols
    } else {
        vec![(0.0, page_width)]
    }
}

/// Orders fragments into true multi-column reading order using XY-cut vertical bands + X-projection columns.
fn order_fragments_multicolumn(
    mut frags: Vec<PositionedFragment>,
    page_width: f32,
    median_size: f32,
) -> (Vec<PositionedFragment>, usize) {
    if frags.is_empty() {
        return (frags, 1);
    }

    frags.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]).then_with(|| a.bbox[0].total_cmp(&b.bbox[0])));

    // Identify full-width fragments that span across column boundaries (e.g., top resume banner, full-width footer)
    let mid_x = page_width * 0.5;
    let is_full_width = |f: &PositionedFragment| -> bool {
        let w = f.bbox[2] - f.bbox[0];
        w > page_width * 0.56 && f.bbox[0] < mid_x - 20.0 && f.bbox[2] > mid_x + 20.0
    };

    // Split into alternating bands of full-width fragments and multi-column candidates
    enum Band {
        FullWidth(Vec<PositionedFragment>),
        Region(Vec<PositionedFragment>),
    }

    let mut bands: Vec<Band> = Vec::new();
    for f in frags {
        if is_full_width(&f) {
            if let Some(Band::FullWidth(v)) = bands.last_mut() {
                v.push(f);
            } else {
                bands.push(Band::FullWidth(vec![f]));
            }
        } else if let Some(Band::Region(v)) = bands.last_mut() {
            v.push(f);
        } else {
            bands.push(Band::Region(vec![f]));
        }
    }

    let mut ordered = Vec::new();
    let mut max_cols = 1usize;

    for band in bands {
        match band {
            Band::FullWidth(mut v) => {
                v.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]).then_with(|| a.bbox[0].total_cmp(&b.bbox[0])));
                for mut f in v {
                    f.column_index = None;
                    ordered.push(f);
                }
            }
            Band::Region(v) => {
                let cols = detect_columns_in_band(&v, page_width, median_size);
                max_cols = max_cols.max(cols.len());

                if cols.len() <= 1 {
                    let mut sorted = v;
                    sorted.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]).then_with(|| a.bbox[0].total_cmp(&b.bbox[0])));
                    for mut f in sorted {
                        f.column_index = Some(0);
                        ordered.push(f);
                    }
                } else {
                    let mut col_buckets: Vec<Vec<PositionedFragment>> = vec![Vec::new(); cols.len()];
                    for mut f in v {
                        let cx = (f.bbox[0] + f.bbox[2]) * 0.5;
                        let best_col = cols
                            .iter()
                            .enumerate()
                            .min_by(|(_, (a0, a1)), (_, (b0, b1))| {
                                let da = if cx >= *a0 && cx <= *a1 { 0.0 } else { (cx - (a0 + a1) * 0.5).abs() };
                                let db = if cx >= *b0 && cx <= *b1 { 0.0 } else { (cx - (b0 + b1) * 0.5).abs() };
                                da.total_cmp(&db)
                            })
                            .map(|(idx, _)| idx)
                            .unwrap_or(0);
                        f.column_index = Some(best_col);
                        col_buckets[best_col].push(f);
                    }

                    for mut bucket in col_buckets {
                        bucket.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]).then_with(|| a.bbox[0].total_cmp(&b.bbox[0])));
                        ordered.extend(bucket);
                    }
                }
            }
        }
    }

    (ordered, max_cols)
}

fn bbox_overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    let x_overlap = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let y_overlap = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    x_overlap > 1.0 && y_overlap > 1.0
}

fn should_merge_lines(
    prev: &PositionedFragment,
    prev_type: BlockType,
    curr: &PositionedFragment,
    curr_type: BlockType,
    median_size: f32,
) -> bool {
    if prev.column_index != curr.column_index {
        return false;
    }
    if matches!(
        prev_type,
        BlockType::Title | BlockType::Heading | BlockType::Subheading | BlockType::Header | BlockType::Footer
    ) || matches!(
        curr_type,
        BlockType::Title | BlockType::Heading | BlockType::Subheading | BlockType::Header | BlockType::Footer
    ) {
        return false;
    }
    // Never merge a new bullet/ordered list item into the previous block
    if curr_type == BlockType::ListItem {
        return false;
    }

    let line_h = (prev.bbox[3] - prev.bbox[1]).abs().max(median_size);
    let v_gap = curr.bbox[1] - prev.bbox[3];
    if v_gap > line_h * 0.72 || v_gap < -line_h * 0.5 {
        return false;
    }

    let prev_sz = prev.font.as_ref().and_then(|f| f.size_pt).unwrap_or(median_size);
    let curr_sz = curr.font.as_ref().and_then(|f| f.size_pt).unwrap_or(median_size);
    if (prev_sz - curr_sz).abs() > 1.2 {
        return false;
    }

    let prev_bold = prev.font.as_ref().map(|f| f.is_bold).unwrap_or(false);
    let curr_bold = curr.font.as_ref().map(|f| f.is_bold).unwrap_or(false);
    if prev_bold != curr_bold {
        return false;
    }

    // Wrapped continuation of a ListItem is typically indented >= the bullet's x0
    if prev_type == BlockType::ListItem {
        return curr.bbox[0] >= prev.bbox[0] - 4.0 && curr.bbox[0] <= prev.bbox[0] + 36.0;
    }

    // Paragraph line wrapping: left edge aligns within 14pt
    (curr.bbox[0] - prev.bbox[0]).abs() <= 14.0
}

/// Reconstructs the lossless page block tree with multi-column reading order, tables, images, and links.
pub fn reconstruct_page_layout(
    input: LayoutPageInput,
    start_reading_order: usize,
) -> LayoutPageOutput {
    let table_boxes: Vec<[f32; 4]> = input.tables.iter().map(|t| t.bbox).collect();

    // Filter out spans that belong inside detected tables
    let prose_spans: Vec<TextSpan> = input
        .spans
        .into_iter()
        .filter(|s| !center_in_any_bbox(s.bbox, &table_boxes))
        .collect();

    let median_size = compute_median_body_size(&prose_spans);
    let fragments = spans_to_line_fragments(prose_spans, median_size);
    let (ordered_frags, column_count) =
        order_fragments_multicolumn(fragments, input.width, median_size);

    // Estimate left edge of each column for list indentation calculation
    let mut col_left_xs: std::collections::HashMap<Option<usize>, f32> =
        std::collections::HashMap::new();
    for f in &ordered_frags {
        col_left_xs
            .entry(f.column_index)
            .and_modify(|x| *x = x.min(f.bbox[0]))
            .or_insert(f.bbox[0]);
    }

    // Classify lines and merge wrapped paragraphs / list continuations
    struct FlatUnit {
        block_type: BlockType,
        heading_level: Option<u8>,
        list_level: Option<u8>,
        list_marker: Option<String>,
        frag: PositionedFragment,
    }

    let mut units: Vec<FlatUnit> = Vec::new();
    for (idx, frag) in ordered_frags.into_iter().enumerate() {
        let col_left = *col_left_xs.get(&frag.column_index).unwrap_or(&frag.bbox[0]);
        let ctx = ClassificationContext {
            median_body_size: median_size,
            page_height: input.height,
            page_number: input.page_number,
            block_index_on_page: idx,
            column_left_x: col_left,
        };
        let (btype, hlevel, list_info) =
            classify_block(&frag.text, frag.bbox, frag.font.as_ref(), &ctx);

        if let Some(prev) = units.last_mut() {
            if should_merge_lines(&prev.frag, prev.block_type, &frag, btype, median_size) {
                if !prev.frag.text.ends_with(char::is_whitespace)
                    && !frag.text.starts_with(char::is_whitespace)
                {
                    // Preserve hyphenation if no space before, otherwise join wrapped line with space
                    if prev.frag.text.ends_with('-') {
                        prev.frag.text.push('\n');
                    } else {
                        prev.frag.text.push(' ');
                    }
                }
                prev.frag.text.push_str(&frag.text);
                prev.frag.bbox = [
                    prev.frag.bbox[0].min(frag.bbox[0]),
                    prev.frag.bbox[1].min(frag.bbox[1]),
                    prev.frag.bbox[2].max(frag.bbox[2]),
                    prev.frag.bbox[3].max(frag.bbox[3]),
                ];
                prev.frag.spans.extend(frag.spans);
                continue;
            }
        }

        units.push(FlatUnit {
            block_type: btype,
            heading_level: hlevel,
            list_level: list_info.as_ref().map(|l| l.indent_level),
            list_marker: list_info.map(|l| l.marker),
            frag,
        });
    }

    // Convert text units, tables, and images into Flat RawBlocks, then insert tables/images at Y/column position
    let mut flat_blocks: Vec<RawBlock> = Vec::new();
    let mut all_links = input.explicit_links.clone();

    for (i, u) in units.into_iter().enumerate() {
        let mut block_links = extract_inline_links(&u.frag.text, input.page_number, u.frag.bbox);
        for s in &u.frag.spans {
            if let Some(url) = &s.link_url {
                block_links.push(ExtractedLink {
                    anchor_text: s.text.clone(),
                    url: url.clone(),
                    link_type: classify_link(url),
                    page_number: input.page_number,
                    bbox: s.bbox,
                });
            }
        }
        for el in &input.explicit_links {
            if bbox_overlaps(u.frag.bbox, el.bbox) {
                let mut linked = el.clone();
                if linked.anchor_text.is_empty() {
                    linked.anchor_text = u.frag.text.clone();
                }
                block_links.push(linked);
            }
        }
        let block_links = dedupe_links(block_links);
        all_links.extend(block_links.clone());

        // Re-check list marker if needed
        let (list_level, list_marker) = if u.block_type == BlockType::ListItem {
            (u.list_level, u.list_marker)
        } else if let Some(li) = detect_list_marker(&u.frag.text, u.frag.bbox[0], u.frag.bbox[0]) {
            (Some(li.indent_level), Some(li.marker))
        } else {
            (None, None)
        };

        flat_blocks.push(RawBlock {
            id: format!("p{}_b{}", input.page_number, i + 1),
            block_type: u.block_type,
            text: u.frag.text,
            bbox: u.frag.bbox,
            page_number: input.page_number,
            reading_order: 0,
            column_index: u.frag.column_index,
            heading_level: u.heading_level,
            list_level,
            list_marker,
            font: u.frag.font,
            spans: u.frag.spans,
            table: None,
            image: None,
            links: block_links,
            children: Vec::new(),
        });
    }

    // Insert table blocks in reading position
    for table in input.tables {
        let mut ttext = String::new();
        for row in &table.rows {
            if !ttext.is_empty() {
                ttext.push('\n');
            }
            ttext.push_str(&row.join(" | "));
        }
        let tlinks: Vec<ExtractedLink> = table.cells.iter().flat_map(|c| c.links.clone()).collect();
        all_links.extend(tlinks.clone());
        let tbl_block = RawBlock {
            id: table.id.clone(),
            block_type: BlockType::Table,
            text: ttext,
            bbox: table.bbox,
            page_number: input.page_number,
            reading_order: 0,
            column_index: None,
            heading_level: None,
            list_level: None,
            list_marker: None,
            font: None,
            spans: Vec::new(),
            table: Some(table),
            image: None,
            links: dedupe_links(tlinks),
            children: Vec::new(),
        };
        insert_block_by_y(&mut flat_blocks, tbl_block);
    }

    // Insert image blocks in reading position
    for img in input.images {
        let img_text = img
            .ocr_text
            .clone()
            .or_else(|| img.alt_text.clone())
            .unwrap_or_default();
        if !img_text.is_empty() {
            all_links.extend(extract_inline_links(&img_text, input.page_number, img.bbox));
        }
        let img_block = RawBlock {
            id: img.id.clone(),
            block_type: BlockType::Image,
            text: img_text,
            bbox: img.bbox,
            page_number: input.page_number,
            reading_order: 0,
            column_index: None,
            heading_level: None,
            list_level: None,
            list_marker: None,
            font: None,
            spans: Vec::new(),
            table: None,
            image: Some(img),
            links: Vec::new(),
            children: Vec::new(),
        };
        insert_block_by_y(&mut flat_blocks, img_block);
    }

    // Add standalone link blocks for any explicit annotation link not already attached to a text/table block
    let attached_urls: HashSet<String> = flat_blocks
        .iter()
        .flat_map(|b| b.links.iter().map(|l| l.url.to_ascii_lowercase()))
        .collect();
    for (idx, link) in input.explicit_links.iter().enumerate() {
        if !attached_urls.contains(&link.url.to_ascii_lowercase()) && !link.url.is_empty() {
            let display = if link.anchor_text.is_empty() {
                link.url.clone()
            } else {
                link.anchor_text.clone()
            };
            let link_block = RawBlock {
                id: format!("p{}_lnk{}", input.page_number, idx + 1),
                block_type: BlockType::Link,
                text: display,
                bbox: link.bbox,
                page_number: input.page_number,
                reading_order: 0,
                column_index: None,
                heading_level: None,
                list_level: None,
                list_marker: None,
                font: None,
                spans: Vec::new(),
                table: None,
                image: None,
                links: vec![link.clone()],
                children: Vec::new(),
            };
            insert_block_by_y(&mut flat_blocks, link_block);
        }
    }

    // Build hierarchical tree (Headings -> Subheadings/Paragraphs/ListItems/Tables/Images; nested ListItems)
    let mut tree = build_block_tree(flat_blocks);
    let mut order = start_reading_order;
    assign_reading_order(&mut tree, &mut order);

    LayoutPageOutput {
        blocks: tree,
        column_count,
        all_page_links: dedupe_links(all_links),
        next_reading_order: order,
    }
}

fn insert_block_by_y(blocks: &mut Vec<RawBlock>, item: RawBlock) {
    let target_y = item.bbox[1];
    let pos = blocks
        .iter()
        .position(|b| b.bbox[1] > target_y + 2.0)
        .unwrap_or(blocks.len());
    blocks.insert(pos, item);
}

/// Groups flat reading-order blocks into a clean structural tree without duplicating or dropping any block.
pub fn build_block_tree(flat: Vec<RawBlock>) -> Vec<RawBlock> {
    let mut roots: Vec<RawBlock> = Vec::new();
    let mut current_heading_idx: Option<usize> = None;

    for block in flat {
        match block.block_type {
            BlockType::Header | BlockType::Footer | BlockType::Title => {
                if block.block_type == BlockType::Footer {
                    current_heading_idx = None;
                }
                roots.push(block);
            }
            BlockType::Heading => {
                roots.push(block);
                current_heading_idx = Some(roots.len() - 1);
            }
            BlockType::ListItem => {
                let target_vec = if let Some(h_idx) = current_heading_idx {
                    &mut roots[h_idx].children
                } else {
                    &mut roots
                };
                // Nest deeper list items under the previous ListItem if list_level is strictly greater
                if let Some(level) = block.list_level {
                    if let Some(last) = target_vec.last_mut() {
                        if last.block_type == BlockType::ListItem
                            && level > last.list_level.unwrap_or(0)
                        {
                            last.children.push(block);
                            continue;
                        }
                    }
                }
                target_vec.push(block);
            }
            _ => {
                if let Some(h_idx) = current_heading_idx {
                    roots[h_idx].children.push(block);
                } else {
                    roots.push(block);
                }
            }
        }
    }

    roots
}

pub fn assign_reading_order(blocks: &mut [RawBlock], counter: &mut usize) {
    for b in blocks.iter_mut() {
        b.reading_order = *counter;
        *counter += 1;
        assign_reading_order(&mut b.children, counter);
    }
}

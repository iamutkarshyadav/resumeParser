use std::collections::HashSet;

use crate::extractors::hierarchy::{detect_list_marker, is_known_section_heading};
use crate::extractors::links::{dedupe_links, extract_inline_links};
use crate::schemas::{ExtractedTable, TableCell, TableDetectionMethod, TextSpan};

#[derive(Debug, Clone, Copy)]
pub struct LineSegment {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

#[derive(Debug, Clone)]
pub struct BorderedTableCandidate {
    pub bbox: [f32; 4],
    pub col_bounds: Vec<f32>,
    pub row_bounds: Vec<f32>,
}

/// Detects bordered table grids from PDF vector rectangles/lines.
pub fn detect_vector_table_grids(segments: &[LineSegment]) -> Vec<BorderedTableCandidate> {
    let mut horizontals: Vec<LineSegment> = Vec::new();
    let mut verticals: Vec<LineSegment> = Vec::new();

    for seg in segments {
        let dx = (seg.x1 - seg.x0).abs();
        let dy = (seg.y1 - seg.y0).abs();
        if dy <= 2.5 && dx >= 20.0 {
            horizontals.push(LineSegment {
                x0: seg.x0.min(seg.x1),
                y0: (seg.y0 + seg.y1) * 0.5,
                x1: seg.x0.max(seg.x1),
                y1: (seg.y0 + seg.y1) * 0.5,
            });
        } else if dx <= 2.5 && dy >= 12.0 {
            verticals.push(LineSegment {
                x0: (seg.x0 + seg.x1) * 0.5,
                y0: seg.y0.min(seg.y1),
                x1: (seg.x0 + seg.x1) * 0.5,
                y1: seg.y0.max(seg.y1),
            });
        }
    }

    if horizontals.len() < 3 || verticals.len() < 3 {
        return Vec::new();
    }

    let row_ys = cluster_coords(horizontals.iter().map(|h| h.y0).collect(), 3.0);
    let col_xs = cluster_coords(verticals.iter().map(|v| v.x0).collect(), 3.0);

    if row_ys.len() < 3 || col_xs.len() < 3 {
        return Vec::new();
    }

    let vx_min = col_xs[0] - 4.0;
    let vx_max = *col_xs.last().unwrap() + 4.0;
    let filtered_horizontals: Vec<f32> = horizontals
        .iter()
        .filter(|h| h.x1 >= vx_min && h.x0 <= vx_max)
        .map(|h| h.y0)
        .collect();
    let row_ys = cluster_coords(filtered_horizontals, 3.0);
    if row_ys.len() < 3 {
        return Vec::new();
    }

    let hy_min = row_ys[0] - 4.0;
    let hy_max = *row_ys.last().unwrap() + 4.0;
    let filtered_verticals: Vec<f32> = verticals
        .iter()
        .filter(|v| v.y1 >= hy_min && v.y0 <= hy_max)
        .map(|v| v.x0)
        .collect();
    let col_xs = cluster_coords(filtered_verticals, 3.0);
    if col_xs.len() < 3 {
        return Vec::new();
    }

    let x0 = col_xs[0];
    let x1 = *col_xs.last().unwrap();
    let y0 = row_ys[0];
    let y1 = *row_ys.last().unwrap();

    if (x1 - x0) < 60.0 || (y1 - y0) < 24.0 {
        return Vec::new();
    }

    vec![BorderedTableCandidate {
        bbox: [x0, y0, x1, y1],
        col_bounds: col_xs,
        row_bounds: row_ys,
    }]
}

fn cluster_coords(mut vals: Vec<f32>, tol: f32) -> Vec<f32> {
    if vals.is_empty() {
        return Vec::new();
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mut clusters: Vec<Vec<f32>> = Vec::new();
    for v in vals {
        if let Some(last) = clusters.last_mut() {
            let avg = last.iter().sum::<f32>() / last.len() as f32;
            if (v - avg).abs() <= tol {
                last.push(v);
                continue;
            }
        }
        clusters.push(vec![v]);
    }
    clusters
        .into_iter()
        .map(|c| c.iter().sum::<f32>() / c.len() as f32)
        .collect()
}

/// Builds an `ExtractedTable` from a bordered grid and the page's text spans.
pub fn build_table_from_grid(
    table_id: String,
    page_number: usize,
    grid: &BorderedTableCandidate,
    spans: &[TextSpan],
) -> Option<ExtractedTable> {
    let row_count = grid.row_bounds.len().saturating_sub(1);
    let col_count = grid.col_bounds.len().saturating_sub(1);
    if row_count < 2 || col_count < 2 {
        return None;
    }

    let mut rows = vec![vec![String::new(); col_count]; row_count];
    let mut cells = Vec::new();
    let mut non_empty_cells = 0usize;

    for r in 0..row_count {
        let ry0 = grid.row_bounds[r];
        let ry1 = grid.row_bounds[r + 1];
        for c in 0..col_count {
            let cx0 = grid.col_bounds[c];
            let cx1 = grid.col_bounds[c + 1];

            let mut cell_spans: Vec<&TextSpan> = spans
                .iter()
                .filter(|s| {
                    let sx = (s.bbox[0] + s.bbox[2]) * 0.5;
                    let sy = (s.bbox[1] + s.bbox[3]) * 0.5;
                    sx >= cx0 - 2.0 && sx <= cx1 + 2.0 && sy >= ry0 - 2.0 && sy <= ry1 + 2.0
                })
                .collect();

            cell_spans.sort_by(|a, b| {
                let ya = (a.bbox[1] + a.bbox[3]) * 0.5;
                let yb = (b.bbox[1] + b.bbox[3]) * 0.5;
                if (ya - yb).abs() <= 4.0 {
                    a.bbox[0].total_cmp(&b.bbox[0])
                } else {
                    ya.total_cmp(&yb)
                }
            });

            let cell_text = join_cell_spans(&cell_spans);
            if !cell_text.is_empty() {
                non_empty_cells += 1;
            }
            rows[r][c] = cell_text.clone();
            let mut links = extract_inline_links(&cell_text, page_number, [cx0, ry0, cx1, ry1]);
            for s in &cell_spans {
                if let Some(url) = &s.link_url {
                    links.push(crate::schemas::ExtractedLink {
                        anchor_text: s.text.clone(),
                        url: url.clone(),
                        link_type: crate::extractors::links::classify_link(url),
                        page_number,
                        bbox: s.bbox,
                    });
                }
            }

            cells.push(TableCell {
                row: r,
                col: c,
                row_span: 1,
                col_span: 1,
                text: cell_text,
                is_header: r == 0,
                bbox: [cx0, ry0, cx1, ry1],
                links: dedupe_links(links),
            });
        }
    }

    if non_empty_cells < 2 {
        return None;
    }

    let headers = rows.first().cloned().unwrap_or_default();
    Some(ExtractedTable {
        id: table_id,
        page_number,
        bbox: grid.bbox,
        detection_method: TableDetectionMethod::PdfVectorGrid,
        has_borders: true,
        row_count,
        col_count,
        headers,
        rows,
        cells,
    })
}

fn join_cell_spans(spans: &[&TextSpan]) -> String {
    if spans.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut prev_y: Option<f32> = None;
    let mut prev_x1: Option<f32> = None;

    for s in spans {
        let cy = (s.bbox[1] + s.bbox[3]) * 0.5;
        if let (Some(py), Some(px1)) = (prev_y, prev_x1) {
            if (cy - py).abs() > 5.0 {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            } else if s.bbox[0] - px1 > 1.8 && !out.ends_with(' ') && !s.text.starts_with(' ') {
                out.push(' ');
            }
        }
        out.push_str(&s.text);
        prev_y = Some(cy);
        prev_x1 = Some(s.bbox[2]);
    }
    out.trim().to_string()
}

/// Detects borderless tables from spatially aligned multi-cell rows.
/// A row must contain >= 2 horizontally separated cells (`gap >= 18pt`),
/// and >= 2 consecutive rows must align on consistent column X-intervals.
pub fn detect_borderless_tables(
    page_number: usize,
    spans: &[TextSpan],
    excluded_bboxes: &[[f32; 4]],
    start_index: usize,
) -> Vec<ExtractedTable> {
    let available: Vec<&TextSpan> = spans
        .iter()
        .filter(|s| {
            let cx = (s.bbox[0] + s.bbox[2]) * 0.5;
            let cy = (s.bbox[1] + s.bbox[3]) * 0.5;
            !excluded_bboxes
                .iter()
                .any(|b| cx >= b[0] && cx <= b[2] && cy >= b[1] && cy <= b[3])
        })
        .collect();

    if available.len() < 4 {
        return Vec::new();
    }

    // Group spans into Y-lines
    let mut sorted = available;
    sorted.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));

    let mut y_lines: Vec<Vec<&TextSpan>> = Vec::new();
    for s in sorted {
        let sy = (s.bbox[1] + s.bbox[3]) * 0.5;
        if let Some(last_line) = y_lines.last_mut() {
            let ly = (last_line[0].bbox[1] + last_line[0].bbox[3]) * 0.5;
            if (sy - ly).abs() <= 4.5 {
                last_line.push(s);
                continue;
            }
        }
        y_lines.push(vec![s]);
    }

    // Split each Y-line into horizontal cell chunks separated by >= 18pt
    #[derive(Clone)]
    struct RowChunk {
        text: String,
        bbox: [f32; 4],
        links: Vec<crate::schemas::ExtractedLink>,
    }

    struct CandidateRow {
        y0: f32,
        y1: f32,
        chunks: Vec<RowChunk>,
    }

    let mut rows: Vec<CandidateRow> = Vec::new();
    for mut line in y_lines {
        line.sort_by(|a, b| a.bbox[0].total_cmp(&b.bbox[0]));
        let mut chunks: Vec<Vec<&TextSpan>> = Vec::new();
        for s in line {
            if let Some(last) = chunks.last_mut() {
                let prev_x1 = last.last().unwrap().bbox[2];
                if s.bbox[0] - prev_x1 < 18.0 {
                    last.push(s);
                    continue;
                }
            }
            chunks.push(vec![s]);
        }

        let row_chunks: Vec<RowChunk> = chunks
            .into_iter()
            .filter_map(|c| {
                let text = join_cell_spans(&c);
                if text.is_empty() {
                    return None;
                }
                let x0 = c.iter().map(|s| s.bbox[0]).fold(f32::INFINITY, f32::min);
                let y0 = c.iter().map(|s| s.bbox[1]).fold(f32::INFINITY, f32::min);
                let x1 = c.iter().map(|s| s.bbox[2]).fold(f32::NEG_INFINITY, f32::max);
                let y1 = c.iter().map(|s| s.bbox[3]).fold(f32::NEG_INFINITY, f32::max);
                let mut links = extract_inline_links(&text, page_number, [x0, y0, x1, y1]);
                for s in &c {
                    if let Some(url) = &s.link_url {
                        links.push(crate::schemas::ExtractedLink {
                            anchor_text: s.text.clone(),
                            url: url.clone(),
                            link_type: crate::extractors::links::classify_link(url),
                            page_number,
                            bbox: s.bbox,
                        });
                    }
                }
                Some(RowChunk {
                    text,
                    bbox: [x0, y0, x1, y1],
                    links: dedupe_links(links),
                })
            })
            .collect();

        if !row_chunks.is_empty() {
            let y0 = row_chunks.iter().map(|c| c.bbox[1]).fold(f32::INFINITY, f32::min);
            let y1 = row_chunks.iter().map(|c| c.bbox[3]).fold(f32::NEG_INFINITY, f32::max);
            rows.push(CandidateRow {
                y0,
                y1,
                chunks: row_chunks,
            });
        }
    }

    // Find runs of >= 2 consecutive rows that have >= 2 chunks AND aligned column x0 positions,
    // while avoiding false positives on 2-column resume prose (where one column has long sentences).
    let mut tables = Vec::new();
    let mut i = 0;
    let mut table_seq = start_index;

    while i < rows.len() {
        let row_is_prose_or_heading = |r: &CandidateRow| -> bool {
            r.chunks.iter().any(|c| {
                is_known_section_heading(&c.text)
                    || detect_list_marker(&c.text, c.bbox[0], c.bbox[0]).is_some()
            })
        };

        if rows[i].chunks.len() < 2 || row_is_prose_or_heading(&rows[i]) {
            i += 1;
            continue;
        }

        // Require either >= 3 columns or compact cell lengths to distinguish tables from 2-column prose
        let mut j = i + 1;
        while j < rows.len() {
            let v_gap = rows[j].y0 - rows[j - 1].y1;
            if v_gap > 26.0 || rows[j].chunks.len() < 2 || row_is_prose_or_heading(&rows[j]) {
                break;
            }
            j += 1;
        }

        let slice = &rows[i..j];
        if slice.len() >= 2 {
            // Cluster column x0 coordinates across the candidate slice
            let mut col_xs: Vec<f32> = Vec::new();
            for r in slice {
                for ch in &r.chunks {
                    if !col_xs.iter().any(|&cx| (cx - ch.bbox[0]).abs() <= 16.0) {
                        col_xs.push(ch.bbox[0]);
                    }
                }
            }
            col_xs.sort_by(|a, b| a.total_cmp(b));

            let max_cols = slice.iter().map(|r| r.chunks.len()).max().unwrap_or(0);
            let total_chunks = slice.iter().map(|r| r.chunks.len()).sum::<usize>().max(1);
            let avg_chunk_len: f32 = slice
                .iter()
                .flat_map(|r| r.chunks.iter())
                .map(|c| c.text.len() as f32)
                .sum::<f32>()
                / total_chunks as f32;
            let max_chunk_len = slice
                .iter()
                .flat_map(|r| r.chunks.iter())
                .map(|c| c.text.len())
                .max()
                .unwrap_or(0);

            // Heuristic: accept if >= 3 columns with tabular cells, OR 2-column compact key-value rows
            let looks_tabular = col_xs.len() >= 2
                && col_xs.len() <= max_cols + 1
                && ((col_xs.len() >= 3 && avg_chunk_len <= 55.0)
                    || (slice.len() >= 3 && avg_chunk_len <= 28.0 && max_chunk_len <= 42));

            if looks_tabular {
                let col_count = col_xs.len();
                let row_count = slice.len();
                let mut grid_rows = vec![vec![String::new(); col_count]; row_count];
                let mut cells = Vec::new();
                let mut used_cells = HashSet::new();

                for (r_idx, r) in slice.iter().enumerate() {
                    for ch in &r.chunks {
                        let col_idx = col_xs
                            .iter()
                            .enumerate()
                            .min_by(|(_, a), (_, b)| {
                                ((*a - ch.bbox[0]).abs()).total_cmp(&((*b - ch.bbox[0]).abs()))
                            })
                            .map(|(idx, _)| idx)
                            .unwrap_or(0);

                        if !grid_rows[r_idx][col_idx].is_empty() {
                            grid_rows[r_idx][col_idx].push(' ');
                        }
                        grid_rows[r_idx][col_idx].push_str(&ch.text);
                        used_cells.insert((r_idx, col_idx));

                        cells.push(TableCell {
                            row: r_idx,
                            col: col_idx,
                            row_span: 1,
                            col_span: 1,
                            text: ch.text.clone(),
                            is_header: r_idx == 0,
                            bbox: ch.bbox,
                            links: ch.links.clone(),
                        });
                    }
                }

                // Fill empty cells so `cells` covers the full 2D matrix
                for r_idx in 0..row_count {
                    for c_idx in 0..col_count {
                        if !used_cells.contains(&(r_idx, c_idx)) {
                            cells.push(TableCell {
                                row: r_idx,
                                col: c_idx,
                                row_span: 1,
                                col_span: 1,
                                text: String::new(),
                                is_header: r_idx == 0,
                                bbox: [col_xs[c_idx], slice[r_idx].y0, col_xs[c_idx] + 20.0, slice[r_idx].y1],
                                links: Vec::new(),
                            });
                        }
                    }
                }
                cells.sort_by_key(|c| (c.row, c.col));

                let x0 = slice.iter().flat_map(|r| r.chunks.iter()).map(|c| c.bbox[0]).fold(f32::INFINITY, f32::min);
                let y0 = slice.iter().map(|r| r.y0).fold(f32::INFINITY, f32::min);
                let x1 = slice.iter().flat_map(|r| r.chunks.iter()).map(|c| c.bbox[2]).fold(f32::NEG_INFINITY, f32::max);
                let y1 = slice.iter().map(|r| r.y1).fold(f32::NEG_INFINITY, f32::max);

                let headers = grid_rows.first().cloned().unwrap_or_default();
                table_seq += 1;
                tables.push(ExtractedTable {
                    id: format!("p{page_number}_t{table_seq}"),
                    page_number,
                    bbox: [x0, y0, x1, y1],
                    detection_method: TableDetectionMethod::SpatialAlignment,
                    has_borders: false,
                    row_count,
                    col_count,
                    headers,
                    rows: grid_rows,
                    cells,
                });
            }
        }
        i = j;
    }

    tables
}

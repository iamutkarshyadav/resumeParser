use regex::Regex;
use std::sync::LazyLock;

use crate::schemas::{BlockType, FontMetadata};

static ORDERED_LIST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^(\d{1,3}[.)]|[a-zA-Z][.)]|\(\d{1,3}\))\s+"#).unwrap());

static PAGE_NUMBER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)^(?:page\s+\d+(?:\s+of\s+\d+)?|\d+\s*/\s*\d+|\d+)$"#).unwrap());

const BULLET_CHARS: &[char] = &[
    '•', '◦', '▪', '▫', '●', '○', '■', '□', '‣', '⁃', '∙', '➢', '➣', '➤', '➔', '→', '✓', '✔',
    '★', '☆', '◆', '◇', '–', '—', '-', '*', '+',
];

const KNOWN_SECTION_HEADINGS: &[&str] = &[
    "summary",
    "professional summary",
    "executive summary",
    "profile",
    "about",
    "about me",
    "objective",
    "career objective",
    "experience",
    "work experience",
    "professional experience",
    "employment",
    "employment history",
    "career history",
    "internships",
    "education",
    "academic background",
    "qualifications",
    "skills",
    "technical skills",
    "core competencies",
    "competencies",
    "technologies",
    "tools & technologies",
    "projects",
    "key projects",
    "personal projects",
    "selected projects",
    "certifications",
    "certificates",
    "licenses",
    "licenses & certifications",
    "publications",
    "papers",
    "research",
    "awards",
    "honors",
    "honors & awards",
    "achievements",
    "languages",
    "volunteer",
    "volunteering",
    "interests",
    "references",
    "patents",
    "leadership",
    "activities",
    "extracurricular activities",
    "coursework",
];

#[derive(Debug, Clone)]
pub struct ListDetection {
    pub marker: String,
    pub indent_level: u8,
}

/// Detects a leading bullet or ordered-list marker WITHOUT altering the verbatim text.
pub fn detect_list_marker(text: &str, x0: f32, column_left_x: f32) -> Option<ListDetection> {
    let trimmed_start = text.trim_start();
    if trimmed_start.is_empty() {
        return None;
    }

    let leading_spaces = text.len().saturating_sub(trimmed_start.len());
    let indent_px = (x0 - column_left_x).max(0.0);
    let indent_level = ((indent_px / 16.0).floor() as u8).max((leading_spaces / 2) as u8).min(6);

    let first_char = trimmed_start.chars().next()?;
    if BULLET_CHARS.contains(&first_char) {
        let rest = &trimmed_start[first_char.len_utf8()..];
        // Avoid misclassifying negative numbers or date ranges starting with '-' unless followed by whitespace or bullet symbol.
        let is_unicode_bullet = !matches!(first_char, '-' | '*' | '+' | '–' | '—');
        if is_unicode_bullet || rest.starts_with(char::is_whitespace) {
            return Some(ListDetection {
                marker: first_char.to_string(),
                indent_level,
            });
        }
    }

    if let Some(caps) = ORDERED_LIST_RE.captures(trimmed_start) {
        if let Some(m) = caps.get(1) {
            // Avoid classifying "2020 - 2024" or "1.0" as list marker; require no immediate digit after '.'
            return Some(ListDetection {
                marker: m.as_str().to_string(),
                indent_level,
            });
        }
    }

    None
}

pub fn is_known_section_heading(text: &str) -> bool {
    let normalized = text
        .trim()
        .trim_end_matches(':')
        .trim()
        .to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 60 {
        return false;
    }
    KNOWN_SECTION_HEADINGS.contains(&normalized.as_str())
}

pub fn looks_all_caps_heading(text: &str) -> bool {
    let trimmed = text.trim().trim_end_matches(':').trim();
    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_count < 3 || trimmed.len() > 60 || trimmed.split_whitespace().count() > 6 {
        return false;
    }
    trimmed
        .chars()
        .filter(|c| c.is_alphabetic())
        .all(|c| c.is_uppercase())
}

#[derive(Debug, Clone)]
pub struct ClassificationContext {
    pub median_body_size: f32,
    pub page_height: f32,
    pub page_number: usize,
    pub block_index_on_page: usize,
    pub column_left_x: f32,
}

pub fn classify_block(
    text: &str,
    bbox: [f32; 4],
    font: Option<&FontMetadata>,
    ctx: &ClassificationContext,
) -> (BlockType, Option<u8>, Option<ListDetection>) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return (BlockType::Paragraph, None, None);
    }

    let font_size = font.and_then(|f| f.size_pt).unwrap_or(ctx.median_body_size);
    let is_bold = font.map(|f| f.is_bold).unwrap_or(false);
    let size_ratio = if ctx.median_body_size > 0.1 {
        font_size / ctx.median_body_size
    } else {
        1.0
    };

    // Margin header / footer detection
    let in_top_margin = ctx.page_height > 0.0 && bbox[1] < ctx.page_height * 0.045;
    let in_bottom_margin = ctx.page_height > 0.0 && bbox[3] > ctx.page_height * 0.945;
    if in_bottom_margin && (PAGE_NUMBER_RE.is_match(trimmed) || size_ratio <= 0.95) {
        return (BlockType::Footer, None, None);
    }
    if in_top_margin && ctx.page_number > 1 && size_ratio <= 0.98 && trimmed.len() < 80 {
        return (BlockType::Header, None, None);
    }

    // List item detection takes priority over heading unless it's clearly a numbered section heading
    if let Some(list_info) = detect_list_marker(text, bbox[0], ctx.column_left_x) {
        return (BlockType::ListItem, None, Some(list_info));
    }

    let word_count = trimmed.split_whitespace().count();
    let single_lineish = word_count <= 10 && trimmed.len() <= 90 && !trimmed.ends_with('.');

    // Page 1 primary title (candidate's name)
    if ctx.page_number == 1
        && ctx.block_index_on_page <= 2
        && (size_ratio >= 1.45 || (size_ratio >= 1.25 && is_bold && word_count <= 5))
        && !is_known_section_heading(trimmed)
    {
        return (BlockType::Title, Some(1), None);
    }

    // Major section heading
    if is_known_section_heading(trimmed)
        || (single_lineish && (size_ratio >= 1.18 || (is_bold && looks_all_caps_heading(trimmed))))
        || (single_lineish && looks_all_caps_heading(trimmed) && !trimmed.contains('@'))
    {
        return (BlockType::Heading, Some(2), None);
    }

    // Subheading (job role/company header, project title, degree line, skill category header)
    if single_lineish
        && ((is_bold && size_ratio >= 0.98 && word_count <= 12 && !trimmed.contains('@'))
            || (size_ratio >= 1.07 && word_count <= 10))
    {
        return (BlockType::Subheading, Some(3), None);
    }

    (BlockType::Paragraph, None, None)
}

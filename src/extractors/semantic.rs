use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

use crate::extractors::links::dedupe_links;
use crate::schemas::{
    AwardEntry, BlockType, ContactInfo, CredentialEntry, EducationEntry, ExperienceEntry,
    ParsedResume, ProjectEntry, PublicationEntry, RawBlock, RawDocument, SkillCategory,
    SkillsSection, UnclassifiedSection,
};

static EMAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}\b"#).unwrap());

static PHONE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:\+?\d{1,3}[\s.\-]?)?(?:\(\d{2,4}\)|\d{2,4})[\s.\-]?\d{3,4}[\s.\-]?\d{3,4}"#)
        .unwrap()
});

static DATE_RANGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b((?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\s+\d{4}|\d{1,2}/\d{4}|\d{4})\s*(?:[-–—]|to)\s*((?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\s+\d{4}|\d{1,2}/\d{4}|\d{4}|present|current|now)\b"#).unwrap()
});

static SINGLE_YEAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\b(19|20)\d{2}\b"#).unwrap());

static GPA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\b(?:GPA|CGPA)\s*[:\-]?\s*(\d\.\d{1,2}(?:\s*/\s*\d+(?:\.\d+)?)?)"#).unwrap());

static DEGREE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(Ph\.?D\.?|Doctor of Philosophy|M\.?S\.?|M\.?Sc\.?|Master of [A-Za-z &]+|M\.?B\.?A\.?|B\.?S\.?|B\.?Sc\.?|B\.?Tech\.?|B\.?E\.?|Bachelor of [A-Za-z &]+|Associate of [A-Za-z &]+)\b"#).unwrap()
});

static LOCATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b([A-Z][a-zA-Z.\s]{1,25},\s*(?:[A-Z]{2}|[A-Z][a-zA-Z\s]{2,20}))\b"#).unwrap()
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    Summary,
    Experience,
    Education,
    Skills,
    Projects,
    Certifications,
    Publications,
    Awards,
    Other,
}

fn classify_section_heading(heading: &str) -> SectionKind {
    let h = heading.trim().trim_end_matches(':').to_ascii_lowercase();
    if h.contains("summary")
        || h.contains("profile")
        || h.contains("objective")
        || h == "about"
        || h == "about me"
    {
        SectionKind::Summary
    } else if h.contains("experience")
        || h.contains("employment")
        || h.contains("career history")
        || h.contains("internship")
    {
        SectionKind::Experience
    } else if h.contains("education")
        || h.contains("academic")
        || h.contains("qualification")
    {
        SectionKind::Education
    } else if h.contains("skill")
        || h.contains("competenc")
        || h.contains("technolog")
        || h.contains("tech stack")
    {
        SectionKind::Skills
    } else if h.contains("project") || h.contains("open source") {
        SectionKind::Projects
    } else if h.contains("certif") || h.contains("license") || h.contains("credential") {
        SectionKind::Certifications
    } else if h.contains("publicat") || h.contains("paper") || h.contains("research") {
        SectionKind::Publications
    } else if h.contains("award") || h.contains("honor") || h.contains("achievement") {
        SectionKind::Awards
    } else {
        SectionKind::Other
    }
}

fn flatten_block_subtree<'a>(block: &'a RawBlock, out: &mut Vec<&'a RawBlock>) {
    out.push(block);
    for child in &block.children {
        flatten_block_subtree(child, out);
    }
}

fn collect_all_blocks(doc: &RawDocument) -> Vec<&RawBlock> {
    let mut out = Vec::new();
    for page in &doc.pages {
        for b in &page.blocks {
            flatten_block_subtree(b, &mut out);
        }
    }
    out
}

pub fn map_raw_to_parsed_resume(doc: &RawDocument) -> ParsedResume {
    let mut parsed = ParsedResume {
        tables: doc.all_tables.clone(),
        images: doc.all_images.clone(),
        ..Default::default()
    };

    let all_blocks = collect_all_blocks(doc);
    if all_blocks.is_empty() {
        return parsed;
    }

    // Separate pre-heading top blocks (header/title/contact) from sectioned blocks
    let mut first_heading_idx = all_blocks
        .iter()
        .position(|b| b.block_type == BlockType::Heading)
        .unwrap_or(all_blocks.len());

    // Extract contact info from top blocks (and fallback scan on page 1)
    let mut contact = ContactInfo::default();
    let mut emails_seen = HashSet::new();
    let mut phones_seen = HashSet::new();

    for b in &all_blocks[..first_heading_idx] {
        if matches!(
            b.block_type,
            BlockType::Header | BlockType::Footer | BlockType::Image | BlockType::Table
        ) {
            continue;
        }
        let text = b.text.trim();
        if text.is_empty() {
            continue;
        }
        contact.raw_header_lines.push(b.text.clone());

        if b.block_type == BlockType::Title {
            if contact.name.is_none() {
                contact.name = Some(text.to_string());
            }
        } else if contact.name.is_none()
            && b.page_number == 1
            && !text.contains('@')
            && !PHONE_RE.is_match(text)
            && !text.contains("http")
            && text.split_whitespace().count() <= 5
        {
            contact.name = Some(text.to_string());
        } else if contact.headline.is_none()
            && contact.name.is_some()
            && !text.contains('@')
            && !PHONE_RE.is_match(text)
            && !text.contains("http")
            && text.len() <= 90
            && !LOCATION_RE.is_match(text)
        {
            contact.headline = Some(text.to_string());
        }

        for m in EMAIL_RE.find_iter(text) {
            let e = m.as_str().to_string();
            if emails_seen.insert(e.to_ascii_lowercase()) {
                contact.emails.push(e);
            }
        }
        for m in PHONE_RE.find_iter(text) {
            let p = m.as_str().trim().to_string();
            let digit_count = p.chars().filter(|c| c.is_ascii_digit()).count();
            if digit_count >= 7 && digit_count <= 15 && phones_seen.insert(p.clone()) {
                contact.phones.push(p);
            }
        }
        if contact.location.is_none() {
            if let Some(m) = LOCATION_RE.find(text) {
                contact.location = Some(m.as_str().trim().to_string());
            }
        }
    }

    // Fallback scan for emails/phones anywhere in page 1 if top block didn't catch them
    for b in &all_blocks {
        if b.page_number > 1 {
            break;
        }
        for m in EMAIL_RE.find_iter(&b.text) {
            let e = m.as_str().to_string();
            if emails_seen.insert(e.to_ascii_lowercase()) {
                contact.emails.push(e);
            }
        }
        for m in PHONE_RE.find_iter(&b.text) {
            let p = m.as_str().trim().to_string();
            let digit_count = p.chars().filter(|c| c.is_ascii_digit()).count();
            if digit_count >= 7 && digit_count <= 15 && phones_seen.insert(p.clone()) {
                contact.phones.push(p);
            }
        }
    }

    contact.email = contact.emails.first().cloned();
    contact.phone = contact.phones.first().cloned();
    contact.links = dedupe_links(doc.all_links.clone());
    parsed.contact_info = contact;

    // Preserve any substantial pre-heading narrative blocks (that aren't pure contact/title) in unclassified_sections
    // if they look like an unlabelled summary/bio paragraph
    if first_heading_idx > 0 {
        let mut orphan_items = Vec::new();
        let mut orphan_ids = Vec::new();
        for b in &all_blocks[..first_heading_idx] {
            if b.block_type == BlockType::Paragraph && b.text.split_whitespace().count() >= 12 {
                orphan_items.push(b.text.clone());
                orphan_ids.push(b.id.clone());
            }
        }
        if !orphan_items.is_empty() && parsed.summary.is_none() {
            // Keep unlabelled top bio in summary if long, or unclassified if multiple
            if orphan_items.len() == 1 {
                parsed.summary = Some(orphan_items.join("\n"));
            } else {
                parsed.unclassified_sections.push(UnclassifiedSection {
                    heading: None,
                    page_number: 1,
                    raw_text: orphan_items.join("\n"),
                    items: orphan_items,
                    source_block_ids: orphan_ids,
                });
            }
        }
    }

    // Group remaining blocks by top-level Heading across pages
    if first_heading_idx >= all_blocks.len() {
        // Still preserve any trailing non-contact paragraphs in unclassified_sections so zero content is lost
        first_heading_idx = all_blocks.len();
    }

    struct SectionGroup<'a> {
        heading: String,
        page_number: usize,
        blocks: Vec<&'a RawBlock>,
    }

    let mut groups: Vec<SectionGroup<'_>> = Vec::new();
    for b in &all_blocks[first_heading_idx..] {
        if matches!(b.block_type, BlockType::Header | BlockType::Footer) {
            continue;
        }
        if b.block_type == BlockType::Heading {
            groups.push(SectionGroup {
                heading: b.text.clone(),
                page_number: b.page_number,
                blocks: Vec::new(),
            });
        } else if let Some(last) = groups.last_mut() {
            last.blocks.push(b);
        } else {
            groups.push(SectionGroup {
                heading: String::new(),
                page_number: b.page_number,
                blocks: vec![b],
            });
        }
    }

    for group in groups {
        let kind = classify_section_heading(&group.heading);
        match kind {
            SectionKind::Summary => {
                let text = group
                    .blocks
                    .iter()
                    .filter(|b| !matches!(b.block_type, BlockType::Image | BlockType::Table))
                    .map(|b| b.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.trim().is_empty() {
                    parsed.summary = Some(match parsed.summary.take() {
                        Some(prev) => format!("{prev}\n{text}"),
                        None => text,
                    });
                }
            }
            SectionKind::Experience => {
                parsed.experience.extend(parse_experience_blocks(&group.blocks));
            }
            SectionKind::Education => {
                parsed.education.extend(parse_education_blocks(&group.blocks));
            }
            SectionKind::Skills => {
                let sk = parse_skills_blocks(&group.blocks);
                parsed.skills.categories.extend(sk.categories);
                parsed.skills.raw_items.extend(sk.raw_items);
                parsed.skills.raw_text.extend(sk.raw_text);
            }
            SectionKind::Projects => {
                parsed.projects.extend(parse_project_blocks(&group.blocks));
            }
            SectionKind::Certifications => {
                parsed
                    .certifications
                    .extend(parse_certification_blocks(&group.blocks));
            }
            SectionKind::Publications => {
                parsed
                    .publications
                    .extend(parse_publication_blocks(&group.blocks));
            }
            SectionKind::Awards => {
                parsed.awards.extend(parse_award_blocks(&group.blocks));
            }
            SectionKind::Other => {
                let items: Vec<String> = group
                    .blocks
                    .iter()
                    .filter(|b| !b.text.trim().is_empty())
                    .map(|b| b.text.clone())
                    .collect();
                let source_block_ids: Vec<String> =
                    group.blocks.iter().map(|b| b.id.clone()).collect();
                let raw_text = items.join("\n");
                if !raw_text.trim().is_empty() || !group.heading.trim().is_empty() {
                    parsed.unclassified_sections.push(UnclassifiedSection {
                        heading: if group.heading.trim().is_empty() {
                            None
                        } else {
                            Some(group.heading)
                        },
                        page_number: group.page_number,
                        raw_text,
                        items,
                        source_block_ids,
                    });
                }
            }
        }
    }

    parsed
}

fn strip_bullet_prefix(s: &str) -> String {
    let t = s.trim();
    let trimmed = t.trim_start_matches(|c: char| {
        matches!(
            c,
            '•' | '◦' | '▪' | '▫' | '●' | '○' | '■' | '□' | '‣' | '⁃' | '∙' | '➢' | '➣' | '➤'
                | '-' | '*' | '–' | '—'
        )
    });
    trimmed.trim_start().to_string()
}

fn split_role_company_dates(line: &str) -> (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>) {
    let mut dates = None;
    let mut start_date = None;
    let mut end_date = None;
    let mut remainder = line.trim().to_string();

    if let Some(caps) = DATE_RANGE_RE.captures(line) {
        dates = caps.get(0).map(|m| m.as_str().trim().to_string());
        start_date = caps.get(1).map(|m| m.as_str().trim().to_string());
        end_date = caps.get(2).map(|m| m.as_str().trim().to_string());
        if let Some(m) = caps.get(0) {
            remainder = format!("{}{}", &line[..m.start()], &line[m.end()..])
                .trim()
                .trim_matches(|c: char| matches!(c, '|' | '—' | '–' | '-' | ','))
                .trim()
                .to_string();
        }
    }

    let mut location = None;
    if let Some(m) = LOCATION_RE.find(&remainder) {
        location = Some(m.as_str().trim().to_string());
    }

    // Split on common delimiters (" at ", " @ ", " | ", " — ", " – ", " - ", ", ")
    let parts: Vec<&str> = if remainder.contains('|') {
        remainder.split('|').map(str::trim).filter(|s| !s.is_empty()).collect()
    } else if remainder.contains(" — ") {
        remainder.split(" — ").map(str::trim).filter(|s| !s.is_empty()).collect()
    } else if remainder.contains(" – ") {
        remainder.split(" – ").map(str::trim).filter(|s| !s.is_empty()).collect()
    } else if remainder.contains(" - ") {
        remainder.split(" - ").map(str::trim).filter(|s| !s.is_empty()).collect()
    } else if remainder.contains(" at ") {
        remainder.splitn(2, " at ").map(str::trim).filter(|s| !s.is_empty()).collect()
    } else {
        vec![remainder.as_str()]
    };

    let (role, company) = match parts.len() {
        0 => (None, None),
        1 => (Some(parts[0].to_string()), None),
        _ => (Some(parts[0].to_string()), Some(parts[1].to_string())),
    };

    (role, company, dates, start_date, end_date, location)
}

fn parse_experience_blocks(blocks: &[&RawBlock]) -> Vec<ExperienceEntry> {
    let mut entries: Vec<ExperienceEntry> = Vec::new();

    for b in blocks {
        if matches!(b.block_type, BlockType::Image | BlockType::Table | BlockType::Link) {
            continue;
        }
        let text = b.text.trim();
        if text.is_empty() {
            continue;
        }

        let has_date_range = DATE_RANGE_RE.is_match(text);
        let is_entry_header = b.block_type == BlockType::Subheading
            || (b.block_type != BlockType::ListItem
                && (has_date_range || b.font.as_ref().map(|f| f.is_bold).unwrap_or(false))
                && text.len() <= 140);

        if is_entry_header {
            // Check if this is a secondary company/date line right after a role subheading without company/dates
            if let Some(last) = entries.last_mut() {
                if last.bullets.is_empty() && last.description.is_none() {
                    if last.dates.is_none() && has_date_range && text.len() <= 90 {
                        let (r, c, d, sd, ed, loc) = split_role_company_dates(text);
                        if last.company.is_none() {
                            last.company = c.or(r);
                        }
                        last.dates = d;
                        last.start_date = sd;
                        last.end_date = ed;
                        if last.location.is_none() {
                            last.location = loc;
                        }
                        last.links.extend(b.links.clone());
                        last.source_block_ids.push(b.id.clone());
                        continue;
                    }
                    if last.company.is_none()
                        && !has_date_range
                        && b.block_type != BlockType::Subheading
                        && text.split_whitespace().count() <= 8
                    {
                        last.company = Some(text.to_string());
                        if let Some(m) = LOCATION_RE.find(text) {
                            last.location = Some(m.as_str().trim().to_string());
                        }
                        last.source_block_ids.push(b.id.clone());
                        continue;
                    }
                }
            }

            let (role, company, dates, start_date, end_date, location) =
                split_role_company_dates(text);
            entries.push(ExperienceEntry {
                company,
                role,
                dates,
                start_date,
                end_date,
                location,
                description: None,
                bullets: Vec::new(),
                links: b.links.clone(),
                source_block_ids: vec![b.id.clone()],
            });
        } else {
            if entries.is_empty() {
                entries.push(ExperienceEntry::default());
            }
            let curr = entries.last_mut().unwrap();
            curr.links.extend(b.links.clone());
            curr.source_block_ids.push(b.id.clone());
            if b.block_type == BlockType::ListItem {
                curr.bullets.push(strip_bullet_prefix(text));
            } else if let Some(desc) = &mut curr.description {
                desc.push('\n');
                desc.push_str(text);
            } else {
                curr.description = Some(text.to_string());
            }
        }
    }

    entries
}

fn parse_education_blocks(blocks: &[&RawBlock]) -> Vec<EducationEntry> {
    let mut entries: Vec<EducationEntry> = Vec::new();

    for b in blocks {
        if matches!(b.block_type, BlockType::Image | BlockType::Table | BlockType::Link) {
            continue;
        }
        let text = b.text.trim();
        if text.is_empty() {
            continue;
        }

        let is_new = b.block_type == BlockType::Subheading
            || (b.block_type != BlockType::ListItem
                && (text.to_ascii_lowercase().contains("university")
                    || text.to_ascii_lowercase().contains("institute")
                    || text.to_ascii_lowercase().contains("college")
                    || text.to_ascii_lowercase().contains("school")
                    || DEGREE_RE.is_match(text))
                && entries.last().map(|e| e.degree.is_some() && e.institution.is_some()).unwrap_or(true));

        if is_new || entries.is_empty() {
            let mut e = EducationEntry::default();
            e.source_block_ids.push(b.id.clone());
            populate_edu_fields(&mut e, text);
            entries.push(e);
        } else {
            let last = entries.last_mut().unwrap();
            last.source_block_ids.push(b.id.clone());
            populate_edu_fields(last, text);
        }
    }

    entries
}

fn populate_edu_fields(e: &mut EducationEntry, text: &str) {
    if e.dates.is_none() {
        if let Some(m) = DATE_RANGE_RE.find(text) {
            e.dates = Some(m.as_str().trim().to_string());
        } else if let Some(m) = SINGLE_YEAR_RE.find(text) {
            e.dates = Some(m.as_str().to_string());
        }
    }
    if e.gpa.is_none() {
        if let Some(caps) = GPA_RE.captures(text) {
            e.gpa = caps.get(1).map(|m| m.as_str().trim().to_string());
        }
    }
    if e.location.is_none() {
        if let Some(m) = LOCATION_RE.find(text) {
            e.location = Some(m.as_str().trim().to_string());
        }
    }
    if e.degree.is_none() && DEGREE_RE.is_match(text) {
        e.degree = Some(text.to_string());
    } else if e.institution.is_none()
        && (text.to_ascii_lowercase().contains("university")
            || text.to_ascii_lowercase().contains("institute")
            || text.to_ascii_lowercase().contains("college")
            || text.to_ascii_lowercase().contains("school")
            || e.degree.is_none())
    {
        e.institution = Some(text.to_string());
    } else {
        e.details.push(strip_bullet_prefix(text));
    }
}

fn parse_skills_blocks(blocks: &[&RawBlock]) -> SkillsSection {
    let mut section = SkillsSection::default();

    for b in blocks {
        if matches!(b.block_type, BlockType::Image | BlockType::Table | BlockType::Link) {
            continue;
        }
        let text = b.text.trim();
        if text.is_empty() {
            continue;
        }
        section.raw_text.push(b.text.clone());

        let clean = strip_bullet_prefix(text);
        if let Some((cat, rest)) = clean.split_once(':') {
            let cat_trimmed = cat.trim();
            let rest_trimmed = rest.trim();
            if !cat_trimmed.is_empty() && cat_trimmed.len() <= 45 && !rest_trimmed.is_empty() {
                let items: Vec<String> = rest_trimmed
                    .split(|c| matches!(c, ',' | ';' | '|' | '•'))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                section.raw_items.extend(items.clone());
                section.categories.push(SkillCategory {
                    category: Some(cat_trimmed.to_string()),
                    items,
                    raw_text: b.text.clone(),
                });
                continue;
            }
        }

        let items: Vec<String> = clean
            .split(|c| matches!(c, ',' | ';' | '|' | '•'))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !items.is_empty() {
            section.raw_items.extend(items.clone());
            section.categories.push(SkillCategory {
                category: None,
                items,
                raw_text: b.text.clone(),
            });
        }
    }

    section
}

fn parse_project_blocks(blocks: &[&RawBlock]) -> Vec<ProjectEntry> {
    let mut projects: Vec<ProjectEntry> = Vec::new();
    for b in blocks {
        if matches!(b.block_type, BlockType::Image | BlockType::Table | BlockType::Link) {
            continue;
        }
        let text = b.text.trim();
        if text.is_empty() {
            continue;
        }

        let is_header = b.block_type == BlockType::Subheading
            || (b.block_type != BlockType::ListItem
                && (b.font.as_ref().map(|f| f.is_bold).unwrap_or(false)
                    || DATE_RANGE_RE.is_match(text)
                    || !b.links.is_empty())
                && text.len() <= 120);

        if is_header || projects.is_empty() {
            let (name, _c, dates, _, _, _) = split_role_company_dates(text);
            let url = b.links.first().map(|l| l.url.clone());
            projects.push(ProjectEntry {
                name: name.or_else(|| Some(text.to_string())),
                role: None,
                dates,
                url,
                description: None,
                bullets: Vec::new(),
                technologies: Vec::new(),
                source_block_ids: vec![b.id.clone()],
            });
        } else {
            let curr = projects.last_mut().unwrap();
            curr.source_block_ids.push(b.id.clone());
            if curr.url.is_none() {
                curr.url = b.links.first().map(|l| l.url.clone());
            }
            if b.block_type == BlockType::ListItem {
                curr.bullets.push(strip_bullet_prefix(text));
            } else if let Some(desc) = &mut curr.description {
                desc.push('\n');
                desc.push_str(text);
            } else {
                curr.description = Some(text.to_string());
            }
        }
    }
    projects
}

fn parse_certification_blocks(blocks: &[&RawBlock]) -> Vec<CredentialEntry> {
    blocks
        .iter()
        .filter(|b| !matches!(b.block_type, BlockType::Image | BlockType::Table | BlockType::Link))
        .filter(|b| !b.text.trim().is_empty())
        .map(|b| {
            let clean = strip_bullet_prefix(&b.text);
            let date = DATE_RANGE_RE
                .find(&clean)
                .or_else(|| SINGLE_YEAR_RE.find(&clean))
                .map(|m| m.as_str().to_string());
            CredentialEntry {
                name: clean.clone(),
                issuer: None,
                date,
                credential_id: None,
                url: b.links.first().map(|l| l.url.clone()),
                raw_text: b.text.clone(),
                source_block_ids: vec![b.id.clone()],
            }
        })
        .collect()
}

fn parse_publication_blocks(blocks: &[&RawBlock]) -> Vec<PublicationEntry> {
    blocks
        .iter()
        .filter(|b| !matches!(b.block_type, BlockType::Image | BlockType::Table | BlockType::Link))
        .filter(|b| !b.text.trim().is_empty())
        .map(|b| {
            let clean = strip_bullet_prefix(&b.text);
            let date = SINGLE_YEAR_RE.find(&clean).map(|m| m.as_str().to_string());
            PublicationEntry {
                title: clean.clone(),
                venue: None,
                date,
                authors: None,
                url: b.links.first().map(|l| l.url.clone()),
                raw_text: b.text.clone(),
                source_block_ids: vec![b.id.clone()],
            }
        })
        .collect()
}

fn parse_award_blocks(blocks: &[&RawBlock]) -> Vec<AwardEntry> {
    blocks
        .iter()
        .filter(|b| !matches!(b.block_type, BlockType::Image | BlockType::Table | BlockType::Link))
        .filter(|b| !b.text.trim().is_empty())
        .map(|b| {
            let clean = strip_bullet_prefix(&b.text);
            let date = SINGLE_YEAR_RE.find(&clean).map(|m| m.as_str().to_string());
            AwardEntry {
                title: clean.clone(),
                issuer: None,
                date,
                description: None,
                raw_text: b.text.clone(),
                source_block_ids: vec![b.id.clone()],
            }
        })
        .collect()
}

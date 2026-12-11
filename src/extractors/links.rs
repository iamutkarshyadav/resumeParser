use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

use crate::schemas::{ExtractedLink, LinkType};

static URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:mailto:[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}|tel:\+?[0-9().\-\s]{7,}|https?://[^\s<>"'\[\]{}|\\^`]+|www\.[^\s<>"'\[\]{}|\\^`]+)"#).unwrap()
});

static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}\b"#).unwrap()
});

static DOMAIN_LINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:linkedin\.com/in/[^\s,;)>]+|github\.com/[^\s,;)>]+|gitlab\.com/[^\s,;)>]+|bitbucket\.org/[^\s,;)>]+)"#).unwrap()
});

pub fn classify_link(url: &str) -> LinkType {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("mailto:") || (EMAIL_RE.is_match(&lower) && !lower.contains("://")) {
        LinkType::Mailto
    } else if lower.starts_with("tel:") {
        LinkType::Phone
    } else if lower.contains("linkedin.com") {
        LinkType::LinkedIn
    } else if lower.contains("github.com") {
        LinkType::GitHub
    } else if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.") {
        // Common portfolio / personal / social patterns vs generic
        if lower.contains("twitter.com")
            || lower.contains("x.com")
            || lower.contains("medium.com")
            || lower.contains("behance.net")
            || lower.contains("dribbble.com")
            || lower.contains("scholar.google")
            || lower.contains("orcid.org")
            || lower.contains("dev.to")
            || !lower.contains("doi.org")
        {
            LinkType::Portfolio
        } else {
            LinkType::Other
        }
    } else {
        LinkType::Other
    }
}

pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(|c: char| matches!(c, ',' | ';' | '.' | ')' | ']' | '>'));
    if trimmed.to_ascii_lowercase().starts_with("www.") {
        format!("https://{trimmed}")
    } else if EMAIL_RE.is_match(trimmed) && !trimmed.to_ascii_lowercase().starts_with("mailto:") && !trimmed.contains("://") {
        format!("mailto:{trimmed}")
    } else if (trimmed.to_ascii_lowercase().starts_with("linkedin.com/")
        || trimmed.to_ascii_lowercase().starts_with("github.com/")
        || trimmed.to_ascii_lowercase().starts_with("gitlab.com/"))
        && !trimmed.contains("://")
    {
        format!("https://{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Extracts URLs, `mailto:` links, and bare LinkedIn/GitHub handles from verbatim text.
pub fn extract_inline_links(text: &str, page_number: usize, bbox: [f32; 4]) -> Vec<ExtractedLink> {
    let mut found = Vec::new();
    let mut seen_urls = HashSet::new();

    for m in URL_RE.find_iter(text) {
        let anchor = m.as_str().trim_end_matches(|c: char| matches!(c, ',' | ';' | '.' | ')' | ']' | '>'));
        let url = normalize_url(anchor);
        if seen_urls.insert(url.to_ascii_lowercase()) {
            found.push(ExtractedLink {
                anchor_text: anchor.to_string(),
                link_type: classify_link(&url),
                url,
                page_number,
                bbox,
            });
        }
    }

    for m in DOMAIN_LINK_RE.find_iter(text) {
        let anchor = m.as_str().trim_end_matches(|c: char| matches!(c, ',' | ';' | '.' | ')' | ']' | '>'));
        let url = normalize_url(anchor);
        if seen_urls.insert(url.to_ascii_lowercase()) {
            found.push(ExtractedLink {
                anchor_text: anchor.to_string(),
                link_type: classify_link(&url),
                url,
                page_number,
                bbox,
            });
        }
    }

    for m in EMAIL_RE.find_iter(text) {
        let email = m.as_str();
        let url = format!("mailto:{email}");
        if seen_urls.insert(url.to_ascii_lowercase()) {
            found.push(ExtractedLink {
                anchor_text: email.to_string(),
                link_type: LinkType::Mailto,
                url,
                page_number,
                bbox,
            });
        }
    }

    found
}

pub fn dedupe_links(links: Vec<ExtractedLink>) -> Vec<ExtractedLink> {
    let mut best: Vec<ExtractedLink> = Vec::new();
    for link in links {
        let key = link.url.trim().to_ascii_lowercase();
        if let Some(existing) = best.iter_mut().find(|l| l.url.trim().to_ascii_lowercase() == key) {
            // Prefer non-URL descriptive anchor text if existing anchor is just the raw URL.
            if (existing.anchor_text == existing.url || existing.anchor_text.is_empty())
                && !link.anchor_text.is_empty()
                && link.anchor_text != link.url
            {
                existing.anchor_text = link.anchor_text;
            }
        } else {
            best.push(link);
        }
    }
    best
}

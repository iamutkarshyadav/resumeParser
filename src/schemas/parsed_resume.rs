use serde::{Deserialize, Serialize};

use super::raw_document::{ExtractedImage, ExtractedLink, ExtractedTable};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContactInfo {
    pub name: Option<String>,
    pub headline: Option<String>,
    pub email: Option<String>,
    #[serde(default)]
    pub emails: Vec<String>,
    pub phone: Option<String>,
    #[serde(default)]
    pub phones: Vec<String>,
    pub location: Option<String>,
    #[serde(default)]
    pub links: Vec<ExtractedLink>,
    #[serde(default)]
    pub raw_header_lines: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExperienceEntry {
    pub company: Option<String>,
    pub role: Option<String>,
    pub dates: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub bullets: Vec<String>,
    #[serde(default)]
    pub links: Vec<ExtractedLink>,
    #[serde(default)]
    pub source_block_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EducationEntry {
    pub institution: Option<String>,
    pub degree: Option<String>,
    pub field_of_study: Option<String>,
    pub dates: Option<String>,
    pub location: Option<String>,
    pub gpa: Option<String>,
    #[serde(default)]
    pub details: Vec<String>,
    #[serde(default)]
    pub source_block_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SkillCategory {
    pub category: Option<String>,
    #[serde(default)]
    pub items: Vec<String>,
    pub raw_text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SkillsSection {
    #[serde(default)]
    pub categories: Vec<SkillCategory>,
    #[serde(default)]
    pub raw_items: Vec<String>,
    #[serde(default)]
    pub raw_text: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub name: Option<String>,
    pub role: Option<String>,
    pub dates: Option<String>,
    pub url: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub bullets: Vec<String>,
    #[serde(default)]
    pub technologies: Vec<String>,
    #[serde(default)]
    pub source_block_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CredentialEntry {
    pub name: String,
    pub issuer: Option<String>,
    pub date: Option<String>,
    pub credential_id: Option<String>,
    pub url: Option<String>,
    pub raw_text: String,
    #[serde(default)]
    pub source_block_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PublicationEntry {
    pub title: String,
    pub venue: Option<String>,
    pub date: Option<String>,
    pub authors: Option<String>,
    pub url: Option<String>,
    pub raw_text: String,
    #[serde(default)]
    pub source_block_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AwardEntry {
    pub title: String,
    pub issuer: Option<String>,
    pub date: Option<String>,
    pub description: Option<String>,
    pub raw_text: String,
    #[serde(default)]
    pub source_block_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UnclassifiedSection {
    pub heading: Option<String>,
    pub page_number: usize,
    pub raw_text: String,
    #[serde(default)]
    pub items: Vec<String>,
    #[serde(default)]
    pub source_block_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParsedResume {
    pub contact_info: ContactInfo,
    pub summary: Option<String>,
    #[serde(default)]
    pub experience: Vec<ExperienceEntry>,
    #[serde(default)]
    pub education: Vec<EducationEntry>,
    pub skills: SkillsSection,
    #[serde(default)]
    pub projects: Vec<ProjectEntry>,
    #[serde(default)]
    pub certifications: Vec<CredentialEntry>,
    #[serde(default)]
    pub publications: Vec<PublicationEntry>,
    #[serde(default)]
    pub awards: Vec<AwardEntry>,
    #[serde(default)]
    pub tables: Vec<ExtractedTable>,
    #[serde(default)]
    pub images: Vec<ExtractedImage>,
    #[serde(default)]
    pub unclassified_sections: Vec<UnclassifiedSection>,
    pub llm_refined: bool,
}

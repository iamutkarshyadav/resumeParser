pub mod parsed_resume;
pub mod raw_document;

pub use parsed_resume::{
    AwardEntry, ContactInfo, CredentialEntry, EducationEntry, ExperienceEntry, ParsedResume,
    ProjectEntry, PublicationEntry, SkillCategory, SkillsSection, UnclassifiedSection,
};
pub use raw_document::{
    BlockType, DocumentMetadata, ExtractedImage, ExtractedLink, ExtractedTable, FontMetadata,
    InputFormat, LinkType, OcrWordBox, RawBlock, RawDocument, RawPage, TableCell,
    TableDetectionMethod, TextSpan,
};

use serde::{Deserialize, Serialize};

/// Top-level dual output returned by both the CLI and HTTP `POST /parse` API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeParseOutput {
    pub raw_document: RawDocument,
    pub parsed_resume: ParsedResume,
}

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputFormat {
    Pdf,
    Image,
    Docx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockType {
    Title,
    Heading,
    Subheading,
    Paragraph,
    ListItem,
    Table,
    Image,
    Link,
    Header,
    Footer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkType {
    Mailto,
    LinkedIn,
    GitHub,
    Portfolio,
    Phone,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableDetectionMethod {
    DocxXml,
    PdfVectorGrid,
    SpatialAlignment,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub creation_date: Option<String>,
    pub modified_date: Option<String>,
    pub keywords: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FontMetadata {
    pub family: Option<String>,
    pub size_pt: Option<f32>,
    pub weight: Option<u16>,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_underline: bool,
    pub is_monospace: bool,
    pub color_hex: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextSpan {
    pub text: String,
    pub bbox: [f32; 4],
    pub font: Option<FontMetadata>,
    pub link_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedLink {
    pub anchor_text: String,
    pub url: String,
    pub link_type: LinkType,
    pub page_number: usize,
    pub bbox: [f32; 4],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableCell {
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub text: String,
    pub is_header: bool,
    pub bbox: [f32; 4],
    #[serde(default)]
    pub links: Vec<ExtractedLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedTable {
    pub id: String,
    pub page_number: usize,
    pub bbox: [f32; 4],
    pub detection_method: TableDetectionMethod,
    pub has_borders: bool,
    pub row_count: usize,
    pub col_count: usize,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub cells: Vec<TableCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrWordBox {
    pub text: String,
    pub bbox: [f32; 4],
    pub confidence: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedImage {
    pub id: String,
    pub page_number: usize,
    pub bbox: [f32; 4],
    pub width_px: u32,
    pub height_px: u32,
    pub format: String,
    pub saved_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base64_data: Option<String>,
    pub ocr_text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ocr_blocks: Vec<OcrWordBox>,
    pub alt_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawBlock {
    pub id: String,
    pub block_type: BlockType,
    pub text: String,
    pub bbox: [f32; 4],
    pub page_number: usize,
    pub reading_order: usize,
    pub column_index: Option<usize>,
    pub heading_level: Option<u8>,
    pub list_level: Option<u8>,
    pub list_marker: Option<String>,
    pub font: Option<FontMetadata>,
    #[serde(default)]
    pub spans: Vec<TextSpan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<ExtractedTable>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ExtractedImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<ExtractedLink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<RawBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawPage {
    pub page_number: usize,
    pub width: f32,
    pub height: f32,
    pub unit: String,
    pub is_scanned: bool,
    pub column_count: usize,
    pub blocks: Vec<RawBlock>,
    pub tables: Vec<ExtractedTable>,
    pub images: Vec<ExtractedImage>,
    pub links: Vec<ExtractedLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawDocument {
    pub document_id: String,
    pub source_filename: Option<String>,
    pub input_format: InputFormat,
    pub parser_backend: String,
    pub page_count: usize,
    pub metadata: DocumentMetadata,
    pub pages: Vec<RawPage>,
    pub all_links: Vec<ExtractedLink>,
    pub all_images: Vec<ExtractedImage>,
    pub all_tables: Vec<ExtractedTable>,
    pub verbatim_full_text: String,
}

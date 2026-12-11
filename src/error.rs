use thiserror::Error;

pub type Result<T> = std::result::Result<T, ParserError>;

#[derive(Debug, Error)]
pub enum ParserError {
    #[error("Unsupported file format: {0}")]
    UnsupportedFormat(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("PDF parsing error: {0}")]
    Pdf(String),

    #[error("DOCX OOXML parsing error: {0}")]
    Docx(String),

    #[error("Image decoding or processing error: {0}")]
    Image(String),

    #[error("OCR engine error: {0}")]
    Ocr(String),

    #[error("XML parsing error: {0}")]
    Xml(String),

    #[error("ZIP archive error: {0}")]
    Zip(String),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("LLM post-processing error: {0}")]
    Llm(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

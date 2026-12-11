pub mod docx;
pub mod image;
pub mod pdf;

use std::path::Path;

use crate::schemas::InputFormat;

pub fn detect_input_format(filename: Option<&str>, bytes: &[u8]) -> Option<InputFormat> {
    if bytes.starts_with(b"%PDF") {
        return Some(InputFormat::Pdf);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"BM")
        || bytes.starts_with(b"II*\0")
        || bytes.starts_with(b"MM\0*")
    {
        return Some(InputFormat::Image);
    }
    if bytes.starts_with(b"PK\x03\x04") {
        // Verify filename extension or default ZIP with word/document.xml -> Docx
        if let Some(name) = filename {
            let ext = Path::new(name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase());
            if ext.as_deref() == Some("docx") {
                return Some(InputFormat::Docx);
            }
        }
        return Some(InputFormat::Docx);
    }

    if let Some(name) = filename {
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        return match ext.as_deref() {
            Some("pdf") => Some(InputFormat::Pdf),
            Some("docx") => Some(InputFormat::Docx),
            Some("png" | "jpg" | "jpeg" | "webp" | "bmp" | "tif" | "tiff") => {
                Some(InputFormat::Image)
            }
            _ => None,
        };
    }

    None
}

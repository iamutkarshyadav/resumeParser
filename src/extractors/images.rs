use base64::Engine;
use image::{DynamicImage, ImageFormat};
use std::io::Cursor;
use std::path::Path;

use crate::error::{ParserError, Result};
use crate::extractors::ocr::OcrEngineWrapper;
use crate::schemas::ExtractedImage;

pub struct ImageSaveOptions<'a> {
    pub output_dir: Option<&'a Path>,
    pub include_base64: bool,
    pub run_ocr: bool,
}

/// Encodes a `DynamicImage` to PNG bytes, optionally saves it to disk, encodes Base64, and runs OCR.
pub fn finalize_extracted_image(
    id: String,
    page_number: usize,
    bbox: [f32; 4],
    img: &DynamicImage,
    alt_text: Option<String>,
    ocr_engine: Option<&OcrEngineWrapper>,
    opts: &ImageSaveOptions<'_>,
) -> Result<ExtractedImage> {
    let mut png_bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .map_err(|e| ParserError::Image(format!("Failed to encode PNG: {e}")))?;

    finalize_encoded_image_bytes(
        id,
        page_number,
        bbox,
        img.width(),
        img.height(),
        "png",
        &png_bytes,
        Some(img),
        alt_text,
        ocr_engine,
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn finalize_encoded_image_bytes(
    id: String,
    page_number: usize,
    bbox: [f32; 4],
    width_px: u32,
    height_px: u32,
    format: &str,
    raw_bytes: &[u8],
    decoded: Option<&DynamicImage>,
    alt_text: Option<String>,
    ocr_engine: Option<&OcrEngineWrapper>,
    opts: &ImageSaveOptions<'_>,
) -> Result<ExtractedImage> {
    let saved_path = if let Some(dir) = opts.output_dir {
        let images_dir = dir.join("images");
        std::fs::create_dir_all(&images_dir)?;
        let ext = match format.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => "jpg",
            "webp" => "webp",
            "bmp" => "bmp",
            "tiff" | "tif" => "tiff",
            _ => "png",
        };
        let filename = format!("{id}.{ext}");
        let full_path = images_dir.join(&filename);
        std::fs::write(&full_path, raw_bytes)?;
        Some(full_path.to_string_lossy().to_string())
    } else {
        None
    };

    let base64_data = if opts.include_base64 {
        Some(base64::engine::general_purpose::STANDARD.encode(raw_bytes))
    } else {
        None
    };

    let mut ocr_text = None;
    let mut ocr_blocks = Vec::new();
    if opts.run_ocr && width_px >= 24 && height_px >= 12 {
        if let Some(engine) = ocr_engine {
            let owned_img;
            let img_ref = match decoded {
                Some(d) => Some(d),
                None => {
                    owned_img = image::load_from_memory(raw_bytes).ok();
                    owned_img.as_ref()
                }
            };
            if let Some(d) = img_ref {
                if let Ok(res) = engine.recognize_image(d) {
                    if !res.full_text.trim().is_empty() {
                        ocr_text = Some(res.full_text);
                        ocr_blocks = res.words;
                    }
                }
            }
        }
    }

    Ok(ExtractedImage {
        id,
        page_number,
        bbox,
        width_px,
        height_px,
        format: format.to_string(),
        saved_path,
        base64_data,
        ocr_text,
        ocr_blocks,
        alt_text,
    })
}

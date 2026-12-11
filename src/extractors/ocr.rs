use image::{DynamicImage, GrayImage, Luma};
use ocrs::{ImageSource, OcrEngine, OcrEngineParams, TextItem};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{ParserError, Result};
use crate::schemas::OcrWordBox;

#[derive(Debug, Clone)]
pub struct OcrRecognitionResult {
    pub full_text: String,
    pub words: Vec<OcrWordBox>,
    pub backend: String,
}

/// Unified OCR wrapper supporting:
/// 1. Pure-Rust neural OCR via `ocrs` + `rten` models (`OCRS_DETECTION_MODEL` / `OCRS_RECOGNITION_MODEL` or `./models/`)
/// 2. `tesseract` CLI with TSV word-level bounding boxes (`TESSERACT_PATH` or `tesseract` on PATH)
pub struct OcrEngineWrapper {
    ocrs_engine: Option<OcrEngine>,
    tesseract_bin: Option<PathBuf>,
}

impl OcrEngineWrapper {
    pub fn discover() -> Self {
        let ocrs_engine = Self::try_load_ocrs();
        let tesseract_bin = Self::find_tesseract_bin();
        Self {
            ocrs_engine,
            tesseract_bin,
        }
    }

    pub fn has_backend(&self) -> bool {
        self.ocrs_engine.is_some() || self.tesseract_bin.is_some()
    }

    pub fn active_backend_name(&self) -> &'static str {
        if self.ocrs_engine.is_some() {
            "ocrs-rten"
        } else if self.tesseract_bin.is_some() {
            "tesseract-cli"
        } else {
            "none"
        }
    }

    fn try_load_ocrs() -> Option<OcrEngine> {
        let det_candidates = [
            std::env::var("OCRS_DETECTION_MODEL").ok().map(PathBuf::from),
            Some(PathBuf::from("models/text-detection.rten")),
            Some(PathBuf::from("./text-detection.rten")),
        ];
        let rec_candidates = [
            std::env::var("OCRS_RECOGNITION_MODEL").ok().map(PathBuf::from),
            Some(PathBuf::from("models/text-recognition.rten")),
            Some(PathBuf::from("./text-recognition.rten")),
        ];

        let det_path = det_candidates.into_iter().flatten().find(|p| p.is_file())?;
        let rec_path = rec_candidates.into_iter().flatten().find(|p| p.is_file())?;

        let det_model = rten::Model::load_file(&det_path).ok()?;
        let rec_model = rten::Model::load_file(&rec_path).ok()?;

        OcrEngine::new(OcrEngineParams {
            detection_model: Some(det_model),
            recognition_model: Some(rec_model),
            ..Default::default()
        })
        .ok()
    }

    fn find_tesseract_bin() -> Option<PathBuf> {
        if let Ok(p) = std::env::var("TESSERACT_PATH") {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
        let candidates = if cfg!(windows) {
            vec![
                PathBuf::from("tesseract.exe"),
                PathBuf::from(r"C:\Program Files\Tesseract-OCR\tesseract.exe"),
                PathBuf::from(r"C:\Program Files (x86)\Tesseract-OCR\tesseract.exe"),
            ]
        } else {
            vec![PathBuf::from("tesseract")]
        };

        for cand in candidates {
            if cand.is_file() {
                return Some(cand);
            }
            if let Ok(out) = Command::new(&cand).arg("--version").output() {
                if out.status.success() {
                    return Some(cand);
                }
            }
        }
        None
    }

    /// Preprocesses an image for cleaner OCR: converts to RGB/grayscale, upscales small images,
    /// and boosts contrast when needed.
    pub fn preprocess_for_ocr(img: &DynamicImage) -> DynamicImage {
        let (w, h) = (img.width(), img.height());
        let scaled = if w < 900 && h < 900 && w > 0 && h > 0 {
            let factor = (1200.0 / w.max(h) as f32).clamp(1.0, 2.5);
            let nw = (w as f32 * factor).round() as u32;
            let nh = (h as f32 * factor).round() as u32;
            img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3)
        } else {
            img.clone()
        };

        // Contrast-stretched grayscale converted back to RGB for compatibility
        let gray: GrayImage = scaled.to_luma8();
        let (min_v, max_v) = gray.pixels().fold((255u8, 0u8), |(mn, mx), p| {
            (mn.min(p.0[0]), mx.max(p.0[0]))
        });
        let span = (max_v.saturating_sub(min_v)).max(1) as f32;
        if span < 200.0 && span > 20.0 {
            let mut out = GrayImage::new(gray.width(), gray.height());
            for (x, y, p) in gray.enumerate_pixels() {
                let norm = (((p.0[0].saturating_sub(min_v)) as f32 / span) * 255.0).clamp(0.0, 255.0) as u8;
                out.put_pixel(x, y, Luma([norm]));
            }
            DynamicImage::ImageLuma8(out)
        } else {
            scaled
        }
    }

    pub fn recognize_image(&self, img: &DynamicImage) -> Result<OcrRecognitionResult> {
        let prepared = Self::preprocess_for_ocr(img);
        let scale_x = img.width() as f32 / prepared.width().max(1) as f32;
        let scale_y = img.height() as f32 / prepared.height().max(1) as f32;

        if let Some(engine) = &self.ocrs_engine {
            let rgb = prepared.to_rgb8();
            let src = ImageSource::from_bytes(rgb.as_raw(), rgb.dimensions())
                .map_err(|e| ParserError::Ocr(format!("ImageSource error: {e}")))?;
            let input = engine
                .prepare_input(src)
                .map_err(|e| ParserError::Ocr(format!("ocrs prepare_input failed: {e}")))?;
            let word_rects = engine
                .detect_words(&input)
                .map_err(|e| ParserError::Ocr(format!("ocrs detect_words failed: {e}")))?;
            let line_rects = engine.find_text_lines(&input, &word_rects);
            let lines = engine
                .recognize_text(&input, &line_rects)
                .map_err(|e| ParserError::Ocr(format!("ocrs recognize_text failed: {e}")))?;

            let mut words = Vec::new();
            let mut line_strings = Vec::new();
            for line_opt in lines.into_iter().flatten() {
                let line_str = line_opt.to_string();
                if !line_str.trim().is_empty() {
                    line_strings.push(line_str);
                }
                for word in line_opt.words() {
                    let r = word.bounding_rect();
                    let w_text = word.to_string();
                    if !w_text.trim().is_empty() {
                        words.push(OcrWordBox {
                            text: w_text,
                            bbox: [
                                r.left() as f32 * scale_x,
                                r.top() as f32 * scale_y,
                                r.right() as f32 * scale_x,
                                r.bottom() as f32 * scale_y,
                            ],
                            confidence: None,
                        });
                    }
                }
            }

            return Ok(OcrRecognitionResult {
                full_text: line_strings.join("\n"),
                words,
                backend: "ocrs-rten".to_string(),
            });
        }

        if let Some(tess) = &self.tesseract_bin {
            return self.run_tesseract_tsv(tess, &prepared, scale_x, scale_y);
        }

        Ok(OcrRecognitionResult {
            full_text: String::new(),
            words: Vec::new(),
            backend: "none".to_string(),
        })
    }

    fn run_tesseract_tsv(
        &self,
        tess_bin: &Path,
        img: &DynamicImage,
        scale_x: f32,
        scale_y: f32,
    ) -> Result<OcrRecognitionResult> {
        let tmp_dir = std::env::temp_dir();
        let tmp_path = tmp_dir.join(format!("resume_ocr_{}.png", uuid::Uuid::new_v4()));
        img.save(&tmp_path)
            .map_err(|e| ParserError::Ocr(format!("Failed to write temp OCR PNG: {e}")))?;

        let output = Command::new(tess_bin)
            .arg(&tmp_path)
            .arg("stdout")
            .arg("--psm")
            .arg("6")
            .arg("tsv")
            .output();

        let _ = std::fs::remove_file(&tmp_path);

        let out = output.map_err(|e| ParserError::Ocr(format!("Failed to run tesseract: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(ParserError::Ocr(format!("Tesseract failed: {err}")));
        }

        let tsv = String::from_utf8_lossy(&out.stdout);
        let mut words = Vec::new();
        let mut lines: Vec<(i32, i32, i32, Vec<String>)> = Vec::new();

        for (idx, row) in tsv.lines().enumerate() {
            if idx == 0 {
                continue;
            }
            let cols: Vec<&str> = row.split('\t').collect();
            if cols.len() < 12 {
                continue;
            }
            let level: i32 = cols[0].parse().unwrap_or(0);
            if level != 5 {
                continue;
            }
            let block_num: i32 = cols[2].parse().unwrap_or(0);
            let par_num: i32 = cols[3].parse().unwrap_or(0);
            let line_num: i32 = cols[4].parse().unwrap_or(0);
            let left: f32 = cols[6].parse().unwrap_or(0.0);
            let top: f32 = cols[7].parse().unwrap_or(0.0);
            let width: f32 = cols[8].parse().unwrap_or(0.0);
            let height: f32 = cols[9].parse().unwrap_or(0.0);
            let conf: f32 = cols[10].parse().unwrap_or(-1.0);
            let text = cols[11];
            if text.trim().is_empty() {
                continue;
            }

            words.push(OcrWordBox {
                text: text.to_string(),
                bbox: [
                    left * scale_x,
                    top * scale_y,
                    (left + width) * scale_x,
                    (top + height) * scale_y,
                ],
                confidence: if conf >= 0.0 { Some(conf) } else { None },
            });

            if let Some(last) = lines.last_mut() {
                if last.0 == block_num && last.1 == par_num && last.2 == line_num {
                    last.3.push(text.to_string());
                    continue;
                }
            }
            lines.push((block_num, par_num, line_num, vec![text.to_string()]));
        }

        let full_text = lines
            .into_iter()
            .map(|(_, _, _, w)| w.join(" "))
            .collect::<Vec<_>>()
            .join("\n");

        Ok(OcrRecognitionResult {
            full_text,
            words,
            backend: "tesseract-cli".to_string(),
        })
    }
}

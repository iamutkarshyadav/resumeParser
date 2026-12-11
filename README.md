# Layout-Aware, Lossless Resume Parser (Rust)

A production-grade, layout-aware, lossless resume parser written in **Rust** (`edition = "2024"`). Extracts every single element from digital PDFs, scanned PDFs/images (`.png`, `.jpg`, `.jpeg`, `.webp`, `.bmp`, `.tiff`), and Word documents (`.docx`)—preserving verbatim text and punctuation, multi-column reading order, document hierarchy, bordered/borderless tables, hyperlinks, metadata, and embedded images.

---

## Architecture

```text
src/
├── main.rs                 # Binary entry point (CLI + HTTP server)
├── lib.rs                  # Public library crate exports
├── cli.rs                  # clap CLI (`parse` and `serve` subcommands)
├── pipeline.rs             # Async orchestration, format detection, output writer
├── error.rs                # Structured thiserror error types
├── schemas/
│   ├── mod.rs              # Top-level `ResumeParseOutput { raw_document, parsed_resume }`
│   ├── raw_document.rs     # Lossless page-by-page block tree, spans, fonts, bboxes, tables, images, links
│   └── parsed_resume.rs    # Normalized resume schema + `unclassified_sections` catch-all
├── parsers/
│   ├── mod.rs              # Magic-byte + extension format detector
│   ├── pdf.rs              # Primary `pdfium-render` backend + pure-Rust `lopdf` layout fallback
│   ├── docx.rs             # Direct OOXML parser (`zip` + `quick-xml`: styles, numbering, tables, media, rels)
│   └── image.rs            # Image decoding + OCR pipeline
├── extractors/
│   ├── layout.rs           # Recursive XY-cut / X-projection multi-column reading order & block tree builder
│   ├── hierarchy.rs        # Font/margin/marker classifier (title, heading, subheading, nested list_item, header/footer)
│   ├── tables.rs           # Bordered PDF vector-grid detector + borderless spatial-alignment detector
│   ├── links.rs            # Clickable annotation & inline URL / `mailto:` extractor + classifier
│   ├── images.rs           # Image saver (PNG/JPEG/WebP), Base64 encoder, and embedded image OCR
│   ├── ocr.rs              # Pure-Rust neural OCR (`ocrs` + `rten`) with `tesseract` TSV fallback
│   └── semantic.rs         # Deterministic mapper into `parsed_resume` with zero-drop `unclassified_sections`
├── llm/
│   └── mod.rs              # Optional `reqwest` OpenAI-compatible LLM / Vision-LLM refiner for `parsed_resume`
└── api/
    └── mod.rs              # Axum HTTP server (`GET /` upload UI, `POST /parse`, `GET /health`)
tests/
└── resume_parser_tests.rs  # End-to-end tests (multi-column PDF, tables/images/links, DOCX, PNG/WebP, Axum HTTP)
```

### Zero Data Loss Design
- **`raw_document`** is 100% deterministic and lossless: every character, comma, semicolon, bullet glyph (`•`, `◦`, `▪`, `-`), date separator, and special symbol is preserved verbatim along with `[x0, y0, x1, y1]` coordinates, font metadata, and page numbers.
- **`parsed_resume`** maps content into typed resume fields (`contact_info`, `summary`, `experience`, `education`, `skills`, `projects`, `certifications`, `publications`, `awards`, `tables`, `images`), while any custom/unrecognized sections are preserved verbatim in `unclassified_sections`.
- **Optional LLM Refinement** (`LLM_ENABLED=true`) only refines `parsed_resume` while keeping `raw_document`, extracted `tables`, and `images` untouched.

---

## Setup & Native Dependencies

### 1. Rust Toolchain
- **Linux / macOS / Windows (with MSVC Build Tools):** standard `rustup` stable toolchain.
- **Windows (without MSVC Build Tools):** install the self-contained GNU toolchain:
  ```powershell
  rustup toolchain install stable-x86_64-pc-windows-gnu
  ```
  and run `cargo +stable-x86_64-pc-windows-gnu ...` (or set `RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-gnu`).

### 2. Optional Native Libraries & OCR Models
The crate compiles and runs out of the box with zero native build dependencies (`lopdf` fallback for PDFs, `zip` + `quick-xml` for DOCX, `image` + `ocrs` for images). For maximum fidelity on complex/scanned PDFs:

- **PDFium (`pdfium-render` primary PDF backend):**
  Download the prebuilt `pdfium.dll` (Windows), `libpdfium.so` (Linux), or `libpdfium.dylib` (macOS) from [bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries/releases) and place it in the project root, `./lib/`, system library path, or set `PDFIUM_PATH=/path/to/pdfium.dll` in `.env`.
- **OCR (`ocrs` pure-Rust neural models or `tesseract` CLI):**
  - **Option A (`ocrs` + `rten`, pure Rust):** Download `text-detection.rten` and `text-recognition.rten` from [ocrs-models](https://github.com/robertknight/ocrs-models) into `./models/` (or set `OCRS_DETECTION_MODEL` / `OCRS_RECOGNITION_MODEL` in `.env`).
  - **Option B (`tesseract` CLI):** Install Tesseract OCR (`winget install UB-Mannheim.TesseractOCR` / `apt install tesseract-ocr` / `brew install tesseract`) and ensure `tesseract` is on `PATH` or set `TESSERACT_PATH` in `.env`.

### 3. Environment Configuration
Copy `.env.example` to `.env` and fill in optional values:
```env
LLM_ENABLED=false
LLM_API_URL=https://api.openai.com/v1/chat/completions
LLM_API_KEY=
LLM_MODEL=gpt-4o-mini
HOST=0.0.0.0
PORT=3000
MAX_UPLOAD_MB=25
```

---

## How to Run This App

### Quick Start (Windows Pre-built Binary)

Run the HTTP server + browser upload UI directly:

```powershell
.\target\debug\resume-parser.exe serve --port 3000
```

Then open **http://localhost:3000** in your browser to upload a PDF, DOCX, or image resume and inspect both `parsed_resume` and `raw_document` JSON (plus extracted images).

Or parse a single file from the CLI:

```powershell
.\target\debug\resume-parser.exe parse C:\path\to\resume.pdf --output .\output --base64
```

This prints the JSON output to `stdout` and writes `.\output\parsed_resume.json` plus extracted images into `.\output\images\`.

### Running with Cargo (Build from Source)

**Linux / macOS / Windows (with MSVC Build Tools):**

```bash
# Start HTTP server + Web UI on http://localhost:3000
cargo run -- serve --host 0.0.0.0 --port 3000

# Parse a single file via CLI
cargo run -- parse path/to/resume.pdf --output ./output
cargo run -- parse path/to/resume.docx --output ./output --base64 --llm
```

**Windows (without MSVC Build Tools, using GNU toolchain + MSYS2 `ucrt64` binutils):**

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;C:\msys64\ucrt64\bin;" + $env:Path

# Start HTTP server + Web UI
cargo +stable-x86_64-pc-windows-gnu run -- serve --port 3000

# Or parse via CLI
cargo +stable-x86_64-pc-windows-gnu run -- parse C:\path\to\resume.pdf --output .\output --base64
```

### CLI Options Reference

| Command | Argument / Flag | Default | Description |
| :--- | :--- | :--- | :--- |
| `parse` | `<file_path>` | *(required)* | Path to `.pdf`, `.docx`, `.png`, `.jpg`, `.jpeg`, `.webp`, `.bmp`, or `.tiff` |
| `parse` | `-o, --output <dir>` | `./output` | Directory where `parsed_resume.json` and `images/` are written |
| `parse` | `--base64` | `false` | Include Base64 payloads for extracted images in JSON |
| `parse` | `--llm` | `false` | Refine `parsed_resume` via LLM/Vision-LLM (requires `.env` config) |
| `parse` | `--print-json` | `true` | Print formatted JSON output to `stdout` |
| `serve` | `--host <addr>` | `0.0.0.0` | Bind host (`HOST` env var) |
| `serve` | `-p, --port <port>` | `3000` | Bind TCP port (`PORT` env var) |
| `serve` | `--output-dir <dir>` | *(none)* | Optional directory to save extracted images & JSON for API uploads |
| `serve` | `--max-upload-mb <n>` | `25` | Maximum upload body size in MiB (`MAX_UPLOAD_MB` env var) |

---

## API Endpoints

When running `resume-parser serve`, the Axum HTTP server exposes the following endpoints (CORS enabled):

### 1. `GET /` — Browser Upload UI

- **Description:** Interactive HTML5 upload page for uploading a PDF, DOCX, or image resume, toggling `include_base64` / `use_llm`, previewing extracted images, and viewing `Full JSON`, `parsed_resume`, or `raw_document`.
- **Response:** `200 OK` (`text/html`).

### 2. `GET /health` — Server & Backend Readiness

- **Description:** Reports server status and which optional native PDF/OCR backends were detected.
- **Response (`200 OK`, `application/json`):**
  ```json
  {
    "status": "ok",
    "pdfium_available": false,
    "ocr_backend": "none"
  }
  ```
  - `pdfium_available`: `true` if `pdfium.dll` / `libpdfium.so` / `libpdfium.dylib` is loaded, `false` when using the built-in `lopdf` fallback.
  - `ocr_backend`: `"ocrs-rten"`, `"tesseract-cli"`, or `"none"`.

### 3. `POST /parse` — Parse Uploaded Resume

- **Description:** Accepts a `multipart/form-data` upload, detects format by magic bytes/extension, and returns the dual lossless `ResumeParseOutput` JSON (`{ "raw_document": ..., "parsed_resume": ... }`).
- **Content-Type:** `multipart/form-data` (max body size configured by `MAX_UPLOAD_MB`, default `25 MiB`).
- **Form Fields:**

  | Field | Type | Required | Default | Description |
  | :--- | :--- | :--- | :--- | :--- |
  | `file` | binary file | **Yes** | — | Resume file (`.pdf`, `.docx`, `.png`, `.jpg`, `.jpeg`, `.webp`, `.bmp`, `.tiff`) |
  | `include_base64` | text (`"true"` / `"false"`) | No | `"true"` | Include Base64 data for extracted images |
  | `use_llm` | text (`"true"` / `"false"`) | No | `"false"` | Enable optional `.env` LLM refinement for `parsed_resume` |
  | `output_dir` | text (path) | No | server `--output-dir` | Directory on the server host to persist `parsed_resume.json` and `images/` |

- **Status Codes:**
  - `200 OK` — Returns JSON `{ "raw_document": { ... }, "parsed_resume": { ... } }`.
  - `400 Bad Request` — Missing `file` field, empty file, invalid multipart payload, or unsupported format (`{ "error": "..." }`).
  - `413 Payload Too Large` — Upload exceeds `MAX_UPLOAD_MB`.
  - `500 Internal Server Error` — Parsing or I/O failure (`{ "error": "..." }`).

- **Example (`curl`):**
  ```bash
  curl -X POST http://localhost:3000/parse \
    -F "file=@resume.pdf" \
    -F "include_base64=true" \
    -F "use_llm=false"
  ```

---

## How to Integrate into an Existing Project

### Option A: Integrate as a Rust Library Crate (Direct In-Process)

Add `resume-parser` to your existing Rust project's `Cargo.toml`:

```toml
[dependencies]
resume-parser = { path = "../parser" } # or git = "..."
tokio = { version = "1", features = ["full"] }
```

#### 1. Parse files or raw bytes directly

```rust
use std::path::Path;
use resume_parser::{parse_bytes, parse_file, ParseOptions};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let opts = ParseOptions {
        output_dir: Some("./parsed_output".into()), // or None for in-memory only
        include_base64: true,
        use_llm: false,
    };

    // From a file path:
    let result = parse_file(Path::new("resume.pdf"), &opts).await?;
    println!("Candidate: {:?}", result.parsed_resume.contact_info.name);
    println!("Tables found: {}", result.raw_document.all_tables.len());
    println!("Verbatim text:\n{}", result.raw_document.verbatim_full_text);

    // Or from uploaded bytes (e.g. S3, Axum, Actix, Tauri):
    let bytes = std::fs::read("resume.docx")?;
    let from_mem = parse_bytes(&bytes, Some("resume.docx"), &opts).await?;
    println!("Links: {:?}", from_mem.raw_document.all_links);

    Ok(())
}
```

#### 2. Mount the parser router inside an existing Axum server

```rust
use axum::Router;
use resume_parser::api::{build_router, AppState};

let parser_routes = build_router(
    AppState { default_output_dir: None },
    25, // max upload MiB
);

let app = Router::new()
    .nest("/api/resume", parser_routes);
// Exposes GET /api/resume/health and POST /api/resume/parse
```

---

### Option B: Integrate as an HTTP Microservice (Node.js, Python, Go, etc.)

Run `resume-parser serve --port 3000` alongside your app and call `POST /parse`:

**Node.js / TypeScript (`fetch` + `FormData`):**
```ts
import fs from "node:fs";

const form = new FormData();
const bytes = fs.readFileSync("resume.pdf");
form.append("file", new Blob([bytes], { type: "application/pdf" }), "resume.pdf");
form.append("include_base64", "false");

const res = await fetch("http://localhost:3000/parse", { method: "POST", body: form });
if (!res.ok) throw new Error(await res.text());

const { raw_document, parsed_resume } = await res.json();
console.log(parsed_resume.contact_info, parsed_resume.experience);
```

**Python (`requests`):**
```python
import requests

with open("resume.pdf", "rb") as f:
    resp = requests.post(
        "http://localhost:3000/parse",
        files={"file": ("resume.pdf", f, "application/pdf")},
        data={"include_base64": "false", "use_llm": "false"},
        timeout=60,
    )
resp.raise_for_status()
data = resp.json()
print(data["parsed_resume"]["contact_info"])
print(data["raw_document"]["verbatim_full_text"])
```

---

### Option C: Integrate as a CLI Subprocess

Any backend can spawn `resume-parser` as a one-shot CLI process and read the JSON from `stdout` (or `<out_dir>/parsed_resume.json`):

```bash
resume-parser parse /tmp/upload.pdf --output /tmp/out --base64=false
```

---

## Running Tests

```bash
cargo test
```

---

## Example JSON Output (Abbreviated)

```json
{
  "raw_document": {
    "document_id": "550e8400-e29b-41d4-a716-446655440000",
    "source_filename": "elena_resume.pdf",
    "input_format": "pdf",
    "parser_backend": "lopdf-fallback",
    "page_count": 1,
    "metadata": { "title": "Elena Rostova Resume", "author": "Elena Rostova" },
    "pages": [
      {
        "page_number": 1,
        "width": 612.0,
        "height": 792.0,
        "unit": "pt",
        "is_scanned": false,
        "column_count": 2,
        "blocks": [
          {
            "id": "p1_b1",
            "block_type": "title",
            "text": "Elena Rostova",
            "bbox": [50.0, 33.0, 174.8, 54.0],
            "page_number": 1,
            "reading_order": 0,
            "font": { "family": "Helvetica-Bold", "size_pt": 20.0, "is_bold": true }
          },
          {
            "id": "p1_b3",
            "block_type": "heading",
            "text": "SKILLS",
            "bbox": [45.0, 106.4, 81.0, 119.5],
            "page_number": 1,
            "reading_order": 2,
            "column_index": 0,
            "children": [
              {
                "id": "p1_b4",
                "block_type": "paragraph",
                "text": "Languages: Rust, Go, TypeScript, C++",
                "bbox": [45.0, 128.5, 217.8, 139.0],
                "page_number": 1,
                "reading_order": 3,
                "column_index": 0
              }
            ]
          }
        ]
      }
    ],
    "all_links": [
      {
        "anchor_text": "elena.rostova@example.com",
        "url": "mailto:elena.rostova@example.com",
        "link_type": "mailto",
        "page_number": 1,
        "bbox": [145.0, 62.0, 275.0, 76.0]
      }
    ],
    "all_images": [],
    "all_tables": [],
    "verbatim_full_text": "Elena Rostova\n..."
  },
  "parsed_resume": {
    "contact_info": {
      "name": "Elena Rostova",
      "email": "elena.rostova@example.com",
      "phone": "+1 (415) 555-0192",
      "location": "San Francisco, CA",
      "links": []
    },
    "summary": null,
    "experience": [
      {
        "company": "HyperScale Labs",
        "role": "Staff Systems Engineer",
        "dates": "Jan 2021 - Present",
        "bullets": [
          "Architected low-latency parser in Rust; reduced p99 latency by 42.5%, saving $1.2M/yr."
        ]
      }
    ],
    "education": [
      {
        "institution": "Stanford University",
        "degree": "M.S. Computer Science, 2018 - 2020; GPA: 3.92/4.0",
        "dates": "2018 - 2020",
        "gpa": "3.92/4.0"
      }
    ],
    "skills": {
      "categories": [
        { "category": "Languages", "items": ["Rust", "Go", "TypeScript", "C++"] }
      ]
    },
    "unclassified_sections": [
      {
        "heading": "LANGUAGES",
        "page_number": 1,
        "raw_text": "English (Native), Spanish (Fluent)"
      }
    ],
    "llm_refined": false
  }
}
```

use axum::{
    extract::{DefaultBodyLimit, Multipart, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use std::path::PathBuf;
use tower_http::{cors::CorsLayer, trace::TraceLayer};

use crate::error::ParserError;
use crate::extractors::ocr::OcrEngineWrapper;
use crate::parsers::pdf::try_bind_pdfium;
use crate::pipeline::{parse_bytes, ParseOptions};

#[derive(Clone, Default)]
pub struct AppState {
    pub default_output_dir: Option<PathBuf>,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    pdfium_available: bool,
    ocr_backend: &'static str,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

pub fn build_router(state: AppState, max_upload_mb: usize) -> Router {
    let limit_bytes = max_upload_mb.max(1) * 1024 * 1024;
    Router::new()
        .route("/", get(index_handler))
        .route("/health", get(health_handler))
        .route("/parse", post(parse_handler))
        .layer(DefaultBodyLimit::max(limit_bytes))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn index_handler() -> Html<&'static str> {
    Html(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Lossless Resume Parser</title>
  <style>
    body { font-family: system-ui, -apple-system, sans-serif; max-width: 1100px; margin: 2rem auto; padding: 0 1rem; background: #0f172a; color: #e2e8f0; }
    h1 { margin-bottom: 0.25rem; }
    .card { background: #1e293b; border: 1px solid #334155; border-radius: 10px; padding: 1.25rem; margin-top: 1rem; }
    .row { display: flex; flex-wrap: wrap; gap: 1rem; align-items: center; margin-top: 0.75rem; }
    button { background: #3b82f6; color: #fff; border: 0; border-radius: 6px; padding: 0.6rem 1.2rem; font-weight: 600; cursor: pointer; }
    button:disabled { opacity: 0.5; cursor: wait; }
    .tabs { display: flex; gap: 0.5rem; margin-bottom: 0.75rem; }
    .tab { background: #334155; color: #cbd5e1; padding: 0.4rem 0.9rem; border-radius: 6px; cursor: pointer; border: 0; }
    .tab.active { background: #2563eb; color: #fff; }
    pre { background: #020617; padding: 1rem; border-radius: 8px; overflow: auto; max-height: 65vh; font-size: 0.85rem; line-height: 1.4; }
    .imgs { display: flex; flex-wrap: wrap; gap: 0.75rem; margin-top: 0.75rem; }
    .imgs img { max-height: 120px; border: 1px solid #475569; border-radius: 6px; background: #fff; }
    .meta { color: #94a3b8; font-size: 0.9rem; }
  </style>
</head>
<body>
  <h1>Layout-Aware Lossless Resume Parser</h1>
  <div class="meta">Upload a PDF, DOCX, or Image (.png, .jpg, .jpeg, .webp) to inspect <code>parsed_resume</code> and <code>raw_document</code>.</div>
  <div class="card">
    <form id="form">
      <div class="row">
        <input id="file" type="file" name="file" accept=".pdf,.docx,.png,.jpg,.jpeg,.webp,.bmp,.tiff" required />
        <label><input id="b64" type="checkbox" checked /> Include Base64 Images</label>
        <label><input id="llm" type="checkbox" /> Use LLM Refinement (.env)</label>
        <button id="btn" type="submit">Parse Resume</button>
      </div>
    </form>
    <div id="status" class="meta" style="margin-top:0.75rem;"></div>
  </div>
  <div id="outCard" class="card" style="display:none;">
    <div class="tabs">
      <button class="tab active" data-view="both">Full JSON</button>
      <button class="tab" data-view="parsed">parsed_resume</button>
      <button class="tab" data-view="raw">raw_document</button>
    </div>
    <div id="imgList" class="imgs"></div>
    <pre id="jsonOut"></pre>
  </div>
  <script>
    let lastData = null;
    let view = 'both';
    const render = () => {
      if (!lastData) return;
      const obj = view === 'parsed' ? lastData.parsed_resume : view === 'raw' ? lastData.raw_document : lastData;
      document.getElementById('jsonOut').textContent = JSON.stringify(obj, null, 2);
    };
    document.querySelectorAll('.tab').forEach(t => t.addEventListener('click', () => {
      document.querySelectorAll('.tab').forEach(x => x.classList.remove('active'));
      t.classList.add('active');
      view = t.dataset.view;
      render();
    }));
    document.getElementById('form').addEventListener('submit', async (e) => {
      e.preventDefault();
      const file = document.getElementById('file').files[0];
      if (!file) return;
      const btn = document.getElementById('btn');
      const status = document.getElementById('status');
      btn.disabled = true;
      status.textContent = 'Parsing ' + file.name + '...';
      const fd = new FormData();
      fd.append('file', file);
      fd.append('include_base64', document.getElementById('b64').checked ? 'true' : 'false');
      fd.append('use_llm', document.getElementById('llm').checked ? 'true' : 'false');
      try {
        const res = await fetch('/parse', { method: 'POST', body: fd });
        const data = await res.json();
        if (!res.ok) throw new Error(data.error || res.statusText);
        lastData = data;
        document.getElementById('outCard').style.display = 'block';
        status.textContent = `Done: ${data.raw_document.page_count} page(s), backend=${data.raw_document.parser_backend}, tables=${data.raw_document.all_tables.length}, images=${data.raw_document.all_images.length}, links=${data.raw_document.all_links.length}`;
        const imgList = document.getElementById('imgList');
        imgList.innerHTML = '';
        for (const im of (data.raw_document.all_images || [])) {
          if (im.base64_data) {
            const el = document.createElement('img');
            el.src = `data:image/${im.format === 'jpg' ? 'jpeg' : im.format};base64,${im.base64_data}`;
            el.title = `${im.id} (${im.width_px}x${im.height_px})`;
            imgList.appendChild(el);
          }
        }
        render();
      } catch (err) {
        status.textContent = 'Error: ' + err.message;
      } finally {
        btn.disabled = false;
      }
    });
  </script>
</body>
</html>"#,
    )
}

async fn health_handler() -> Json<HealthResponse> {
    let pdfium_available = try_bind_pdfium().is_some();
    let ocr = OcrEngineWrapper::discover();
    Json(HealthResponse {
        status: "ok",
        pdfium_available,
        ocr_backend: ocr.active_backend_name(),
    })
}

async fn parse_handler(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> std::result::Result<Json<crate::schemas::ResumeParseOutput>, ApiError> {
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut filename: Option<String> = None;
    let mut include_base64 = true;
    let mut use_llm = false;
    let mut output_dir: Option<PathBuf> = state.default_output_dir.clone();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError(ParserError::InvalidInput(format!("Multipart error: {e}"))))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                filename = field.file_name().map(|s| s.to_string());
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError(ParserError::InvalidInput(format!("Read file error: {e}"))))?;
                file_bytes = Some(bytes.to_vec());
            }
            "include_base64" => {
                if let Ok(v) = field.text().await {
                    include_base64 = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes");
                }
            }
            "use_llm" => {
                if let Ok(v) = field.text().await {
                    use_llm = matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes");
                }
            }
            "output_dir" => {
                if let Ok(v) = field.text().await {
                    if !v.trim().is_empty() {
                        output_dir = Some(PathBuf::from(v.trim()));
                    }
                }
            }
            _ => {}
        }
    }

    let bytes = file_bytes.ok_or_else(|| {
        ApiError(ParserError::InvalidInput(
            "Missing multipart field 'file'".to_string(),
        ))
    })?;

    if bytes.is_empty() {
        return Err(ApiError(ParserError::InvalidInput(
            "Uploaded file is empty".to_string(),
        )));
    }

    let opts = ParseOptions {
        output_dir,
        include_base64,
        use_llm,
    };

    let output = parse_bytes(&bytes, filename.as_deref(), &opts)
        .await
        .map_err(ApiError)?;
    Ok(Json(output))
}

struct ApiError(ParserError);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            ParserError::UnsupportedFormat(_) | ParserError::InvalidInput(_) => {
                StatusCode::BAD_REQUEST
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (
            status,
            Json(ErrorResponse {
                error: self.0.to_string(),
            }),
        )
            .into_response()
    }
}

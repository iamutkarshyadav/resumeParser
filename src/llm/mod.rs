use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::error::{ParserError, Result};
use crate::schemas::{ParsedResume, RawDocument};

#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub enabled: bool,
    pub api_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout_secs: u64,
}

impl LlmConfig {
    pub fn from_env() -> Self {
        let enabled = std::env::var("LLM_ENABLED")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let api_url = std::env::var("LLM_API_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1/chat/completions".to_string());
        let api_key = std::env::var("LLM_API_KEY").unwrap_or_default();
        let model = std::env::var("LLM_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string());
        let timeout_secs = std::env::var("LLM_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(45);

        Self {
            enabled: enabled && !api_key.trim().is_empty(),
            api_url,
            api_key,
            model,
            timeout_secs,
        }
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    temperature: f32,
    response_format: ResponseFormat<'a>,
    messages: Vec<ChatMessage>,
}

#[derive(Serialize)]
struct ResponseFormat<'a> {
    r#type: &'a str,
}

#[derive(Serialize)]
struct ChatMessage {
    role: String,
    content: serde_json::Value,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatChoiceMsg,
}

#[derive(Deserialize)]
struct ChatChoiceMsg {
    content: Option<String>,
}

pub struct LlmRefiner {
    cfg: LlmConfig,
    client: reqwest::Client,
}

impl LlmRefiner {
    pub fn new(cfg: LlmConfig) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .build()
            .map_err(|e| ParserError::Llm(format!("Failed to build HTTP client: {e}")))?;
        Ok(Self { cfg, client })
    }

    pub fn is_enabled(&self) -> bool {
        self.cfg.enabled
    }

    /// Refines `parsed_resume` using an OpenAI-compatible LLM/Vision-LLM endpoint.
    /// `raw_document` is NEVER modified; deterministic `tables` and `images` are preserved.
    pub async fn refine(
        &self,
        raw_doc: &RawDocument,
        baseline: &ParsedResume,
    ) -> Result<ParsedResume> {
        if !self.cfg.enabled {
            return Ok(baseline.clone());
        }

        let system_prompt = "You are a lossless resume normalization engine. \
Given a deterministic `raw_document` verbatim text and a baseline `parsed_resume` JSON, \
return ONLY a valid JSON object matching the exact `ParsedResume` schema. \
Preserve every piece of text, punctuation, dates, metrics, and links; put any content that does not fit standard sections into `unclassified_sections`.";

        let user_text = serde_json::json!({
            "verbatim_full_text": raw_doc.verbatim_full_text,
            "links": raw_doc.all_links,
            "baseline_parsed_resume": baseline,
        })
        .to_string();

        // Include page/scanned images as multimodal image_url parts if Base64 is present
        let mut user_content = vec![serde_json::json!({
            "type": "text",
            "text": user_text
        })];
        for img in raw_doc.all_images.iter().take(3) {
            if let Some(b64) = &img.base64_data {
                let mime = match img.format.as_str() {
                    "jpg" | "jpeg" => "image/jpeg",
                    "webp" => "image/webp",
                    _ => "image/png",
                };
                user_content.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{mime};base64,{b64}") }
                }));
            }
        }

        let payload = ChatRequest {
            model: &self.cfg.model,
            temperature: 0.0,
            response_format: ResponseFormat {
                r#type: "json_object",
            },
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: serde_json::Value::String(system_prompt.to_string()),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: serde_json::Value::Array(user_content),
                },
            ],
        };

        let resp = self
            .client
            .post(&self.cfg.api_url)
            .bearer_auth(&self.cfg.api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| ParserError::Llm(format!("LLM request failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(ParserError::Llm(format!(
                "LLM endpoint returned {status}: {body}"
            )));
        }

        let parsed_resp: ChatResponse = resp
            .json()
            .await
            .map_err(|e| ParserError::Llm(format!("Invalid LLM response JSON: {e}")))?;

        let content = parsed_resp
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.message.content)
            .ok_or_else(|| ParserError::Llm("Empty LLM response".to_string()))?;

        let mut refined: ParsedResume = serde_json::from_str(&content)
            .map_err(|e| ParserError::Llm(format!("LLM output did not match ParsedResume: {e}")))?;

        // Re-attach deterministic tables & images so zero extracted media/tables are ever lost
        refined.tables = baseline.tables.clone();
        refined.images = baseline.images.clone();
        if refined.contact_info.links.is_empty() {
            refined.contact_info.links = baseline.contact_info.links.clone();
        }
        refined.llm_refined = true;
        Ok(refined)
    }
}

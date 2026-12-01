use crate::types::{LlmImageFormat, LlmRequest, XaiConfiguration, XaiError};
use base64::Engine as _;
use freely_storage::XaiReasoningEffort;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct ResponsesRequest {
    pub model: String,
    pub stream: bool,
    pub store: bool,
    pub reasoning: ReasoningSpec,
    pub max_output_tokens: usize,
    pub prompt_cache_key: String,
    pub input: Vec<InputMessage>,
}

#[derive(Debug, Serialize)]
pub struct ReasoningSpec {
    pub effort: XaiReasoningEffort,
}

#[derive(Debug, Serialize)]
pub struct InputMessage {
    pub role: &'static str,
    pub content: InputContent,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum InputContent {
    Text(String),
    Parts(Vec<InputPart>),
}

#[derive(Debug, Serialize)]
pub struct InputPart {
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<&'static str>,
}

impl ResponsesRequest {
    pub(crate) fn validate(
        request: &LlmRequest,
        config: &XaiConfiguration,
    ) -> Result<usize, XaiError> {
        if config.model.is_empty()
            || config.model.len() > 128
            || config.normal_output_tokens == 0
            || config.detailed_output_tokens == 0
            || config.normal_output_tokens > 32_768
            || config.detailed_output_tokens > 32_768
            || config.max_retries > 2
            || config.request_starts_per_minute == 0
            || config.request_starts_per_minute > 120
            || config.first_output_timeout.is_zero()
            || config.inactivity_timeout.is_zero()
            || config.normal_deadline.is_zero()
            || config.detailed_deadline.is_zero()
            || request.session_cache_key.is_empty()
            || request.session_cache_key.len() > 128
        {
            return Err(XaiError::InvalidConfiguration);
        }

        let output_tokens = if request.detailed {
            config.detailed_output_tokens
        } else {
            config.normal_output_tokens
        };
        let image_tokens = request.image.as_ref().map_or(0, |img| img.estimated_tokens);

        if request.estimated_input_tokens == 0
            || request.estimated_input_tokens > 16_000
            || image_tokens > 8_000
            || request.estimated_input_tokens + image_tokens > 24_000
            || request.estimated_input_tokens + image_tokens + output_tokens + 1_024
                > config.model_context_limit
            || request.trusted_instructions.len() + request.selected_context.len() > 131_072
            || request.selected_context.trim().is_empty()
        {
            return Err(XaiError::ContextTooLarge);
        }

        if let Some(ref img) = request.image {
            let sig_ok = match img.format {
                LlmImageFormat::Png => img.bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]),
                LlmImageFormat::Jpeg => img.bytes.starts_with(&[255, 216, 255]),
            };
            if !sig_ok || img.bytes.len() > 5 * 1_024 * 1_024 || img.estimated_tokens == 0 {
                return Err(XaiError::InvalidImage);
            }
        }
        Ok(output_tokens)
    }

    pub fn build(request: &LlmRequest, config: &XaiConfiguration) -> Result<Self, XaiError> {
        let output_tokens = Self::validate(request, config)?;
        let mut parts = vec![InputPart {
            kind: "input_text",
            text: Some(request.selected_context.clone()),
            image_url: None,
            detail: None,
        }];

        if let Some(ref img) = request.image {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&img.bytes);
            parts.push(InputPart {
                kind: "input_image",
                text: None,
                image_url: Some(format!("data:{};base64,{b64}", img.format.mime_type())),
                detail: Some("high"),
            });
        }

        Ok(Self {
            model: config.model.clone(),
            stream: true,
            store: false,
            reasoning: ReasoningSpec {
                effort: config.reasoning_effort,
            },
            max_output_tokens: output_tokens,
            prompt_cache_key: request.session_cache_key.clone(),
            input: vec![
                InputMessage {
                    role: "system",
                    content: InputContent::Text(request.trusted_instructions.clone()),
                },
                InputMessage {
                    role: "user",
                    content: InputContent::Parts(parts),
                },
            ],
        })
    }
}

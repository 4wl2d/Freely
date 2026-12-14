use crate::types::{LlmImage, LlmImageFormat, LlmRequest, XaiConfiguration, XaiError};
use base64::Engine as _;
use freely_storage::XaiReasoningEffort;
use serde::Serialize;
use std::fmt;

impl LlmRequest {
    /// For text APIs, enforce a conservative floor even when the caller
    /// supplies an underestimate. An empty selection must never be sent.
    pub(crate) fn fits_text_budget(&self, token_limit: usize) -> bool {
        let bytes = self
            .trusted_instructions
            .len()
            .saturating_add(self.selected_context.len());
        self.estimated_input_tokens > 0
            && !self.selected_context.trim().is_empty()
            && self.estimated_input_tokens.max(bytes.div_ceil(4)) <= token_limit
    }
}

#[derive(Serialize)]
pub struct ResponsesRequest {
    pub model: String,
    pub stream: bool,
    pub store: bool,
    pub reasoning: ReasoningSpec,
    pub max_output_tokens: usize,
    pub prompt_cache_key: String,
    pub input: Vec<InputMessage>,
}

impl fmt::Debug for ResponsesRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponsesRequest")
            .field("stream", &self.stream)
            .field("store", &self.store)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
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

#[derive(Serialize)]
#[serde(untagged)]
pub enum InputContent {
    Text(String),
    Parts(Vec<InputPart>),
}

impl fmt::Debug for InputContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(_) => f.write_str("Text(..)"),
            Self::Parts(parts) => f.debug_tuple("Parts").field(parts).finish(),
        }
    }
}

#[derive(Serialize)]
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

impl fmt::Debug for InputPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputPart")
            .field("kind", &self.kind)
            .field("detail", &self.detail)
            .finish_non_exhaustive()
    }
}

impl InputMessage {
    pub(crate) fn user(request: &LlmRequest, image_detail: &'static str) -> Self {
        let mut parts = vec![InputPart {
            kind: "input_text",
            text: Some(request.selected_context.clone()),
            image_url: None,
            detail: None,
        }];
        if let Some(image) = &request.image {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
            parts.push(InputPart {
                kind: "input_image",
                text: None,
                image_url: Some(format!("data:{};base64,{b64}", image.format.mime_type())),
                detail: Some(image_detail),
            });
        }
        Self {
            role: "user",
            content: InputContent::Parts(parts),
        }
    }
}

pub(crate) fn valid_inline_image(image: &LlmImage) -> bool {
    const PNG_SIGNATURE: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10];
    const JPEG_SIGNATURE: &[u8] = &[255, 216, 255];
    let signature = match image.format {
        LlmImageFormat::Png => PNG_SIGNATURE,
        LlmImageFormat::Jpeg => JPEG_SIGNATURE,
    };
    image.bytes.starts_with(signature)
        && image.bytes.len() <= 5 * 1_024 * 1_024
        && image.estimated_tokens > 0
}

impl ResponsesRequest {
    pub(crate) fn validate(
        request: &LlmRequest,
        config: &XaiConfiguration,
    ) -> Result<usize, XaiError> {
        let budget = config.token_budget();
        if !crate::xai::valid_model_id(&config.model)
            || !budget.valid_output(1)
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

        let image_tokens = request.image.as_ref().map_or(0, |img| img.estimated_tokens);

        if request.estimated_input_tokens == 0
            || image_tokens > crate::limits::IMAGE_TOKENS
            || request.estimated_input_tokens > budget.input(request.detailed, image_tokens)
            || request.trusted_instructions.len() + request.selected_context.len() > 131_072
            || request.selected_context.trim().is_empty()
        {
            return Err(XaiError::ContextTooLarge);
        }

        if request
            .image
            .as_ref()
            .is_some_and(|image| !valid_inline_image(image))
        {
            return Err(XaiError::InvalidImage);
        }
        Ok(budget.output(request.detailed))
    }

    pub fn build(request: &LlmRequest, config: &XaiConfiguration) -> Result<Self, XaiError> {
        let output_tokens = Self::validate(request, config)?;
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
                InputMessage::user(request, "high"),
            ],
        })
    }
}

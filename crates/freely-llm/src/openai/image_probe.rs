use super::{OpenAiConfiguration, OpenAiResponsesProvider};
use crate::{
    CredentialStoring, LlmError, LlmEvent, LlmImage, LlmImageFormat, LlmProviding, LlmRequest,
    SharedRequestBudget,
};
use std::{sync::Arc, time::Duration};

pub(crate) const DIGIT_COUNT: usize = 8;
const PROBE_OUTPUT_TOKENS: usize = 128;
const MAX_PROOF_TEXT_BYTES: usize = 128;

// Five-by-seven glyphs, one bit per pixel before scaling. The image contains
// only local generated pixels, with no identifying information or metadata.
const GLYPHS: [[u8; 7]; 10] = [
    [14, 17, 17, 17, 17, 17, 14],
    [4, 12, 4, 4, 4, 4, 14],
    [14, 17, 1, 2, 4, 8, 31],
    [30, 1, 1, 14, 1, 1, 30],
    [2, 6, 10, 18, 31, 2, 2],
    [31, 16, 16, 30, 1, 1, 30],
    [14, 16, 16, 30, 17, 17, 14],
    [31, 1, 2, 4, 8, 8, 8],
    [14, 17, 17, 14, 17, 17, 14],
    [14, 17, 17, 15, 1, 1, 14],
];

pub(crate) async fn verify(
    credentials: Arc<dyn CredentialStoring>,
    exact_model: &str,
    endpoint: &str,
    digits: [u8; DIGIT_COUNT],
) -> Result<(), LlmError> {
    let png = challenge_png(digits).map_err(|_| LlmError::AnswerVerificationFailed)?;
    let expected = digits.map(|digit| b'0' + digit);
    let mut provider = OpenAiResponsesProvider::with_endpoint(
        credentials,
        OpenAiConfiguration {
            vision_supported: true,
            normal_output_tokens: PROBE_OUTPUT_TOKENS,
            detailed_output_tokens: PROBE_OUTPUT_TOKENS,
            ..OpenAiConfiguration::new(exact_model)
        },
        Arc::new(SharedRequestBudget::new(1)),
        endpoint.to_owned(),
    );
    provider.transport.reject_refusals();
    let mut request = LlmRequest::new(
        "Reply with the eight ASCII digits in the image, including any leading zeros. Return only those digits.",
        "Read the code in the attached synthetic image.",
        64,
        "openai-image-input-test",
    );
    request.image = Some(LlmImage::new(png, LlmImageFormat::Png));

    let proof = tokio::time::timeout(Duration::from_secs(20), async {
        let mut stream = provider.stream(request).await?;
        let mut output = String::new();
        while let Some(event) = stream.recv().await {
            match event? {
                LlmEvent::TextDelta(delta) => {
                    if delta.len() > MAX_PROOF_TEXT_BYTES - output.len() {
                        break;
                    }
                    output.push_str(&delta);
                }
                LlmEvent::Completed if output.trim().as_bytes() == expected.as_slice() => {
                    return Ok(())
                }
                LlmEvent::Completed | LlmEvent::Incomplete(_) => break,
                _ => {}
            }
        }
        Err(LlmError::AnswerVerificationFailed)
    })
    .await;
    provider.cancel_all().await;
    proof.unwrap_or(Err(LlmError::AnswerVerificationFailed))
}

pub(crate) fn challenge_png(digits: [u8; DIGIT_COUNT]) -> Result<Vec<u8>, png::EncodingError> {
    const GLYPH_WIDTH: usize = 5;
    const GLYPH_HEIGHT: usize = 7;
    const GAP: usize = 2;
    const MARGIN: usize = 2;
    const SCALE: usize = 8;
    const WIDTH: usize = (DIGIT_COUNT * (GLYPH_WIDTH + GAP) - GAP + 2 * MARGIN) * SCALE;
    const HEIGHT: usize = (GLYPH_HEIGHT + 2 * MARGIN) * SCALE;

    let mut pixels = vec![255u8; WIDTH * HEIGHT];
    for (index, digit) in digits.into_iter().enumerate() {
        let left = (MARGIN + index * (GLYPH_WIDTH + GAP)) * SCALE;
        for (row, bits) in GLYPHS[usize::from(digit)].into_iter().enumerate() {
            for column in 0..GLYPH_WIDTH {
                if bits & (1 << (GLYPH_WIDTH - 1 - column)) != 0 {
                    let x = left + column * SCALE;
                    let y = (MARGIN + row) * SCALE;
                    for line in y..y + SCALE {
                        let start = line * WIDTH + x;
                        pixels[start..start + SCALE].fill(0);
                    }
                }
            }
        }
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, WIDTH as u32, HEIGHT as u32);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(png)
}

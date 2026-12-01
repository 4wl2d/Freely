//! The subset of the public SpeechKit v3 protobuf used by this adapter.
//! https://github.com/yandex-cloud/cloudapi/tree/f700075d1ceafc18f945b879a9968bb9ecff13cd/yandex/cloud/ai/stt/v3

use prost::{Message, Oneof};

pub(super) const RECOGNIZE_STREAMING: &str = "/speechkit.stt.v3.Recognizer/RecognizeStreaming";
pub(super) const STATUS_WORKING: i32 = 1;
pub(super) const STATUS_WARNING: i32 = 2;
pub(super) const STATUS_CLOSED: i32 = 3;

#[derive(Clone, PartialEq, Message)]
pub(super) struct StreamingRequest {
    #[prost(oneof = "RequestEvent", tags = "1, 2")]
    event: Option<RequestEvent>,
}

#[derive(Clone, PartialEq, Oneof)]
enum RequestEvent {
    #[prost(message, tag = "1")]
    Options(StreamingOptions),
    #[prost(message, tag = "2")]
    Audio(AudioChunk),
}

#[derive(Clone, PartialEq, Message)]
struct StreamingOptions {
    #[prost(message, optional, tag = "1")]
    recognition_model: Option<RecognitionModelOptions>,
}

#[derive(Clone, PartialEq, Message)]
struct RecognitionModelOptions {
    #[prost(string, tag = "1")]
    model: String,
    #[prost(message, optional, tag = "2")]
    audio_format: Option<AudioFormatOptions>,
    #[prost(message, optional, tag = "3")]
    text_normalization: Option<TextNormalizationOptions>,
    #[prost(message, optional, tag = "4")]
    language_restriction: Option<LanguageRestrictionOptions>,
    #[prost(int32, tag = "5")]
    audio_processing_type: i32,
}

#[derive(Clone, PartialEq, Message)]
struct AudioFormatOptions {
    #[prost(message, optional, tag = "1")]
    raw_audio: Option<RawAudio>,
}

#[derive(Clone, PartialEq, Message)]
struct RawAudio {
    #[prost(int32, tag = "1")]
    audio_encoding: i32,
    #[prost(int64, tag = "2")]
    sample_rate_hertz: i64,
    #[prost(int64, tag = "3")]
    audio_channel_count: i64,
}

#[derive(Clone, PartialEq, Message)]
struct TextNormalizationOptions {
    #[prost(int32, tag = "1")]
    text_normalization: i32,
}

#[derive(Clone, PartialEq, Message)]
struct LanguageRestrictionOptions {
    #[prost(int32, tag = "1")]
    restriction_type: i32,
    #[prost(string, repeated, tag = "2")]
    language_code: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
struct AudioChunk {
    #[prost(bytes = "vec", tag = "1")]
    data: Vec<u8>,
}

impl StreamingRequest {
    pub(super) fn configure(model: &str, language_code: &str) -> Self {
        let model = RecognitionModelOptions {
            model: model.to_owned(),
            audio_format: Some(AudioFormatOptions {
                raw_audio: Some(RawAudio {
                    audio_encoding: 1, // LINEAR16_PCM
                    sample_rate_hertz: i64::from(super::SAMPLE_RATE),
                    audio_channel_count: 1,
                }),
            }),
            text_normalization: Some(TextNormalizationOptions {
                text_normalization: 1, // TEXT_NORMALIZATION_ENABLED
            }),
            language_restriction: Some(LanguageRestrictionOptions {
                restriction_type: 1, // WHITELIST
                language_code: vec![language_code.to_owned()],
            }),
            audio_processing_type: 1, // REAL_TIME
        };
        Self {
            event: Some(RequestEvent::Options(StreamingOptions {
                recognition_model: Some(model),
            })),
        }
    }

    pub(super) fn audio(data: Vec<u8>) -> Self {
        Self {
            event: Some(RequestEvent::Audio(AudioChunk { data })),
        }
    }
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct StreamingResponse {
    #[prost(message, optional, tag = "2")]
    pub(super) audio_cursors: Option<AudioCursors>,
    #[prost(oneof = "response::Event", tags = "4, 5, 6, 7, 8")]
    pub(super) event: Option<response::Event>,
}

pub(super) mod response {
    use super::*;

    #[derive(Clone, PartialEq, Oneof)]
    pub(in crate::yandex_speechkit) enum Event {
        #[prost(message, tag = "4")]
        Partial(AlternativeUpdate),
        #[prost(message, tag = "5")]
        Final(AlternativeUpdate),
        #[prost(message, tag = "6")]
        EndOfUtterance(EouUpdate),
        #[prost(message, tag = "7")]
        Refinement(FinalRefinement),
        #[prost(message, tag = "8")]
        Status(StatusCode),
    }
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct AudioCursors {
    #[prost(int64, tag = "1")]
    pub(super) received_data_ms: i64,
    #[prost(int64, tag = "3")]
    pub(super) partial_time_ms: i64,
    #[prost(int64, tag = "4")]
    pub(super) final_time_ms: i64,
    #[prost(int64, tag = "5")]
    pub(super) final_index: i64,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct AlternativeUpdate {
    #[prost(message, repeated, tag = "1")]
    pub(super) alternatives: Vec<Alternative>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Alternative {
    #[prost(message, repeated, tag = "1")]
    pub(super) words: Vec<Word>,
    #[prost(string, tag = "2")]
    pub(super) text: String,
    #[prost(int64, tag = "3")]
    pub(super) start_time_ms: i64,
    #[prost(int64, tag = "4")]
    pub(super) end_time_ms: i64,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Word {
    #[prost(int64, tag = "2")]
    pub(super) start_time_ms: i64,
    #[prost(int64, tag = "3")]
    pub(super) end_time_ms: i64,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct EouUpdate {
    #[prost(int64, tag = "2")]
    pub(super) time_ms: i64,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct FinalRefinement {
    #[prost(int64, tag = "1")]
    pub(super) final_index: i64,
    // This supported oneof alternative uses the same wire type as an optional submessage.
    #[prost(message, optional, tag = "2")]
    pub(super) normalized_text: Option<AlternativeUpdate>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct StatusCode {
    #[prost(int32, tag = "1")]
    pub(super) code_type: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_exact_model_and_language_with_mono_16khz_pcm_settings() {
        // StreamingRequest -> StreamingOptions -> RecognitionModelOptions.
        // Pin field numbers and enum values independently of Protobuf decoding.
        let expected = [
            0x0a, 42, 0x0a, 40, 0x0a, 10, b'g', b'e', b'n', b'e', b'r', b'a', b'l', b':', b'r',
            b'c', 0x12, 9, 0x0a, 7, 0x08, 1, 0x10, 0x80, 0x7d, 0x18, 1, 0x1a, 2, 0x08, 1, 0x22, 9,
            0x08, 1, 0x12, 5, b'r', b'u', b'-', b'R', b'U', 0x28, 1,
        ];
        assert_eq!(
            StreamingRequest::configure("general:rc", "ru-RU").encode_to_vec(),
            expected
        );
        assert_eq!(
            StreamingRequest::audio(vec![0, 255]).encode_to_vec(),
            [0x12, 4, 0x0a, 2, 0, 255]
        );
    }

    #[test]
    fn decodes_final_cursors_and_text_with_unknown_fields() {
        // Final at 500 ms; an unsupported server field is skipped.
        let bytes = [
            0x12, 11, 0x08, 0xf4, 3, 0x18, 0xf4, 3, 0x20, 0xf4, 3, 0x28, 1, 0x2a, 9, 0x0a, 7, 0x12,
            2, b'h', b'i', 0x20, 0xf4, 3, 0x50, 7,
        ];
        let result = StreamingResponse::decode(bytes.as_slice()).unwrap();
        assert_eq!(result.audio_cursors.unwrap().final_time_ms, 500);
        let Some(response::Event::Final(update)) = result.event else {
            panic!("expected v3 final");
        };
        assert_eq!(update.alternatives[0].text, "hi");
    }
}

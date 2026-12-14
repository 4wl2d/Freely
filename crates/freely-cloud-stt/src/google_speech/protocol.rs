//! Wire fields for `google.cloud.speech.v2.Speech/StreamingRecognize` from the
//! [Google Cloud Speech V2 schema](https://github.com/googleapis/googleapis/blob/master/google/cloud/speech/v2/cloud_speech.proto).

use crate::pcm::SAMPLE_RATE;
use prost::{Message, Oneof};

pub(super) const END_OF_SINGLE_UTTERANCE: i32 = 1;

#[derive(Clone, PartialEq, Message)]
pub(super) struct StreamingRequest {
    #[prost(string, tag = "3")]
    recognizer: String,
    #[prost(oneof = "RequestBody", tags = "5, 6")]
    body: Option<RequestBody>,
}

impl StreamingRequest {
    pub(super) fn configure(recognizer: String, model: String, language: String) -> Self {
        // Chirp 2 supports word timings. Chirp 3 streaming only provides
        // utterance offsets, and other model IDs can be supplied by the user.
        let features = (model == "chirp_2").then_some(RecognitionFeatures {
            enable_word_time_offsets: true,
        });
        Self {
            recognizer,
            body: Some(RequestBody::Configuration(StreamingConfiguration {
                config: Some(RecognitionConfiguration {
                    explicit_decoding_config: Some(ExplicitDecodingConfiguration {
                        // ExplicitDecodingConfig.AudioEncoding.LINEAR16
                        encoding: 1,
                        sample_rate_hertz: SAMPLE_RATE as i32,
                        audio_channel_count: 1,
                    }),
                    model,
                    language_codes: vec![language],
                    features,
                }),
                streaming_features: Some(StreamingFeatures {
                    interim_results: true,
                }),
            })),
        }
    }

    pub(super) fn audio(pcm: Vec<u8>) -> Self {
        Self {
            recognizer: String::new(),
            body: Some(RequestBody::Audio(pcm)),
        }
    }
}

#[derive(Clone, PartialEq, Oneof)]
enum RequestBody {
    #[prost(bytes, tag = "5")]
    Audio(Vec<u8>),
    #[prost(message, tag = "6")]
    Configuration(StreamingConfiguration),
}

#[derive(Clone, PartialEq, Message)]
struct StreamingConfiguration {
    #[prost(message, optional, tag = "1")]
    config: Option<RecognitionConfiguration>,
    #[prost(message, optional, tag = "2")]
    streaming_features: Option<StreamingFeatures>,
}

#[derive(Clone, PartialEq, Message)]
struct RecognitionConfiguration {
    #[prost(message, optional, tag = "2")]
    features: Option<RecognitionFeatures>,
    // The provider's decoding_config oneof has two variants. Only explicit
    // decoding is legal for the headerless PCM this transport sends.
    #[prost(message, optional, tag = "8")]
    explicit_decoding_config: Option<ExplicitDecodingConfiguration>,
    #[prost(string, tag = "9")]
    model: String,
    #[prost(string, repeated, tag = "10")]
    language_codes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Message)]
struct ExplicitDecodingConfiguration {
    #[prost(int32, tag = "1")]
    encoding: i32,
    #[prost(int32, tag = "2")]
    sample_rate_hertz: i32,
    #[prost(int32, tag = "3")]
    audio_channel_count: i32,
}

#[derive(Clone, Copy, PartialEq, Message)]
struct RecognitionFeatures {
    #[prost(bool, tag = "2")]
    enable_word_time_offsets: bool,
}

#[derive(Clone, Copy, PartialEq, Message)]
struct StreamingFeatures {
    #[prost(bool, tag = "2")]
    interim_results: bool,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct StreamingResponse {
    #[prost(int32, tag = "3")]
    pub(super) speech_event_type: i32,
    #[prost(message, repeated, tag = "6")]
    pub(super) results: Vec<RecognitionResult>,
    #[prost(message, optional, tag = "7")]
    pub(super) speech_event_offset: Option<TimeOffset>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct RecognitionResult {
    #[prost(message, repeated, tag = "1")]
    pub(super) alternatives: Vec<Alternative>,
    #[prost(bool, tag = "2")]
    pub(super) is_final: bool,
    #[prost(message, optional, tag = "4")]
    pub(super) result_end_offset: Option<TimeOffset>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Alternative {
    #[prost(string, tag = "1")]
    pub(super) transcript: String,
    #[prost(float, tag = "2")]
    pub(super) confidence: f32,
    #[prost(message, repeated, tag = "3")]
    pub(super) words: Vec<WordInfo>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct WordInfo {
    #[prost(message, optional, tag = "1")]
    pub(super) start_offset: Option<TimeOffset>,
    #[prost(message, optional, tag = "2")]
    pub(super) end_offset: Option<TimeOffset>,
    #[prost(string, tag = "3")]
    pub(super) word: String,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub(super) struct TimeOffset {
    #[prost(int64, tag = "1")]
    pub(super) seconds: i64,
    #[prost(int32, tag = "2")]
    pub(super) nanos: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_audio_encode_using_v2_tags() {
        let config = StreamingRequest::configure("scope".into(), "chirp_3".into(), "en-US".into());
        assert_eq!(
            config.encode_to_vec().as_slice(),
            b"\x1a\x05scope\x32\x1f\x0a\x19\x42\x07\x08\x01\x10\x80\x7d\x18\x01\x4a\x07chirp_3\x52\x05en-US\x12\x02\x10\x01".as_slice(),
        );
        let audio = StreamingRequest::audio(vec![0x00, 0x80, 0xff, 0x7f]);
        assert_eq!(audio.encode_to_vec(), [0x2a, 0x04, 0x00, 0x80, 0xff, 0x7f]);
    }

    #[test]
    fn chirp_2_requests_word_offsets() {
        let request = StreamingRequest::configure("scope".into(), "chirp_2".into(), "ru-RU".into());
        let Some(RequestBody::Configuration(config)) = request.body else {
            panic!("expected streaming configuration");
        };
        assert_eq!(
            config.config.unwrap().features,
            Some(RecognitionFeatures {
                enable_word_time_offsets: true,
            })
        );
    }

    #[test]
    fn decodes_final_word_and_single_utterance_end() {
        let response = StreamingResponse::decode(
            b"\x32\x1a\x0a\x12\x0a\x02hi\x1a\x0c\x0a\x02\x08\x01\x12\x02\x08\x02\x1a\x02hi\x10\x01\x22\x02\x08\x02"
                .as_slice(),
        )
        .unwrap();
        let [result] = response.results.as_slice() else {
            panic!("expected one result");
        };
        assert!(result.is_final);
        assert_eq!(result.result_end_offset.unwrap().seconds, 2);
        let [alternative] = result.alternatives.as_slice() else {
            panic!("expected one alternative");
        };
        assert_eq!(alternative.transcript, "hi");
        let [word] = alternative.words.as_slice() else {
            panic!("expected one word");
        };
        assert_eq!(word.word, "hi");
        assert_eq!(word.start_offset.unwrap().seconds, 1);
        assert_eq!(word.end_offset.unwrap().seconds, 2);

        let event = StreamingResponse::decode(b"\x18\x01\x3a\x02\x08\x02".as_slice()).unwrap();
        assert_eq!(event.speech_event_type, END_OF_SINGLE_UTTERANCE);
        assert_eq!(event.speech_event_offset.unwrap().seconds, 2);
        assert!(event.results.is_empty());
    }
}

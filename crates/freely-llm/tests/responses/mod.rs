use chrono::{TimeZone, Utc};
use freely_llm::*;

#[test]
fn sse_all_byte_boundaries_preserve_unicode_and_multiple_events() {
    let input = b": heartbeat\r\nevent: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"caf\xC3\xA9 \xF0\x9F\x91\x8B\"}\r\n\r\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n";
    for split in 0..=input.len() {
        let mut parser = SseParser::default();
        let mut decoder = ResponsesStreamDecoder::default();
        let mut events = parser.append_bytes(&input[..split]).unwrap();
        events.extend(parser.append_bytes(&input[split..]).unwrap());
        let mut out = Vec::new();
        for ev in &events {
            out.extend(decoder.decode(ev).unwrap());
        }
        assert_eq!(
            out,
            vec![LlmEvent::TextDelta("café 👋".into()), LlmEvent::Completed]
        );
        assert!(decoder.is_terminal());
    }
}

#[test]
fn sse_multiline_data_bom_and_bare_cr() {
    let mut parser = SseParser::default();
    let events = parser
        .append_bytes("\u{feff}: comment\rdata: {\rdata: \"type\":\"response.output_text.delta\",\rdata: \"delta\":\"yes\"}\r\r".as_bytes())
        .unwrap();
    let mut decoder = ResponsesStreamDecoder::default();
    let out: Vec<_> = events
        .iter()
        .flat_map(|e| decoder.decode(e).unwrap())
        .collect();
    assert_eq!(out, vec![LlmEvent::TextDelta("yes".into())]);
}

#[test]
fn sse_unknown_events_and_reasoning_are_never_answer_text() {
    let mut decoder = ResponsesStreamDecoder::default();
    for json in [
        r#"{"type":"response.reasoning_text.delta","delta":"private"}"#,
        r#"{"type":"response.future","delta":{"novel":true}}"#,
    ] {
        assert!(decoder
            .decode(&SseEvent {
                name: None,
                data: json.into()
            })
            .unwrap()
            .is_empty());
    }
}

#[test]
fn sse_incomplete_and_usage_remain_typed() {
    let mut decoder = ResponsesStreamDecoder::default();
    let json = r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":10,"output_tokens":20,"total_tokens":30,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":7}}}}"#;
    let out = decoder
        .decode(&SseEvent {
            name: None,
            data: json.into(),
        })
        .unwrap();
    assert_eq!(
        out,
        vec![
            LlmEvent::Usage(LlmUsage {
                input_tokens: Some(10),
                output_tokens: Some(20),
                total_tokens: Some(30),
                cached_input_tokens: Some(4),
                reasoning_tokens: Some(7),
            }),
            LlmEvent::Incomplete(LlmIncompleteReason::OutputLimit),
        ]
    );
}

#[test]
fn sse_invalid_utf8_rejected_instead_of_replacement() {
    let mut parser = SseParser::default();
    assert_eq!(
        parser.append_bytes(&[100, 97, 116, 97, 58, 32, 0xC3, 0x28, 10]),
        Err(XaiError::MalformedStream)
    );
    let mut partial = SseParser::default();
    assert!(partial.append_bytes(&[0xF0, 0x9F]).unwrap().is_empty());
    assert_eq!(partial.finish(), Err(XaiError::MalformedStream));
}

#[test]
fn sse_bound_covers_long_lines_and_many_fields() {
    let mut long_line = SseParser::new(16);
    assert_eq!(
        long_line.append_bytes(&[b'x'; 17]),
        Err(XaiError::MalformedStream)
    );
    let mut many = SseParser::new(16);
    assert_eq!(
        many.append_bytes(b"data:\ndata:\ndata:\n"),
        Err(XaiError::MalformedStream)
    );
}

#[test]
fn sse_empty_event_name_uses_default_message_type() {
    let data = b"event: stale\nevent:\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";
    let mut parser = SseParser::default();
    let event = parser.append_bytes(data).unwrap().pop().unwrap();
    assert_eq!(event.name, None);
    assert_eq!(
        ResponsesStreamDecoder::default().decode(&event),
        Ok(vec![LlmEvent::TextDelta("hello".into())])
    );
}

#[test]
fn sse_malformed_terminal_and_out_of_order_events_fail() {
    for json in [
        "not json",
        r#"{"type":"response.output_text.delta"}"#,
        r#"{"type":"response.completed","response":{"status":"incomplete"}}"#,
    ] {
        let mut decoder = ResponsesStreamDecoder::default();
        assert_eq!(
            decoder.decode(&SseEvent {
                name: None,
                data: json.into()
            }),
            Err(XaiError::MalformedStream)
        );
    }
    let mut decoder = ResponsesStreamDecoder::default();
    let ev = SseEvent {
        name: None,
        data: r#"{"type":"response.output_text.delta","delta":"a","sequence_number":1}"#.into(),
    };
    decoder.decode(&ev).unwrap();
    assert_eq!(decoder.decode(&ev), Err(XaiError::MalformedStream));
}

#[test]
fn sse_provider_failure_legacy_done_and_eof() {
    let mut failed = ResponsesStreamDecoder::default();
    assert_eq!(
        failed.decode(&SseEvent {
            name: None,
            data: r#"{"type":"response.failed","response":{"status":"failed"}}"#.into()
        }),
        Err(XaiError::ProviderFailure)
    );
    let mut done = ResponsesStreamDecoder::default();
    assert_eq!(
        done.decode(&SseEvent {
            name: None,
            data: "[DONE]".into()
        }),
        Err(XaiError::EarlyEof)
    );
    let mut parser = SseParser::default();
    assert!(parser
        .append_bytes(br#"data: {"type":"response.completed","response":{"status":"completed"}}"#)
        .unwrap()
        .is_empty());
    parser.finish().unwrap();
}

#[test]
fn providers_report_the_same_text_budget_their_request_builders_enforce() {
    use std::sync::Arc;
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let mut openai = OpenAiConfiguration::new("model");
    let mut gemini = GeminiConfiguration::new("model");
    let mut anthropic = AnthropicConfiguration::new("model");
    let context = 6_144;
    openai.model_context_limit = context;
    gemini.model_context_limit = context;
    anthropic.model_context_limit = context;
    let xai = XaiConfiguration {
        normal_output_tokens: 1_024,
        detailed_output_tokens: 4_096,
        model_context_limit: context,
        ..XaiConfiguration::default()
    };
    let providers: [Box<dyn LlmProviding>; 4] = [
        Box::new(OpenAiResponsesProvider::new(
            credentials.clone(),
            openai,
            Arc::default(),
        )),
        Box::new(GeminiProvider::new(
            credentials.clone(),
            gemini,
            Arc::default(),
        )),
        Box::new(AnthropicMessagesProvider::new(
            credentials.clone(),
            anthropic,
            Arc::default(),
        )),
        Box::new(XaiResponsesProvider::new(credentials, xai, Arc::default())),
    ];
    for provider in providers {
        assert_eq!(provider.input_token_limit(false), 4_096);
        assert_eq!(provider.input_token_limit(true), 1_024);
    }
}

#[tokio::test]
async fn visual_prompt_limits_reserve_image_tokens_before_the_request_is_built() {
    use std::sync::Arc;
    // Empty synthetic stores identify requests that reached authentication
    // without making any provider connection.
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let mut openai = OpenAiConfiguration::new("fixture");
    openai.vision_supported = true;
    let xai = XaiConfiguration {
        normal_output_tokens: 1_024,
        detailed_output_tokens: 4_096,
        model_context_limit: 24_000,
        ..XaiConfiguration::default()
    };
    let providers: [Box<dyn LlmProviding>; 2] = [
        Box::new(OpenAiResponsesProvider::new(
            credentials.clone(),
            openai,
            Arc::default(),
        )),
        Box::new(SelectedLlmProvider::build(credentials, false, xai, Arc::default()).unwrap()),
    ];
    for provider in providers {
        for (detailed, expected) in [(false, 13_952), (true, 10_880)] {
            assert_eq!(provider.input_token_limit(detailed), 16_000);
            let limit = provider.visual_input_token_limit(detailed);
            let mut request = LlmRequest::new("fixture", "text", limit, "fixture");
            request.detailed = detailed;
            request.image = Some(LlmImage::new(
                vec![137, 80, 78, 71, 13, 10, 26, 10],
                LlmImageFormat::Png,
            ));
            assert!(matches!(
                provider.stream(request.clone()).await,
                Err(LlmError::OpenAi(OpenAiError::MissingCredential)
                    | LlmError::Xai(XaiError::MissingCredential))
            ));
            assert_eq!(limit, expected);
            request.estimated_input_tokens += 1;
            assert!(matches!(
                provider.stream(request).await,
                Err(LlmError::OpenAi(OpenAiError::ContextTooLarge)
                    | LlmError::Xai(XaiError::ContextTooLarge))
            ));
        }
    }
}

#[test]
fn responses_request_privacy_fields_and_budgets() {
    let req = LlmRequest::new(
        "Trusted instructions",
        "Only selected meeting text",
        100,
        "opaque-session",
    );
    let built = ResponsesRequest::build(&req, &XaiConfiguration::default()).unwrap();
    let val = serde_json::to_value(&built).unwrap();
    assert_eq!(val["store"], serde_json::json!(false));
    assert_eq!(val["stream"], serde_json::json!(true));
    assert_eq!(val["model"], serde_json::json!("grok-4.6"));
    assert_eq!(val["max_output_tokens"], serde_json::json!(4096));
    assert_eq!(val["reasoning"]["effort"], serde_json::json!("low"));
    assert_eq!(val["prompt_cache_key"], serde_json::json!("opaque-session"));
    for absent in [
        "tools",
        "tool_choice",
        "previous_response_id",
        "include",
        "metadata",
    ] {
        assert!(val.get(absent).is_none());
    }

    let mut png_req = req.clone();
    png_req.estimated_input_tokens = 16_000;
    png_req.image = Some(LlmImage::new(
        vec![137, 80, 78, 71, 13, 10, 26, 10],
        LlmImageFormat::Png,
    ));
    let json = serde_json::to_string(
        &ResponsesRequest::build(&png_req, &XaiConfiguration::default()).unwrap(),
    )
    .unwrap();
    assert!(json.contains("input_image") && json.contains("base64,") && !json.contains("https:"));

    png_req.estimated_input_tokens = 16_001;
    assert_eq!(
        ResponsesRequest::build(&png_req, &XaiConfiguration::default()).unwrap_err(),
        XaiError::ContextTooLarge
    );

    let mut bad_img = req;
    bad_img.image = Some(LlmImage::new(b"secret text".to_vec(), LlmImageFormat::Png));
    assert_eq!(
        ResponsesRequest::build(&bad_img, &XaiConfiguration::default()).unwrap_err(),
        XaiError::InvalidImage
    );
}

#[test]
fn xai_retry_after_accepts_seconds_and_http_dates() {
    let epoch = Utc.timestamp_opt(0, 0).unwrap();
    assert_eq!(
        XaiResponsesProvider::http_error(401, None, epoch),
        XaiError::Unauthorized { status: 401 }
    );
    assert_eq!(
        XaiResponsesProvider::parse_retry_after(Some("3"), epoch),
        Some(3.0)
    );
    assert_eq!(
        XaiResponsesProvider::parse_retry_after(Some("nan"), epoch),
        None
    );
    assert_eq!(
        XaiResponsesProvider::parse_retry_after(Some("Thu, 01 Jan 1970 00:00:09 GMT"), epoch),
        Some(9.0)
    );
    assert_eq!(
        XaiResponsesProvider::retry_delay(
            &XaiError::RateLimited {
                retry_after: Some(9.0)
            },
            0,
            0.8
        ),
        9.0
    );
}

#[test]
fn debug_output_hides_raw_stream_frames_and_answer_deltas() {
    let frame = SseEvent {
        name: Some("provider-marker".into()),
        data: "credential-marker".into(),
    };
    let answer = LlmEvent::TextDelta("meeting-marker".into());
    let diagnostic = format!("{frame:?} {answer:?}");
    for marker in ["credential-marker", "provider-marker", "meeting-marker"] {
        assert!(!diagnostic.contains(marker));
    }
}

#[test]
fn debug_output_never_contains_meeting_text_or_the_cached_prompt() {
    let mut request = LlmRequest::new("trusted-marker", "meeting-marker", 10, "user-marker");
    request.image = Some(LlmImage::new(
        vec![137, 80, 78, 71, 13, 10, 26, 10],
        LlmImageFormat::Png,
    ));
    let wire = ResponsesRequest::build(&request, &XaiConfiguration::default()).unwrap();
    let debug = format!("{request:?} {wire:?} {:?}", wire.input);
    for marker in [
        "trusted-marker",
        "meeting-marker",
        "user-marker",
        "iVBORw0KGgo=",
    ] {
        assert!(!debug.contains(marker));
    }
}

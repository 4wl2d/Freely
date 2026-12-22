# Debugging Freely Desktop

First identify the owner of the missing result. A window, a meeting and a
speech worker can all start and stop independently. The
[architecture guide](architecture.md) shows where their messages cross
process boundaries.

## Start with a local reproduction

For a full window or meeting reproduction, [use a disposable Mac guest](isolated-macos-tests.md).
It keeps screenshots, geometry, sanitized status and failure details in one
private output directory. The ordinary host tests below cover pure logic.

Run commands from the root. The first two use scripted capture and providers.
The third tests a real AppKit editor with synthetic marked text on macOS,
without opening a window.

```sh
cargo test --locked -p freely-app --test coordinator_tests answers::screen
cargo test --locked -p freely-app --test coordinator_tests meeting::pause
cargo run --locked -p freely-desktop --bin spike_b_gpui -- --input-smoke
```

For a macOS development bundle, `./script/build_and_run.sh --build-only` prints
its absolute path. Set `app` to that path. The launcher can report status
without starting a new host.

```sh
"$app/Contents/MacOS/Freely" --help
"$app/Contents/MacOS/Freely" --status
```

A `null` result means there is no reachable host. Use
`./script/build_and_run.sh --verify` to open a fresh build after quitting
Freely. On Windows, use the [native setup](../script/windows/README.md) and
run `cargo run --locked -p freely-desktop --features whisper-local` in that shell.

## Narrow down a symptom

| Symptom | First check | Where to trace it |
| --- | --- | --- |
| Hide works but the shortcut does nothing | In `--status`, look for `hotkeys[].action == "toggleOverlay"`. For `⌘\` the key code is `42`, modifiers `1` and registration status `0`. A disabled optional event tap is normal. For `-9878`, check whether another app or Freely action already uses the chord. If an older host still owns the socket, finish the meeting, quit Freely and reopen the installed app. | [Native registration](../crates/freely-mac-host/src/bin/freely_mac_host/host/quartz/carbon.rs) and [event dispatch](../crates/freely-mac-host/src/bin/freely_mac_host/host/run_loop.rs) |
| Microphone permission fails before macOS asks | Inspect the audio-input entitlement on both Freely.app and the nested FreelySession.app. Check their microphone usage strings and try a fresh test guest. | [Bundle signing](../script/rust_macos_bundle.sh) and [native capture](../crates/freely-desktop/src/bin/freely_mac_session/service/native_capture.rs) |
| Host responds but no panel appears | Is sharing locked, or did the panel exit before its first snapshot? | [Mac panel lifecycle](../crates/freely-mac-host/src/bin/freely_mac_host/host/panel.rs) and [Windows resident owner](../crates/freely-desktop/src/windows_app/resident_panel.rs) |
| Start remains pending | Inspect the committed settings revision, speech consent and model readiness. Reproduce a second Start or cancellation while preparation is waiting. | [Mac preparation](../crates/freely-desktop/src/bin/freely_mac_session/service/preparation.rs) and [Windows preparation](../crates/freely-desktop/src/windows_app/meeting_start.rs) |
| One source is silent | Check its selected device, permission, pause state, source epoch, input level and dropped duration independently of the other source. | [Source startup](../crates/freely-app/src/session/capture.rs) and [audio ingress](../crates/freely-audio/src/ingress.rs) |
| Words disappear or a question is missed | Compare partial and final segment IDs, revisions, source gaps and capture timestamps. Check ticks during silence. | [Transcript reconciliation](../crates/freely-core/src/transcript.rs) and [question detection](../crates/freely-core/src/questions.rs) |
| The wrong answer is visible | Compare the active generation with the displayed and frozen identities. Check invalidated evidence before retrying a provider. | [Answer controls](../crates/freely-app/src/generation/controls.rs) and [stream handling](../crates/freely-app/src/generation/stream.rs) |
| A saved setting reverts | Compare the original draft, writer-locked document and committed readback. For credentials also compare the endpoint and credential ID locally. | [Settings workflow](integration-settings.md) |
| End is slow | Separate provider cancellation, capture retirement, worker exit and the last UI receipt. Check child exit and queue counters. | [Mac meeting loop](../crates/freely-desktop/src/bin/freely_mac_session/service/meeting.rs) and [Windows teardown](../crates/freely-desktop/src/windows_app/meeting_end.rs) |

## Interpret timing and diagnostics

Use **Save diagnostics…** under Diagnostics in Settings. Share
only the relevant error codes, state and counters after reviewing the output. Do not attach raw meeting
text, tokens, authorization URLs, private file paths or screen captures to a
public issue. [Diagnostic event types](../crates/freely-diag/src) define which
fields can be recorded.

For one generation, compare `llm.provider_request_admitted`,
`llm.provider_first_text` and `llm.first_text_published`. These record the
provider call, the first nonblank text accepted by the coordinator and the
update to answer state. Paint comes later. An opt-in
[scene trace](../crates/freely-desktop/src/scene_trace.rs) records
`scene_painted`. To measure what became readable, use the
[compositor review procedure](benchmarks.md#bind-reviewed-frames-to-visibility).
A participant's view still requires a separate receiver check.

For a gap in a two-source replay, inspect `gap_samples`, `dropped_seconds`
and `max_queued_seconds` for the affected source. The replay also records
`deferred_partials` and `max_inference_seconds`. A deferred partial can
complete normally. The maximum includes time waiting for the shared worker
and delivery of a successful result. Reproduce a slow worker and shutdown
without a device using `cargo test --locked -p freely-audio --test windowed_backpressure`.

If `dropped_seconds` is zero and a `decodingFailure` gap appears, inspect
`worker_incidents` and `observed_worker_pids`. A request write timeout means
the worker could not receive the PCM window in time. A response read timeout
means the request was sent and a reply was overdue. The
[Mac socket setup](../crates/freely-platform-mac/src/coreml_process/socket.rs)
buffers a burst of PCM so the reader can keep up across scheduler delays.
Both deadlines still apply. Check that the previous process exited and
that the replacement transcribes newly captured audio.

For a repeatable CPU or memory issue, include the model and input hashes,
machine, OS, build profile and concurrent workloads. Start with
[the measurement guide](../Benchmarks/STT/README.md). The
[Swift diagnostic commands](archive/swift-preview/debugging.md) apply to
archived revisions only.

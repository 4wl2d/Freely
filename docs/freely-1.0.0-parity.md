# Freely 1.0.0 migration parity

The release branch builds on the preserved Rust intake at `8afcbcf`. Source coverage and candidate acceptance are tracked against the same product requirements.

## Preserved inputs

| Input | Revision and local recovery ref |
| --- | --- |
| Original local `main` | `fafe771`, parent of the November snapshot |
| Fetched `origin/main` | `4f79b8f`, `refs/freely-snapshots/1.0.0/origin-main` |
| November Rust work on the original checkout | `0d6121c`, `refs/freely-snapshots/1.0.0/november-rust` |
| October Assistant and provider work | `a5e166a`, `refs/freely-snapshots/1.0.0/october-assistant` |
| September panel and Presentation work | `1d05178`, `refs/freely-snapshots/1.0.0/september-presentation`. The six local commits follow `5d18b6f`. |
| Rust intake on the release branch | `8afcbcf`, directly on `4f79b8f` |

The intake carried forward 115 changed paths, including the existing `.gitignore` change. The integrator verified their SHA-256 hashes against the local snapshot. The hash manifest is kept locally. The fetched `main` added Swift dependency updates and an artifact action update over `fafe771`.

## Integrated Rust paths

| Capability | Current implementation | Candidate evidence still needed |
| --- | --- | --- |
| Local meeting | Both desktop targets prepare selected audio sources, verify the Parakeet install and start capture by explicit action. The common coordinator supports the four quick actions and keeps their results separate from the transcript. Windows adds a compact meeting bar. Both platforms can export a retained transcript or current completed summary before ending. | Clean first run, real microphone and application audio, focus, screen reader and IME on the minimum client OS, and native export and cancellation. |
| API-key answers | OpenAI, Anthropic, Gemini, xAI, DeepSeek, Mistral, Groq and OpenRouter have named, key-scoped connections through the [desktop adapter](../crates/freely-llm/src/desktop_api_answer.rs). Both setup surfaces load exact model IDs and use a short explicit request before saving a selection. | Native vault and model selection on signed packages. Live success and failure cases for each named integration. |
| Plan accounts | Both answer settings surfaces support ChatGPT browser sign-in, account-scoped catalogs, separate plan approval, exact model verification and disconnect. The meeting pins the verified account and model and renews its grant through the existing transport rate and cancellation controls. Native per-account adapters use [Keychain and DPAPI](../crates/freely-llm/src/chatgpt_plan_vault.rs). Grok Build support is present in the earlier Rust runtime. | Signed native vault access, live ChatGPT sign-in and plan-rate acceptance, and Grok Build desktop setup and activation. |
| Local answers | Ollama, LM Studio and llama-server use a [loopback connection](../crates/freely-llm/src/local_answer.rs) with exact model selection. | Native end-to-end runs across the local profiles and the explicit custom-server flow. |
| Speech engines | Parakeet is wired to both platforms. [Whisper](../crates/freely-stt/src/whisper_cpp.rs) has a CPU engine and verified model index. Deepgram, OpenAI Realtime, AssemblyAI, ElevenLabs Scribe and Mistral Voxtral are selectable on both platforms with scoped credentials, no-audio connection checks and per-meeting consent. The [chunked adapter](../crates/freely-cloud-stt/src/chunked.rs) sends completed WAV utterances to explicitly configured file-transcription endpoints. | Whisper selection and production packaging, desktop integration of the chunked route, remaining speech integrations, live cloud consent, and accuracy and latency on the release corpora. |
| Screen input | OpenAI settings test image input with a synthetic PNG on both platforms. The saved proof is tied to the credential scope and exact model. Both panels preview a window, display or region. The user can approve one frame or enable automatic context separately for questions referring to the selected source. | Native permission and source-loss acceptance, Windows region geometry on mixed-DPI displays, and live image delivery. |
| Separate Presentation | macOS and Windows have dedicated outputs for an explicitly selected external window. Composition uses the source frames and a separately approved completed answer. Both whole-display locks require output teardown and native visibility checks. | Native source loss, restart behavior and output isolation, with recipient checks in Meet, Zoom and Teams. |
| Installation | The [native matrix](../.github/workflows/rust.yml) builds GPUI, native packages and installer provenance. The unsigned [Windows MSI jobs on 622e6a1](https://github.com/4wl2d/Freely/actions/runs/46637874646) installed each architecture, drew two frames and loaded packaged ONNX Runtime. The hosted x64 check used Windows Server. | Signed packages on the minimum client OS and clean upgrade. |

## Rust intake behavior

The Swift source references use `revision:path` so they can be inspected with `git show` from a checkout containing the preserved refs.

| Capability | Swift reference behavior | Rust intake and remaining work |
| --- | --- | --- |
| Session and two audio sources | `4f79b8f:docs/architecture.md` and `Freely/{App/SessionCoordinator,Infrastructure/Audio/NativeAudioCapture}.swift` describe independent capture, queues, source failures and teardown. | `freely-app/src/session.rs` and `freely-audio/src/pipeline.rs` provide coordinator, bounded ingress, per-source processing and windowed transcription. The Mac service binds Core Audio and local speech. `freely-platform-win/src/wasapi_capture.rs` has microphone and loopback adapters. Exercise device/app selection, pause, device loss, permission loss and shutdown on both native hosts. |
| Local and cloud speech | `4f79b8f:docs/stt-gate.md` and `Freely/Infrastructure/SpeechRecognition/` establish the local Parakeet path and regression coverage. | `freely-stt` contains the model installer and windowed worker interface. Platform crates have Core ML and ONNX Runtime Parakeet adapters. The baseline lacks the incremental speech contract, multilingual Whisper profiles, and the required cloud adapters and consent. Verify the download and offline path on all three target architectures. |
| Conversation and generation | `4f79b8f:docs/architecture.md` and `Tests/Generation/SelectedContextCorrectionTests.swift` specify bounded context, provenance and cancellation of stale answers. October `eafd3fb` adds immutable provider snapshots and editable global instructions. | `freely-core` has transcript revisions, context and question state. `freely-app/src/generation.rs` has generation identity and cancellation. The session currently exposes a manual Ask. Verify all four quick actions, locale and profile selection, visible streaming milestones, and explicit retry after interruption. |
| Answer providers and identity | Main ships Grok Build and xAI key routes. October `a5e166a:docs/integration-settings.md` and `Freely/Infrastructure/{OpenAI,OpenAISubscription,LocalLLM,Networking}/` cover OpenAI Responses, PKCE account admission, exact model IDs, explicit plan use and bounded local adapters. | `freely-llm` contains Grok Build, xAI Responses streaming, and xAI OAuth. Port October account and catalog behavior, add the remaining named direct/compatible and local routes, then check each adapter with contract fixtures and a live candidate run. Keep route, recipient and billing explicit. |
| Onboarding and panels | `a5e166a:docs/unified-panel.md` records explicit Start, answer-first layout, retained editor/transcript, separate Settings and setup that does not initiate capture. `46a69d3` adds draggable vacant chrome and attached Actions. | The Mac GPUI preview has Start/End/Hide, Ask, and answer and transcript views with a native question editor. Finish source/model preparation, compact meeting bar, settings, RU/EN localization, export, and accessible keyboard and screen-reader flows. Validate focus, selection, scroll, IME and multi-display recovery with real windows. |
| Image consent | `4f79b8f:Freely/Infrastructure/ScreenCapture/NativeScreenCapture.swift` captures the selected source and fences late callbacks. October gates it on positively supported vision. | `freely-core/src/visual.rs` carries session/selection guards. The Mac session injects `DisabledScreenCapture`. Add native capture, preview, route and capability checks, and immediate invalidation on source change, revocation and End. |
| Separate Presentation and display sharing | `4f79b8f:Freely/Presentation/Presentation/PresentationCoordinator.swift` owns separate capture, composition and revisions for `Freely Presentation`. `1d05178:docs/window-workflow-e2e-2026-09-22.md` records actual local window checks and receiver gaps. | The Rust Mac host has a persisted full-display hiding lock in `freely_mac_host/{host,state}.rs`. The separate Rust Presentation output and Windows capture path remain open. Validate neutral output on source loss and the lock across host restart. Collect recipient observations in Meet, Zoom and Teams. |
| Settings and secrets | `a5e166a:docs/assistant-contract.md` defines separate routing, credential and model state. `00f5755` persists disconnect after the old writer has quiesced. `14433f3` centralizes preference notifications and keeps setup-time window updates. | The baseline still uses Swift-shaped schema 3, `preferences.json` and legacy import helpers. Use the dedicated Freely Desktop schema 1 path and connection/account secret namespace. Verify atomic recovery, durable disconnect, prior file preservation and a separately verified model cache. |
| Native runtime and installation | `4f79b8f:docs/architecture.md` describes the Swift Mac application and preview packaging. | Rust splits the Mac host, panel and service with a Core ML worker. The Windows desktop entry still prints `freely-desktop`. `script/package_rust_preview.sh` has Preview bundle IDs and a Swift resource path. Ship the normal Rust app with pinned CI, Developer ID DMG, signed native x64/ARM64 MSIs, checksums, licensing, release notes and version check. Verify minimum-OS installation and launch from a regular user environment. |

## September commit coverage

| Commit | Transfer or evidence |
| --- | --- |
| `00f5755` | Join pending preference writes before persisting a disconnected subscription state. Port the shutdown/relaunch regression. |
| `14433f3` | Use one preference update owner so bindings do not schedule duplicate writes and notifications. |
| `ea8afd4` | Removed unused screen-capture protocol. Preserve tested capture behavior through the Rust adapter boundary. |
| `4404f5a` | Preserve the recorded core helper contracts and native regression evidence. |
| `46a69d3` | Verify free-area window dragging, attached Actions placement, keyboard focus restoration, and Hide clearing both windows. |
| `1d05178` | Historical local screenshots and explicit gaps around real capture grants and receiver visibility. Run candidate checks independently. |

## Historical measurements

- The November macOS Rust run reported 162 passing tests and two skipped system credential-store checks. Rerun the integrated candidate on the required platforms and exercise both native secret stores.
- The direct Core ML AMI spike reported 23.49% held-out remote WER. Its memory unload gate failed. A 60-second headless soak and an accelerated four-hour domain replay provide fixture evidence. Neither runs the installed app for four hours at real pace. [AMI spike](../Benchmarks/results/phase0-spike-a-stt-ami.json) · [60-second soak](../Benchmarks/results/rust-phase2-soak-60s.json) · [Core replay](../Benchmarks/results/rust-core-replay-4h.json)
- The intake brief records a prior 8.92–9.09 MiB macOS hidden-idle result and a separate 12.45% four-hour memory increase in the local Parakeet run. The candidate requires ten End/Hide cycles within 30 MiB at +2 s and +30 s, less than 5% four-hour growth after warmup, and session teardown within 2 s.
- Re-run accuracy and end-to-end latency on the frozen English regression corpus and independently annotated RU/EN/mixed corpora. Record captured audio timing, transcription partial/final timing, provider request and response timing, and first visible text. Retain misses, failures, empty outputs and platform details with the results.

# Freely Desktop architecture

Start with the **meeting**. Both apps create a
[SessionCoordinator](../crates/freely-app/src/session.rs) with native capture,
speech and answer adapters. It owns the meeting until End. The window can hide,
return or show a different page without starting a new conversation.

For a short executable example of the domain layer, read
[freely-core/src/lib.rs](../crates/freely-core/src/lib.rs).
For an end-to-end example without a microphone, follow
[the coordinator fixtures](../crates/freely-app/tests/coordinator_tests.rs).

## Startup and process ownership

### macOS

1. Finder starts [the launcher](../crates/freely-mac-host/src/bin/freely_mac_launcher.rs)
   inside `Freely.app`. It contacts the per-user host over a local socket.
   An action such as Show can start a missing host. Status is a read-only query.
2. [The resident host](../crates/freely-mac-host/src/bin/freely_mac_host/host.rs)
   owns the socket, child handles, shortcuts and display-sharing state.
   The main thread consumes events and decides which helper to start or retire.
   [Panel delivery](../crates/freely-mac-host/src/bin/freely_mac_host/host/panel)
   and [meeting startup](../crates/freely-mac-host/src/bin/freely_mac_host/host/session/start.rs)
   have different lifetimes.
3. [The panel](../crates/freely-desktop/src/bin/freely_mac_panel/main.rs)
   opens GPUI on the first Show. Subsequent Show requests restore the
   existing window. [PanelView](../crates/freely-desktop/src/bin/freely_mac_panel/view.rs)
   renders the panel and Settings from one entity. [The dispatcher](../crates/freely-desktop/src/bin/freely_mac_panel/runtime/dispatch.rs)
   handles host messages, user commands and worker results in order.
   AppKit owns native text composition, focus and accessibility.
4. Start creates [a session helper](../crates/freely-desktop/src/bin/freely_mac_session/main.rs).
   Its [service](../crates/freely-desktop/src/bin/freely_mac_session/service.rs)
   runs AppKit on the main thread and the meeting on Tokio. Preparation verifies
   the saved choices and obtains the selected adapters. The [meeting loop](../crates/freely-desktop/src/bin/freely_mac_session/service/meeting.rs)
   processes commands and interruptions and sends snapshots through the host.

The session executable also supplies isolated worker roles for speech and account
operations. Keep its stdout available for the [host protocol](../crates/freely-mac-host/src/protocol.rs).
The launcher, host, panel and session binaries are assembled together by
[the macOS bundle script](../script/rust_macos_bundle.sh).

For ChatGPT, the host checks the panel, account settings helper, credential
owner and meeting helper before exchanging commands. The session helper
checks its direct parent and the private meeting channels in return.
[Admission](../crates/freely-llm/src/macos_plan_admission.rs) checks the
installed sibling path, user, process relationship, start time and running
code against the pinned code directory hash (CDHash).

Developer ID builds require Apple’s certificate chain and the same team.
For ad hoc Desktop builds, [the packager](../script/SignPlanHelpers.swift)
generates a one-time Ed25519 key in memory. It seals the public key in each
helper’s Info.plist, signs the three final CDHashes in role order and discards
the private key. Each verifier checks the record against its own running
identity as well as its peer. Copying a helper into another set or replacing
the record breaks that check. This binds helpers within one build. It cannot
authenticate a publisher, detect wholesale replacement of all executables
or provide Gatekeeper trust. Verify downloads against the release checksum.

The DMG build runs `FreelyHost --verify-plan-helpers` on the mounted image.
It checks the panel on disk and launches the session for mutual verification
without credentials, audio or network access. The ad hoc build also checks
that replacing the session and re-signing a staging copy fails admission.

### Windows

1. [main.rs](../crates/freely-desktop/src/main.rs) enters
   [startup](../crates/freely-desktop/src/windows_app/startup.rs), which selects
   a role before GPUI starts. The same executable can run as resident owner,
   panel, meeting child or speech worker. Commands and workers that do not need
   a window stay headless.
2. [The resident owner](../crates/freely-desktop/src/windows_app/resident_panel.rs)
   retains the display-sharing lock and recovery hotkeys. Its panel child
   creates [SetupWindow](../crates/freely-desktop/src/windows_app.rs), the
   GPUI entity for both windows. The [view](../crates/freely-desktop/src/windows_app/view.rs),
   keyboard handler and UI Automation actions call the same operations.
3. [Meeting startup](../crates/freely-desktop/src/windows_app/meeting_start.rs)
   rechecks settings after consent or account preparation. The normal isolated
   path uses a [supervisor and private pipe](../crates/freely-desktop/src/windows_app/session/isolated.rs)
   to start and retire the meeting in a Windows Job. The panel owns the picker
   sources. [The native meeting](../crates/freely-desktop/src/windows/session.rs)
   builds the shared coordinator. The direct QA path uses that same coordinator.

## From a microphone frame to an answer

```mermaid
flowchart LR
    Inputs["Native audio sources"] --> Ingress["Bounded queue per source"]
    Ingress --> Pipeline["SourcePipeline"]
    Pipeline --> Local["Shared local speech worker"]
    Pipeline --> Cloud["Approved cloud speech route"]
    Local --> Transcript["Transcript revisions and gaps"]
    Cloud --> Transcript
    Transcript --> Engine["ConversationEngine"]
    Engine --> Generation["GenerationCoordinator"]
    Panel["GPUI panel"] -->|Commands| Session["SessionCoordinator"]
    Session --> Generation
    Generation -->|Bounded context| Provider["Selected answer provider"]
    Provider -->|Stream| Generation
    Session --> State["AppStateSlices"]
    Engine --> State
    Generation --> State
    State -->|Native bridge| Panel
```

1. A native callback copies PCM into [AudioIngress](../crates/freely-audio/src/ingress.rs)
   and returns. Each input has a [pipeline](../crates/freely-audio/src/pipeline.rs).
   It handles capture order, resampling, gaps and speech boundaries off the
   callback thread. A lost interval is part of the transcript history.
2. A meeting chooses one speech route. Local sources share
   [one worker](../crates/freely-stt/src/worker.rs). Parakeet uses Core ML on
   Mac or ONNX Runtime on Windows. Whisper uses the CPU. Cloud routes require
   a [meeting-specific grant](../crates/freely-app/src/session/cloud_speech.rs)
   before they can send audio.
3. [Transcript handling](../crates/freely-app/src/session/transcript.rs)
   forwards revisions to the [conversation engine](../crates/freely-core/src/engine.rs).
   A new revision can replace a partial, retract a turn or invalidate context
   used for an answer. Clock ticks also advance question detection during silence.
4. A [manual request or quick action](../crates/freely-app/src/session/answers.rs)
   and an enabled automatic trigger both reach the
   [generation coordinator](../crates/freely-app/src/generation.rs).
   It tracks the active answer, the newest pending request and lower-priority
   summary work. A transcription-only meeting has no generation coordinator.
5. [Context selection](../crates/freely-app/src/generation/context.rs) reserves
   space for the completion and any approved image. A request carries the
   selected evidence's identity. [Stream handling](../crates/freely-app/src/generation/stream.rs)
   rechecks it against corrections and cancellation before publishing text.
   More speech does not disturb a request. When its words are corrected
   before the answer is done, the request starts again once on the final
   words. If they change again, it ends with the reason and can be retried.
   The UI can pin an answer while its replacement streams separately.

### A slow local decoder

The [local pipeline](../crates/freely-audio/src/pipeline/windowed.rs)
submits at most one decode per source. In the usual case the worker returns
the buffer in time for the next update. If a partial is still running after
320 ms, [the decoder](../crates/freely-audio/src/pipeline/windowed/decode.rs)
keeps that prefix immutable and resumes voice activity detection in the
bounded utterance window. No second job starts for this source until the
first result arrives. The source reuses the previous buffer as its spare,
so repeated delays need at most two live window buffers. The
[worker reader](../crates/freely-stt/src/worker_protocol.rs) owns a separate
PCM buffer while reading. It hands that buffer to inference and receives
it back cleared before the next request.

A final does wait for the worker, and the other source may be ahead of it.
Meanwhile [AudioIngress](../crates/freely-audio/src/ingress.rs) keeps up to
eight seconds of unread audio for a local source, so slow decoding delays
words instead of cutting them. A cloud source keeps two seconds. Beyond the
limit the newest audio is dropped and reported as a gap. Pause and End
discard whatever is still unread.

The result carries the original audio endpoint. A final or a gap waits for
the pending prefix, preserving revision order. On a recoverable worker
failure, only the submitted audio is marked lost. Newer samples begin a
fresh window. Closing the input cancels the pending work and waits for it
to exit. See the [blocked-decoder tests](../crates/freely-audio/tests/windowed_backpressure.rs)
for examples.

## Trace a change to Clarify

Use **Clarify** as a first example. It asks the selected model for follow-up
questions. A label change and a change to the model's instructions start in
different places.

1. [The quick action list](../crates/freely-desktop/src/ui/quick_actions.rs)
   owns the stable control ID, order, English and Russian labels and search
   aliases. [Menu rows](../crates/freely-desktop/src/ui/action_menu/row.rs)
   supply the [Mac](../crates/freely-desktop/src/bin/freely_mac_panel/view/actions.rs)
   and [Windows](../crates/freely-desktop/src/windows_app/actions.rs)
   Actions menus. A copy change belongs here.
2. The Mac host forwards a [meeting command](../crates/freely-mac-host/src/protocol/meeting.rs)
   to the [session helper](../crates/freely-desktop/src/bin/freely_mac_session/service/meeting/commands.rs).
   On Windows, [the control handler](../crates/freely-desktop/src/windows_app/meeting_controls.rs)
   delegates to the [meeting backend](../crates/freely-desktop/src/windows_app/session.rs).
   The [pipe adapter](../crates/freely-desktop/src/windows_app/session/wire_types.rs)
   preserves the command spelling for a child process.
3. Both paths reach [`SessionCoordinator::quick_action`](../crates/freely-app/src/session/answers.rs).
   A request needs an answer connection and a finalized, nonempty turn. Clarify
   supplies its own instruction so the provider generates follow-up questions
   even when a previous question is still visible. Change that behavior here
   and exercise [the context tests](../crates/freely-app/tests/answers/context.rs).
4. Adding an action also means updating the [Mac accessibility targets](../crates/freely-desktop/src/bin/freely_mac_panel/native/meeting_accessibility/targets.rs)
   and [Windows UI Automation targets](../crates/freely-desktop/src/windows_app/accessibility/target.rs).
   Check the compact panel, transcription-only mode and a delayed activation
   after the meeting ends.

Run these tests from the root on either desktop platform. They use synthetic
conversation events and menu input.

```sh
cargo test --locked -p freely-desktop --lib bilingual_search
cargo test --locked -p freely-app --test coordinator_tests quick_actions_require
```

## State, cancellation and privacy

- **Snapshots can coalesce.** [AppStateSlices](../crates/freely-app/src/slices.rs)
  publishes the latest status, transcript, answer and metrics using Tokio
  watch channels. Drop each borrow before waiting or calling a coordinator.
  A command that needs an acknowledgement belongs on the command channel.
  See the [Mac projection](../crates/freely-desktop/src/bin/freely_mac_session/service/snapshot.rs)
  and [Windows subscriptions](../crates/freely-desktop/src/windows_app/meeting_updates.rs).
- **Recheck the owner at delivery.** A meeting epoch identifies a start, a
  source epoch identifies one capture lifetime and a generation ID identifies
  an answer. A delayed accessibility action, editor result or worker response
  must still refer to the item displayed when the user acted.
- **Each permission has a scope.** [Screen review](../crates/freely-desktop/src/screen_context.rs)
  binds a source and a verified recipient. A manual approval consumes the
  reviewed pixels once. Automatic approval permits fresh captures of that
  scope. The upload checks the revision again. Presentation to other people
  and sending an image to a model have separate controls.
- **Hide and End have different effects.** Ordinary Mac Hide orders out
  the windows and keeps the running meeting, editor, model work and menu
  owner alive. The panel owns the menu during setup and the session helper
  owns it during meetings. A visibility revision rejects stale UI actions.
  The helper's launch revision continues to identify writes and login jobs.
  Hiding retires the current screen-context grant. A fresh Show never
  silently restores that approval. The full-display privacy lock still
  waits for panel exit and session confirmation. Quit explicitly shuts down
  the helpers even when the panel was already hidden.
  End stops new work, revokes capture and requests, then waits for owned
  workers to finish. A retiring UI may still have a
  [durable settings write](../crates/freely-desktop/src/pending_settings.rs).
  Wait for its receipt before retiring the writer. Keep temporary login or
  provider state out of view snapshots.

## Workspace boundaries

| Layer | Responsibilities |
| --- | --- |
| [freely-core](../crates/freely-core/src) | Synchronous transcript, turns, questions, context selection and answer state. No native capture or GPUI. |
| [freely-app](../crates/freely-app/src) | Meeting lifetime, command validation, recovery, request scheduling and observable state. |
| [freely-audio](../crates/freely-audio/src) and [freely-stt](../crates/freely-stt/src) | PCM ingress, voice activity and timing, model verification, decoder contracts, queueing and [worker encoding](../crates/freely-stt/src/worker_protocol.rs). |
| [freely-cloud-stt](../crates/freely-cloud-stt/src) and [freely-llm](../crates/freely-llm/src) | Service-specific transports, model catalogs, streaming and cancellation. Native secret stores belong to the account adapters. |
| [freely-storage](../crates/freely-storage/src) and [freely-diag](../crates/freely-diag/src) | Validated settings, recovery and cleanup, classified events and bounded measurements. |
| [freely-platform-mac](../crates/freely-platform-mac/src) and [freely-platform-win](../crates/freely-platform-win/src) | OS handles, callbacks, screen selection, capture, inference backends and process supervision for speech. |
| [freely-mac-host](../crates/freely-mac-host/src) | Launcher, resident Mac host, local IPC and serialized messages. |
| [freely-desktop](../crates/freely-desktop/src/lib.rs) | GPUI and application assembly. [UI](../crates/freely-desktop/src/ui) holds shared controls, [connections](../crates/freely-desktop/src/connections) bind settings to providers, and [macOS](../crates/freely-desktop/src/macos) and [Windows](../crates/freely-desktop/src/windows) adapt native behavior. |

The [QA tools](../crates/freely-desktop/src/tools) have explicit Cargo targets
to preserve their command names. The installed Windows client also uses the
headless replay for `--speech-soak`. The [standalone Swift comparison package](../Benchmarks/STT/Package.swift)
is separate from the desktop binaries.

Continue with [build and test instructions](../CONTRIBUTING.md),
[preferences](integration-settings.md) or [privacy and permissions](privacy-and-permissions.md).
The [Swift archive](archive/swift-preview/README.md) is available for compatibility research.

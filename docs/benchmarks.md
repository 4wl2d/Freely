# Benchmarks

Start with the [measurement guide](../Benchmarks/STT/README.md) to choose a test, see the offline commands and find its implementation. The results below belong to the revisions and machines named in each section.

The original reference machine was an Apple M5 Max, 18-core CPU, 128 GiB; macOS 26.6.2 (25G83), arm64. Stable Xcode 26.6 (17F113), Swift 6.3.3. STT runs use Release builds on AC power with thermal state recorded where available. Other development apps were present; this is not a fully isolated laboratory environment.

## Domain replay

Run `./script/benchmark.sh --core` to replay four hours of transcript events through the Rust domain logic at accelerated speed. The script writes a new report under `Benchmarks/results/local/`. For paced synthetic audio, use `./script/benchmark.sh --soak 120 --corpus-dir "$corpus"` for a short diagnostic. Omit the duration to run the full Core ML memory comparison. Both use the verified Desktop model. The original Swift results below provide a historical baseline.

`Benchmarks/results/core-replay-4h.json` contains 14,400 events representing 4 h of conversation, 240/240 expected questions and 100 rejected stale callbacks. Actual replay time was 130.91 s; this is explicitly accelerated and contains no native audio/model/network processing.

| Metric | p50 | p95 |
| --- | ---: | ---: |
| Transcript reconciliation | 9.077 ms | 9.883 ms |
| Context construction | 5.298 ms | 5.659 ms |
| Stable tick | 0.00975 ms | 0.01771 ms |

Maximum retained state: 601 segments, 43,230 transcript bytes, 20 questions, 5,498 estimated context tokens. RSS after 10 min simulated warm-up was 9.406 MiB and final 10.719 MiB (+1.313 MiB). This does not measure resident STT assets, real-time thermals or internet latency.

A retained baseline records context construction around 220/235 ms before the ranking optimization. The old sort comparator repeatedly normalized each turn; the final code scores each turn once. Valid assertions were preserved. See [core evidence](archive/swift-preview/core-evidence.md) for the method and exact commands.

## Rust Core ML memory measurement

**December 12, 2026.** The [post-fix four-hour comparison](../Benchmarks/results/macos-parakeet-paced-4h-20261212.json) passed all fixture and independent checks. The host and worker processed 724,500 paced frames per source without drops, gaps or worker incidents. The 2,898 observations showed median combined RSS rising from 113.59 to 116.19 MiB, or 2.28% against the 5% limit. Both source queues peaked at 0.18 seconds. Teardown took 31.41 ms, and post-stop RSS was 19.72 MiB. The kernel observer confirmed both exits. This was a headless synthetic run alongside other development activity. The installed-client scenario with real capture still needs verification.

The post-fix 120-second diagnostic delivered all 6,000 frames per source with zero drops, gaps or worker incidents. It measured 114.59 MiB peak combined RSS, 19.13 MiB after Stop and 30.52 ms teardown. The same release-profile executable was used for the long comparison. [Executable and report digests](../Benchmarks/results/macos-migration-fixtures-20261212.json)

The December 12 replay with provisional silence exposed a worker transfer failure during concurrent compilation. At 12.717 seconds the meeting-audio lane reported a decoding gap. The next five-second observation recorded one request-write timeout and a replacement worker. That trial failed the no-loss and same-worker requirements and was stopped. A controlled 320 ms interruption while transferring a full window reproduced the failure. The transport now allows up to one second for the PCM transfer within the existing decode deadline. An actual deadline failure permits one recovery on fresh audio after the previous child is reaped. Neither the ingress cap nor the release thresholds changed.

Two December 12 short runs used the same two synthetic tracks and the release-profile Core ML worker. Each delivered 6,000 frames per track in 120 seconds with no loss or gaps. Post-stop RSS was 19.25 MiB at baseline and 19.45 MiB with bounded draft recovery, below the 25 MiB diagnostic threshold. Teardown took 28.33 and 24.72 ms respectively. Other builds and inference jobs were active, so these runs do not isolate the impact of each edit. [Short-run and native Preview measurements](../Benchmarks/results/macos-migration-fixtures-20261212.json)

The November 22 Rust headless soak processed 720,000 paced frames per source without drops or gaps. The worker exited and teardown took 37.14 ms. A single 30-second sampled RSS of 109.17 MiB and a pre-stop sample of 122.77 MiB gave 12.45% growth. The old result's pass flag covered frame delivery, teardown and memory ceilings. It did not include a growth gate.

The historical minute log records 114.53 MiB at 1 min, 118.50 MiB at 30 min, 118.98 MiB at 120 min and a plateau around 122.6–122.8 MiB after 123 min. The trace retained summed RSS, a worker peak and a combined physical-footprint peak. These data cannot attribute the steps to one process or determine whether they reflect retained allocations or allocator caches. In a separate run with a different binary, the host showed about 8.19 MiB of resident empty `MALLOC_SMALL` regions. That run establishes allocator sensitivity. Keep intrusive VM inspection on a separate diagnostic run so the acceptance workload retains its timing.

The clean raw result and minute log remain in `.cache/rust-migration/phase2/4h-clean.KvkDf9iG/`. SHA-256 of the historical binary was `552297bdc2daa28d39dee16fb9e5a98b966b4b4e5b89f2edfebc771e1b160145`.

For the Mac headless growth gate, use the existing verified Parakeet model and two source fixtures with the release-profile benchmark.

```sh
MACOSX_DEPLOYMENT_TARGET=15.0 SDKROOT="$(xcrun --sdk macosx --show-sdk-path)" \
  cargo build --release --locked --target aarch64-apple-darwin -p freely-desktop \
  --features freely-mac-host/desktop-release --bin phase2_soak

caffeinate -i target/aarch64-apple-darwin/release/phase2_soak \
  --coreml-process --release-memory-gate \
  --corpus-dir .cache/redesign-soak-corpus \
  --output .cache/rust-migration/phase2/release-memory.json
```

- Run the built binary directly so the four-hour measurement can outlast the build runner's one-hour timeout. Pass an absolute corpus path when running from a linked worktree.
- The gate samples every 5 s over 14,490 s of paced audio. The two 60 s comparison windows start at 30 s and 14,430 s. Corresponding observations are four hours apart. The median summed RSS across the same host and worker must grow by less than 5%. Missing, zero or discontinuous process samples invalidate the gate.
- The JSONL sidecar records fixture time and wall time, host RSS and physical footprint, available host allocator ledgers, worker PID, worker RSS and worker physical footprint. `--memory-trace` enables the same sidecar without the release growth gate. Legacy single-point summary fields remain available for comparison with old runs.
- The Desktop profile verifies the same manifest and installed model path as Freely. The benchmark supplies fixture audio and launches its own Core ML worker using the production process implementation.
- This workload exercises paced fixture audio in the Mac Core ML headless path. The installed app's four-hour scenario still requires native capture and full session acceptance.
- Hidden idle is measured separately at +2 s and +30 s after End and Hide over ten cycles. The November Preview left only the host and recorded 8.92–9.09 MiB across both checkpoints. The installed release candidate needs its own measurement.

After the replay finishes, recompute the gates from the finished report and
sidecar for either Core ML or ONNX. Keep the result with the input hashes and
verified process-exit evidence.

```sh
kb run project-script -- script-benchmarks-stt-run verify-release-soak \
  --report /absolute/path/to/result.json --trace /absolute/path/to/result.memory.jsonl \
  --output /absolute/path/to/new-verification.json
```

The verifier checks the complete five-second schedule, with each wall-clock
sample less than one sampling interval from its audio timestamp. It also
checks the same host and worker across the trace, equal RSS windows, frame
counts, tail transcription, the two-second source queue caps and the
two-second teardown limit.
It reports the fixture's own result separately and records both input SHA-256
values. The source queue maxima, queue drain and worker exit come from the
replay report. Confirm process retirement on the test machine.

On December 2, 2026, the paced Core ML fixture on `e1af1a1` passed. The
same host and worker delivered 724,500 frames per source with zero loss or
gap events. Median summed RSS grew from 116.02 MiB to 118.59 MiB over the
four-hour comparison, an increase of 2.22%. The measured teardown took
32.24 ms and the kernel observer confirmed process exit. [Result and input digests](../Benchmarks/results/macos-parakeet-paced-4h-e1af1a1.json)

## macOS hidden idle

The later Preview build passed the first three cycles of a repeat. The Mac locked during the fourth. The app reported capture paused, and the observer retired the session without forcing Resume. This repeat cannot establish ten-cycle acceptance on that build.

On December 12 an isolated ad hoc Preview completed ten Start, End and Hide cycles with synthetic audio and a real Core ML worker. The same resident host was alone at all 20 checkpoints. Peak RSS was 8.19 MiB at +2 seconds and 8.17 MiB at +30 seconds. End to observed session exit took at most 155.76 ms. An earlier attempt was discarded because separate language-test workers overlapped the measurement. The signed-client gate uses real sources. [Fixture measurements](../Benchmarks/results/macos-migration-fixtures-20261212.json)

Use the installed signed candidate on a logged-in Apple Silicon QA profile. Complete local Parakeet setup, select both audio sources, and leave the answer provider disconnected. Close all Freely instances before starting. Take both expected SHA-256 values from the retained signed build log. The observer checks the signed DMG and its adjacent `<DMG filename>.notary.json` against those digests, checks Developer ID and Gatekeeper, and compares the installed bundle with the mounted read-only image before opening the actual application.

```sh
uv run --no-project python script/measure_macos_hidden_idle.py \
  --app "$installed_freely" --dmg "$candidate_dmg" \
  --sha256 "$expected_dmg_sha256" --team "$developer_team" \
  --notary-response-sha256 "$expected_notary_response_sha256" \
  --output "$new_report_path"
```

In each of ten cycles, start a transcription-only meeting and wait until the microphone and meeting application have delivered text. Use **End** and wait for meeting preparation to return. Use ordinary **Hide** from the panel or the installed launcher’s `--hide` action. Keep Freely hidden until the observer records +2 s and +30 s, then show it for the next cycle. The observer requires real native capture, explicit End, clean session exit and a matching Hide acknowledgment. In 1.1 the panel orders out its windows and remains in the process inventory. The host timestamps that acknowledgment on Darwin `CLOCK_MONOTONIC`. Both checkpoints use this timestamp. The receipt records separately when the observer saw it.

The observer keeps the same host identity throughout and includes the hidden GPUI process and all other owned helpers. Each observation records per-process RSS and the sum in bytes. The original 30 MiB total limit and 125 ms sampling tolerance still apply. Earlier host-only Preview measurements cannot establish compliance for a resident panel. Keep the receipt with the exact signed DMG and machine inventory.

For a development-only check of an ad hoc Desktop build, log in to the separate QA account and use the same ten-cycle procedure. Supply the two local account names, the matching installed bundle and disk image, and the expected image SHA-256 from the build receipt.

```sh
kb run project-script -- script-script-measure-macos-hidden-idle \
  --app "$qa_installed_app" --dmg "$ad_hoc_dmg" \
  --sha256 "$expected_ad_hoc_sha256" \
  --ad-hoc-qa "$qa_account" "$protected_account" --output "$new_diagnostic_report"
```

The observer verifies separate account ownership, ad hoc Desktop code signatures and matching bundle contents. A diagnostic success reports `diagnostic_passed: true` and exit zero. The release fields `candidate_verified` and `passed` are false.

An isolated Rust Preview on `b9dcbf5` completed ten synthetic PCM sessions with the native Core ML worker. The same host was the only process at all 20 samples after End and Hide. Its RSS was 7.30–7.84 MiB. The largest sampling delay was 74.26 ms and the longest observed End-to-session-exit interval was 155.21 ms. The Preview observer anchored each sample to the kernel notification for the retired panel. The signed release measurement still requires the installed Desktop candidate and both real audio sources. [Preview diagnostic receipt](../Benchmarks/results/macos-preview-hidden-idle-b9dcbf5.json)

The packaged ad hoc Preview from `e338a3a` repeated the ten synthetic PCM cycles with the native Core ML worker. The same host was alone at all 20 samples. RSS ranged from 7.31 to 8.125 MiB at +2 s and 7.30 to 8.11 MiB at +30 s. The observer watched for panel exit while Hide was running. The largest sample delay was 75.15 ms, and the longest observed End-to-session-exit interval was 145.28 ms. [Preview diagnostic receipt](../Benchmarks/results/macos-preview-hidden-idle-e338a3a.json)

## Windows ONNX memory measurement

On a native Windows 11 x64 or ARM64 candidate machine, install Freely and verify the signed installer's SHA-256. Prepare the two 16 kHz little-endian mono f32 fixtures as `local.f32` and `remote.f32` in one directory. Complete the Parakeet model download in the installed app and close its meeting session. Use the `phase2_soak.exe` harness built from the same clean checkout and pinned Rust toolchain.

```powershell
& $soakExe --installed-freely $installedFreelyExe --release-memory-gate `
    --corpus-dir $corpusDirectory --model-root $verifiedModelsDirectory `
    --output $newReportPath
if ($LASTEXITCODE -ne 0) { throw "The Windows speech replay failed: $LASTEXITCODE" }
```

All paths in the example are absolute. `--model-root` can be omitted to use the Desktop profile's standard `Models` root. The harness opens the installed executable in headless replay mode. Its worker comes from the same installed executable, verifies the shipped model manifests and loads the adjacent ONNX Runtime. Preserve the report, its memory JSONL sidecar, the installer and benchmark hashes, the fixture hashes and a machine inventory with the Windows version and architecture.

For an operator run, install the exact candidate in Program Files. Use the
reviewed harness checkout with native PowerShell, uv and an installed Python.
Stage the two PCM files
from the protected Mac synthetic fixture and both Windows model installations
identified by the candidate's shipped manifests. The adapter verifies the PCM
hashes shared with the Core ML run, pins the installed files and model inputs
for the measurement, and starts the existing packaged `--speech-soak` entry.
It retains the exact host and worker process identities, raw replay output
and the independent gate verification in a new evidence directory.

```powershell
./script/windows/Test-InstalledSpeechSoak.ps1 -Architecture arm64 `
    -PackageDirectory $candidateFiles -ExpectedSourceTree $candidateTree `
    -ExpectedProvenanceSha256 $verifiedProvenanceHash `
    -ExpectedSigningCertificateThumbprint $candidateSigner `
    -CorpusDirectory $stagedMacPcm -ModelRoot $verifiedWindowsModels `
    -EvidenceDirectory $existingEvidenceDirectory
```

Supply the independently recorded provenance hash and Git tree for the
candidate. The receipt records the built source revision separately, including
when GitHub built a PR merge commit with the same tree. The signed-client lane
requires Windows 11 25H2 or newer. On an explicitly provisioned GitHub standard
runner, `-HostedComponent` selects the unsigned component lane. The ARM64
runner must report Windows 11 client, and the x64 runner must report Windows
Server 2025 or newer. The adapter allows 4 hours 30 minutes after launch for
the 14,490-second replay. The hosted job logs the pinned process IDs and
reports the memory trace's size each minute until the replay exits. The
archived result and independent verifier establish the final outcome.

For a hosted component check using only public data, stage the ES2004d and
TS3003d WAVs from `Benchmarks/STT/release-ami-manifest.json` in `$amiCache`.
Prepare the two 300-second cuts from the pinned WAVs into a new `$stagedAmiPcm`
directory. This command verifies both inputs and outputs locally.

```powershell
uv run --no-project --offline --no-python-downloads python Benchmarks/STT/product_ami.py `
    prepare-hosted-soak --cache $amiCache --output $stagedAmiPcm
```

Use `$stagedAmiPcm` for `-CorpusDirectory` and pass `-HostedComponent -HostedAmiFixture`
in place of `-ExpectedSigningCertificateThumbprint`. The replay receipt records
`ami-public-300s-v1` and the fixture manifest hash. Both RSS windows exercise
the same section of each 300-second loop. The signed candidate replay requires
the Mac synthetic PCM hashes above.

The **Rust desktop** workflow can run the two hosted replay jobs from a manual
dispatch on the same PR head. Enable `windows_onnx_soak` and supply the completed
successful PR run ID plus the independently recorded SHA-256 of each
architecture's provenance JSON. The provenance tree must match the dispatch
checkout even when the PR package was built from a merge commit. The jobs retain
the install and replay logs, verified measurements and AMI attribution. Audio
and model weights stay in the runner's temporary directory.

For a six-minute diagnostic, also enable `windows_onnx_short_diagnostic`.
It uses the same MSI and AMI pair, checks both 18,000-frame channels and
retains the five-second process and memory trace under a separate artifact
name. Enable `windows_onnx_no_intra_spinning` with the short diagnostic to
compare ONNX Runtime with intra-op thread spinning disabled against the
default on the same build. To compare cropping the encoder input to actual
mel frames, enable `windows_onnx_crop_actual_mel` instead and keep intra-op
spinning at its default. The short runs have a 15-minute job budget and
provide component diagnostics. The four-hour replay establishes the memory
growth gate.

For a same-guest comparison, enable `windows_onnx_crop_pair` with the short
diagnostic and leave both single-variant switches disabled. Each job
installs the pinned MSI once and replays the same AMI inputs for 120 seconds
with default settings, then for 120 seconds with actual mel cropping.
Each replay uses fresh processes, checks 6,000 frames per channel, and
records a separate trace and receipt. A baseline gate failure still allows
the crop run after process cleanup is verified. The report tracks processing
and transcript coverage. Accuracy and quality parity require separate
validation.

For a partial-only experiment, enable `windows_onnx_crop_partial_actual_mel`
with the short diagnostic. The worker crops the first encoder pass of partial
decodes. Final windows and recovery passes use padded inputs. The receipt
records the worker mode. Compare loss, first visible text and final WER before
choosing any release default.

These receipts measure two-source headless replay and Windows working-set
growth. Physical capture, full-meeting teardown and signed native client
acceptance have separate release gates.

The Windows replay uses the Mac comparison schedule and requires both channels to accept every frame, produce final text in the last comparison window, drain their bounded queues and release the owned worker within two seconds. Memory growth uses the sum of the host and worker Win32 working sets. Private committed bytes are recorded separately, and termination is verified against the retained worker process handle. The replay covers production speech inference on paced fixtures. Native audio devices, provider requests, visibility and recipient-side sharing remain separate acceptance scenarios.

## macOS Preview window fixtures

Build the separate Preview identity in a fresh folder before exercising its
fixture-only commands. The script prints the bundle path. An explicit output
directory keeps any existing Preview under `dist` intact.

```sh
FREELY_SIGN_IDENTITY=- ./script/package_rust_preview.sh --output-dir dist/preview-qa
```

The separately mounted ad hoc Desktop DMG passed its signature, SHA-256 and 28-file inventory checks. With an isolated home, 100 passive updates kept the same foreground application and left the panel non-key. Explicit Accessibility actions switched the welcome language, navigated answer settings, created a profile draft and saved 200% text size. This used the mounted host and bundled launcher IPC, with no user audio, network or personal profile.

The December 12 ad hoc Preview passed window-specific checks for the meeting, answer, connection error and Presentation. In a separate run, the same session and worker continued while the display lock kept the panel hidden. The answer completed, End retired the worker, and a restarted host kept the lock until an explicit unlock and Show. The first attempt asked while selected speech was being corrected. The revised check waits for finalized speech before asking, so a legitimate cancellation cannot mask the display-lock result. [Window and lock evidence](../Benchmarks/results/macos-migration-fixtures-20261212.json)

Use a separately packaged **Freely Rust Preview** build on a disposable GitHub-hosted macOS login with Screen Recording already authorized. Stage the verified Parakeet model in a separate QA cache outside the ordinary Freely profile. The suite checks the Preview bundle identifiers before invoking its launcher and selects a fresh runtime and settings directory for the run.

```sh
kb run project-script -- script-benchmarks-macpreview-verify \
  "/absolute/path/to/Freely Rust Preview.app" \
  --fixture-model-cache /absolute/private/verified-qa-models \
  --suite fixture-snapshots --output /absolute/private/fixture-snapshots.json
```

The suite creates private silent PCM tracks, binds a fresh run ID to the exact Preview host and uses that scope for every launcher request. It waits for capture readiness, drives one meeting and presents an answer and a deterministic connection failure through the actual GPUI panel. The fixture provider handles both requests locally. Native readback verifies the panel executable, owner PID and window ID, and recognizes the expected visible text before saving each PNG. The report records PNG hashes and whether cleanup could be confirmed. It publishes to a new output file and refuses to overwrite an existing receipt. The mounted-release first-run screenshot keeps its original gate.

On a local QA login, add `--local-fixture-snapshots` to the same command. Use a fresh directory with mode `0700` for `--output` and a separate cache containing the pinned model. The capture helper checks its existing Screen Recording permission before Preview launches. The run uses a new private Preview profile and removes it once its processes have exited.

On macOS 26.6.2, a local `e68bb00` Preview passed the permission, exact-window
and cleanup checks. ScreenCaptureKit returned `SCStreamErrorInternalError`
(`-3811`) at the first image, so the run produced no PNGs. macOS 15
captured the welcome of the same Release revision with its hosted runner.
[macOS 15 first-run artifact](https://github.com/4wl2d/Freely/actions/runs/46918001546/artifacts/15629715277)

Use captured fixture images as Preview evidence. Signed-package acceptance,
physical capture and live provider checks have their own scenarios.

The Presentation snapshot adds a single explicit fixture approval after the successful answer. The session helper draws a two-color in-memory source and fixed approved text using the native Freely Presentation window. Readback checks the owned session executable and exact titled window, both source colors and the approved text. Removing approval, activating full-display Hide or ending the session retires the fixture output. Use the result to inspect rendering and retain separate evidence for sender capture, approval UI and receiver visibility.

### Check repeated Preview sessions locally

Use the separate verified model cache above and the two synthetic PCM tracks
from `script/prepare_redesign_soak.sh`. Create a fresh private output directory.
These commands use the QA launcher without keyboard automation, screen
recording or live capture.

```sh
output="$(mktemp -d)"
python3 Benchmarks/MacPreview/verify.py "dist/preview-qa/Freely Rust Preview.app" \
  --suite memory --fixture "$PWD/.cache/redesign-soak-corpus" \
  --fixture-model-cache /absolute/private/verified-qa-models \
  --output "$output/preview-memory.json"
```

With `--fixture-model-cache`, the session and memory suites create a private
profile and stage only the two PCM inputs. The first session checks that
transcription and an answer continue through Hide. The memory suite runs
ten complete Start, End and Hide cycles. It checks that only the same host
remains at 2 and 30 seconds after each Hide. Without that option, the legacy
memory suite uses the ordinary Preview profile and repeats only Show and
Hide after a single meeting. The [installed app procedure](#macos-hidden-idle)
requires a separate release candidate.

### Reproduce the Preview display-share lock checks

Use a packaged Rust Preview, a directory containing synthetic `local.f32` and `remote.f32` PCM fixtures, and a verified Core ML model cache outside the ordinary Freely profiles. Create a fresh private directory with mode `0700` for the result.

~~~sh
kb run project-script -- script-benchmarks-macpreview-verify-display-lock \
  "/absolute/path/to/Freely Rust Preview.app" \
  --fixture /absolute/private/fixture-pcm \
  --fixture-model-cache /absolute/private/verified-qa-models \
  --output /absolute/private/new-lock-check/report.json
~~~

The check opens an isolated Preview profile and runs through native IPC. It verifies that the session, Core ML worker, transcript and fixture answer progress while the panel is hidden. After End it restarts the idle host and verifies the retained lock and explicit Show gate. Keep the executable hashes and fixture hashes with the result and the source revision used to build Preview. Use the recipient-frame procedure for visible sharing evidence.

## Review markers in recipient frames

Use a separate Meet/Chrome, Zoom or Teams recipient and stage distinct synthetic phrases in the shared source, the private Freely panel and the approved answer. Put one marker on a single readable line. Record from the recipient side, then extract and hash full PNG or JPEG frames at the times selected for review. Keep the original recording, extracted frames, app/OS versions and notes about display mode and actions in a private QA directory. Include samples before and after full-display Hide and around approval or clearing of the Presentation answer, using one plan per recording timeline.

Create a private `recipient-review.json` with `schemaVersion: 1`, a list of synthetic `markers` and the selected `frames`. This example shows the shared-source control, a private draft and an approved answer.

```json
{
  "schemaVersion": 1,
  "declaredRecordingSha256": "<64 lowercase hex digits>",
  "markers": ["QA SOURCE RAVEN 4817", "QA PRIVATE MAPLE 3652", "QA APPROVED ORBIT 2904"],
  "frames": [
    {"phase":"full_display_before_hide","frameTimeNs":1000000000,"path":"before.png","sha256":"<frame hash>","expected":[0,1],"absent":[2]},
    {"phase":"full_display_after_hide","frameTimeNs":4000000000,"path":"hidden.png","sha256":"<frame hash>","expected":[0],"absent":[1,2]},
    {"phase":"presentation_after_approval","frameTimeNs":8000000000,"path":"presentation.png","sha256":"<frame hash>","expected":[0,2],"absent":[1]}
  ]
}
```

The other Presentation phases are `presentation_before_approval` and `presentation_after_clear`. Marker indices are zero-based. Each frame needs at least one expected positive control and a SHA-256 of its exact bytes. Frame paths resolve inside the plan directory. Use increasing frame times in nanoseconds relative to the recipient recording. The recording hash is optional. Recording provenance and extraction times are operator declarations bound to the plan hash.

```sh
kb run project-script -- script-benchmarks-stt-run recipient-review \
  --plan /absolute/private/recipient-review.json \
  --output /absolute/private/new-recipient-report.json
```

On macOS the offline Vision checker verifies each frame hash, then checks the synthetic phrases. A forbidden marker is inconclusive if its OCR reading is ambiguous or any positive control in that frame is missing. The private receipt contains hashes, declared frame times and per-marker results. Exit 1 indicates failed or inconclusive sampled checks, and exit 2 indicates unusable evidence. Review the full recipient recording for incidental text and visual disclosure. Keep the overall privacy judgment and the actual Meet/Zoom/Teams operator observations in the acceptance record.

## Desktop scene timing

For a synthetic acceptance run, start the candidate from a fresh process with `FREELY_BENCHMARK_SCENE_DIR` set to an existing absolute directory. On macOS, use the packaged launcher from the environment where the variable is set. On Windows, use a local directory. The panel writes `scene-<pid>-<run-id>.jsonl`, and the owned meeting writes its report using the meeting process PID. Use `FREELY_SEPARATE_LOCAL_SESSION=0` for the Windows direct-session comparison fixture. Keep the exact candidate hash and fixture metadata alongside the traces.

The probe timestamps answer text and transcript revisions when their original GPUI elements have run their paint pass and their bounds overlap the content clip. The timestamps use macOS uptime raw or Windows QueryPerformanceCounter, expressed in nanoseconds on the local host. Each line records an opaque generation or segment ID and revision or completion state. The same generation can first enter the scene already complete. The trace contains no text, audio, URLs or credentials. Collect the expected records before quitting and reject a trace that is missing, truncated, or contains `trace_incomplete`.

After End, the session report `automatic-help-<pid>-<session-id>.json` includes `answerTiming` with the request admitted by the coordinator, the first nonblank text received from the provider and the first text published to the answer state. Join those events to the scene by generation ID and use the report's capture clock anchor to align timestamps. Retain incomplete or cancelled answers as separate outcomes and retain transport timing where the adapter records it.

The opt-in macOS and Windows meeting traces also report `transcriptTiming` for each accepted partial or final revision. Join the segment ID and revision to the separate scene record. `captureClockSeconds` is sampled before reconciliation, and `audioEndSessionSeconds` is the segment's reported end relative to session start. Measure heard audio against independently clocked fixture playback. Keep revisions that were superseded or never painted as misses for the corresponding stage. Use bounded fixture runs and require `traceComplete: true` with both session boundaries retained. Verbose session diagnostics share the bounded ring.

The app trace measures CPU scene construction. For the visible-word and visible-answer release thresholds, record the composed desktop with the same host clock calibration and match the expected fixture words or answer against the pixels. Check scroll clipping, occlusion and capture exclusion. GPUI scene timestamps and application-only window readbacks cannot establish when the compositor displayed the content.

### Record composed desktop frames on macOS

Use an already authorized helper on macOS 15 or later. Sign in to the disposable QA profile, put only synthetic fixture content on the selected display and choose a private output directory outside the checkout and synced folders. The whole selected display is recorded, including the desktop, dock and any windows that cover the panel. The helper checks existing Screen Recording permission before starting and records video only.

```sh
xcrun swiftc -target arm64-apple-macos15.0 script/record_macos_compositor.swift \
  -o /absolute/path/to/private/record-macos-compositor
/absolute/path/to/private/record-macos-compositor --preflight
/absolute/path/to/private/record-macos-compositor --list-displays
/absolute/path/to/private/record-macos-compositor --qa-display "$QA_DISPLAY_ID" 20 \
  /absolute/path/to/private/new-capture-directory
```

Run `--preflight` through the same QA launch route as the recording. It reports existing Screen Recording authorization without a prompt or a capture. Once it reports `screenRecordingAuthorized=true`, choose the numeric ID returned by `--list-displays`, then wait for `READY` before starting the timed fixture. The helper accepts 1–60 seconds, at most 60 frames per second and displays with even dimensions up to 3840 per side and 8,294,400 pixels. ScreenCaptureKit reports when the window server displayed each frame. The helper converts its Mach ticks to the same `macos_uptime_raw` clock used by the GPUI trace and keeps callback receipt time separately. [ScreenCaptureKit display time](https://developer.apple.com/documentation/screencapturekit/scstreamframeinfo/displaytime) · [Apple host clock conversion](https://developer.apple.com/documentation/kernel/1462446-mach_absolute_time)

Inspect `compositor.mov` frame by frame and match the frame's movie presentation timestamp to `movieTimeValue / movieTimeScale` in `compositor.json`. Use that row's `displayHostNs` for observed visibility. Measure the question or utterance end independently on the same clock. Keep both files private, copy the movie SHA-256 from `capture` and resolve its path from the observations file. The receipt is written only after the encoded track's presentation timestamps match its frame index. A failure or missing receipt is an incomplete observation. Static intervals can have sparse frames. Report the actual cadence and treat brief changes missed between recorded frames as unobserved.

#### Time an isolated Preview window on macOS

Use the same preflight and recorder for a single-window diagnostic. In an
unlocked QA login, start the packaged Preview with the private fixture run ID, verified model cache and
synthetic PCM environment from the Preview fixture procedure. Put
`synthetic-pcm` inside the private run directory. Get the live panel PID from
the scoped launcher status and the current window ID from an owned-window
inspection such as the `--local-preview-fixture meeting` screenshot receipt.
Keep the same fixture process and window open for the timed run.

```sh
"$recorder" --qa-preview-window "$window_id" "$panel_pid" "$panel_executable" 20 \
  "$private_run/new-window-capture"
```

The helper verifies the isolated host and panel identities, window ID and
capture geometry at both boundaries, and never requests access. Wait for
`READY` before the timed action. `window.json` binds `window.mov` by SHA-256
and uses the same frame clock and verified video timestamps as display capture.
Its `owned_preview_window` method identifies an isolated window surface. Use
the composed-display procedure above for release scoring and occlusion checks.

The optional GitHub-hosted macOS 26 fixture job uses `--hosted-timed-window`
to try this recording after its verified meeting snapshot and before the
synthetic Ask. It checks the first frame against `READY`, verifies the window
owner, frame times and movie hash, and archives only the verified timed
window pair. The still snapshots remain available if timed recording is
blocked or fails. A failed attempt records its phase and an allowlisted
reason code. It keeps neither recorder stderr nor the partial movie in the
artifact.

On `3c58608`, the hosted job captured all four synthetic stills. The timed
probe reached `READY` and issued Ask. It reported a recording failure before
the movie passed validation. [Verified scene receipt](../Benchmarks/results/macos-timed-preview-window-3c58608.json) ·
[Hosted artifact](https://github.com/4wl2d/Freely/actions/runs/47004347814/artifacts/15672267936)

On `69c75bf`, all four still hashes matched again, and the timed recorder
reported a presentation-timestamp validation failure. The meeting and answer
stills retained the same window ID, panel PID and dimensions. [Verified scene and failure receipt](../Benchmarks/results/macos-timed-preview-window-69c75bf.json)

An offline round trip through AVAssetWriter and AVAssetReader reproduced a
validator error on three synthetic H.264 movies. AVAssetReader returned track
markers with zero encoded samples. The corrected validator skips these markers
and still requires the exact timestamp and total count of all encoded frames.
All three movies passed, and checks with a wrong timestamp, missing frame or
extra frame failed. The hosted capture remains an independent check.

On `f086626`, the hosted macOS 26 Preview produced a timed movie. All 390
encoded presentation timestamps matched the frame index in an independent
decode. Two adjacent frames confirmed the first recognized fixture answer at
2,151.312 ms after Ask and the first complete fixture line at 4,137.925 ms.
The fixture waits two seconds before each chunk. The release check uses the
composed-display procedure and a real answer route. [Verified timing receipt](../Benchmarks/results/macos-timed-preview-window-f086626.json)

On `f52d16d`, Apple Vision and visual inspection found the first answer text in
frame 107, 2,149.411 ms after the host timestamp taken before the Ask command.
Frame 106 still showed the placeholder at 2,127.130 ms. Both presentation
timestamps matched the original sidecar, leaving a 22.281 ms observation
interval. This single synthetic Ask included a deliberate two-second fixture
delay. [Verified receipt](../Benchmarks/results/hosted-native-packages-f52d16d.json) ·
[Source movie and timestamps](https://github.com/4wl2d/Freely/actions/runs/47039527924/artifacts/15688716194)

#### Time a local playback on macOS

Freeze a short WAV with a distinct warm-up phrase, a quiet interval, one timed utterance with annotated word ends and enough trailing silence for the final revision. In a disposable login, start the local fixture player with only that WAV. If the player's Core Audio object is unavailable, play the fixture once outside the measurement and keep that player process running. Start the packaged app with scene tracing, select the player's application as the system audio source, and use local Parakeet. Confirm the selected player PID and bundle identity, leave screen context off and keep the **Transcript** route visible on the QA display. The player supplies the replay in a local meeting without a remote participant. Wait for **Listening** and for both recorders to signal readiness. Play the measured WAV and retain the timed utterance's final frame before choosing **End**. [Local fixture player](../script/capture_fixture.sh)

Use an independently authorized audio artifact from that player's output on the same Mac. An application-scoped Core Audio tap can retain PCM and the valid host timestamp of each packet's first sample. Convert its host ticks to nanoseconds and measure alignment against a bracketed `CLOCK_UPTIME_RAW` sample. Record the sample rate, timestamp validity and clock uncertainty. Align the frozen WAV to the observed waveform, then use the timestamps and sample offsets at the timed utterance's boundaries. Check that the annotated word offsets agree with that waveform within the measured uncertainty. A tap measures digital system audio. For a microphone or acoustic claim, observe the corresponding input and measure its boundary separately. The fixture player's click and AVAudioPlayer device time alone cannot establish when the waveform arrived on the host clock. [Core Audio timestamps](https://developer.apple.com/documentation/coreaudiotypes/audiotimestamp) · [Host time conversion](https://developer.apple.com/documentation/coreaudio/audioconverthosttimetonanos(_:)) · [AVAudioPlayer device clock](https://developer.apple.com/documentation/avfaudio/avaudioplayer/devicecurrenttime)

Use the authorized standalone Core Audio probe with an explicitly selected CaptureFixture process. Supply the exact PID of the running fixture and a new output directory inside an existing user-owned private directory. Use a duration from 1 to 60 seconds that covers the entire measured WAV.

~~~sh
kb run project-cargo -- cargo-build --locked --release -p freely-desktop --bin spike_c_audio_tap
"$qa_audio_probe" --probe-tap "$fixture_pid" local.freely.capture-fixture \
  --capture-seconds 20 --qa-evidence-dir "$private_run/new-audio"
~~~

The opt-in receipt `audio.json` binds the little-endian mono PCM in `audio.f32` by SHA-256 and gives each packet's sample offset. The tap uses audio objects of the exact selected PID and checks the observed executable path and process start at both boundaries. The first sample timestamp comes from HAL, and the last sample and exclusive end are derived from sample count and rate. The tool verifies the clock before and after capture and rejects invalid samples, empty callbacks, missing packets and timestamp discontinuities. The observed sample span covers only recorded packets. Verify that it contains the complete timed WAV interval before scoring. The ordinary delivery probe continues to discard PCM. A denied audio grant or absence of a valid receipt leaves the playback-to-visible observation incomplete.

Keep the audio artifact and its timing index with the fixture hash, session report, scene trace and compositor bundle. Supply the observed onset and utterance end as `fixtureStartHostNs` and `utteranceEndHostNs` on `macos_uptime_raw`. Use the earliest composed frames that show the exact first correct words and final revision.

For a separate Preview diagnostic, the `FREELY_PREVIEW_FIXTURE` mode sends local PCM directly to the actual coordinator and can exercise its GPUI transcript and compositor. Its synthetic input timestamps are process-local and its PCM is never played through an audio device. The window snapshot suite supplies silence. Keep that diagnostic and the headless product-path AMI timing separate from the visible latency result on the installed signed candidate.

### Record composed desktop frames on Windows

Run the installed candidate with its default owned meeting service on a native Windows QA client. Enable scene tracing in a private local directory and retain the scene file from the panel and the session report from the meeting process. Run the standalone recorder on an explicitly selected disposable display and confirm the crop includes the transcript or answer being timed. Keep the existing capture settings. Use the direct-session override only when the plan explicitly calls for that comparison. [Windows recorder and frame review](../Benchmarks/STT/windows-compositor-capture.md)

Use the recorder's `capture.json` as the compositor index with clock `windows_qpc`. Keep `frames.bgra` beside it. Inspect adjacent frames by index and use their `displayHostNs` timestamps. For answers pass this index to `visibility-review`. For transcript observations reference it in `compositorIndex` and record the earliest reviewed `frameIndex` for each revision. When reviewing on another machine, privately copy the two files together before running the scorer. [Windows compositor QPC clock](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.direct3d11captureframe.systemrelativetime?view=winrt-26100)

Pair the video with an independent audio observation from the same Windows host. For system audio, use an approved loopback on the synthetic playback endpoint. For microphone input, measure the synthetic signal at the corresponding input. Retain the observed audio and valid packet timestamps privately, then align the frozen utterance to those samples to derive the audible onset and the word, utterance or question ends. WASAPI supplies QPC for a packet's first sample in units of 100 ns. Convert that timestamp to nanoseconds and add the sample offset at the observed sample rate. Leave replays with missing anchors, timestamp errors or discontinuities at a required boundary incomplete. Preserve the fixture and audio evidence hashes and report the observation uncertainty. Player dispatch times and recognizer segment ends cannot establish the audible boundary. [WASAPI packet timestamps](https://learn.microsoft.com/en-us/windows/win32/api/audioclient/nf-audioclient-iaudiocaptureclient-getbuffer)

### Bind reviewed frames to visibility

Write a private review JSON with `schemaVersion: 1`, `sessionId`, `generationId`, the observed model `profile`, host `clock`, `questionEndHostNs` and `outcome`. Set `firstVisibleFrameIndex` and `completedVisibleFrameIndex` to the reviewed zero-based frame positions in the compositor index. Omit unobserved frames and include `outputTokens` when the provider reports it.

```sh
kb run project-script -- script-benchmarks-stt-run visibility-review \
  --compositor-index /absolute/path/to/compositor.json \
  --review /absolute/path/to/frame-review.json \
  --output /absolute/path/to/new-visibility.json
```

The command verifies the raw recording hash and derives visibility times from the selected frame positions. The answer scorer checks those positions, timestamps and the compositor index hash again when it reads the result. Keep the generated visibility file with the private recording and use it as the replay's visibility evidence.

Score timed answers after collecting the session report, GPUI scene and independent visibility records.

```sh
kb run project-script -- script-benchmarks-stt-run answer-latency \
  --plan /absolute/path/to/answer-plan.json \
  --observations /absolute/path/to/answer-observations.json \
  --output /absolute/path/to/new-answer-report.json
```

Both inputs use `schemaVersion: 1`. Freeze the plan's `fastProfile` and `replays`, each with an `id` and exact provider/model `profile`. In observations record `candidateSha256`, `host` with `platform` (`macos` or `windows`), `architecture`, `osVersion`, `cpu` and `memoryBytes`, and the observed replay IDs. Each observed replay references `session`, `scene` and `visibility` files by `path` and `sha256`. Relative paths resolve from the observations file.

The visibility record uses schema version 1 and supplies the matching `sessionId`, `generationId`, `profile`, host `clock`, method `composed_desktop` and independent `questionEndHostNs`, `firstVisibleHostNs` and `completedVisibleHostNs` measurements. Include the raw recording as `capture` with its path and SHA-256. Generate the record with `visibility-review`. Visible answer timestamps require a `compositorIndex` reference with its `path` and `sha256`, and matching frame indices. Set `outcome` to `completed`, `cancelled`, `failed`, `empty` or `notVisible`, omit unavailable timestamps, and record `outputTokens` from the exact provider when available. Replays without evidence stay in the denominator. The scorer verifies hashes and timing joins. The observer must verify that the recorded pixels contain the expected answer.

The report gives observed p50 and p95 separately for each stage and profile. The reference path also checks p95 over the complete frozen plan, counting every missing measurement as slower than the observed results. The visible thresholds are 3 seconds to the first fragment and 8 seconds to the completed answer with 1–64 output tokens.

### Score visible transcript latency

Freeze one language cohort and exact speech profile per plan before replay. Use one synthetic timed utterance at normal playback speed per replay and mark only revisions that display that utterance. Record playback onset and the audible utterance end independently on the same host clock as the compositor. Measure the end from the played audio. The recognizer's segment timestamp is used for alignment.

`plan.json` uses schema version 1, the exact `profile` and `language` (`en`, `ru` or `mixed`). Each item in `replays` has an `id`, a `source` (`localUser` or `systemAudio`), `fixtureSha256` and a sorted `words` list with `text` and `endSeconds` relative to the audible fixture onset.

`observations.json` uses schema version 1, `candidateSha256`, `profile`, the same host metadata as answer timing and the observed `replays`. For each reviewed replay, give the planned `id`, `source`, `sessionId`, `clock`, `fixtureStartHostNs`, `utteranceEndHostNs` and the `outcome` value `reviewed`. Reference the `fixture`, `session` report, `scene` trace and `compositorIndex` JSON with relative `path` and `sha256` pairs. The compositor index points to the raw recording.

For each actual visible revision, record `segmentId`, `revision`, `final` (a Boolean), zero-based `frameIndex` and the verified `text` from that frame in the replay's `revisions` list. Use the first frame that shows that exact text and keep these reviews alongside your private synthetic recordings. Record an `id` and `outcome` of `failed`, `cancelled`, `empty` or `notVisible` for attempted replays without a review.

~~~sh
kb run project-script -- script-benchmarks-stt-run transcript-latency \
  --plan /absolute/path/to/transcript-plan.json \
  --observations /absolute/path/to/transcript-observations.json \
  --output /absolute/path/to/new-transcript-report.json
~~~

The scorer verifies SHA-256 for the waveform, retained session, GPUI trace, compositor index and raw recording. It checks the exact accepted revision and source, joins that revision to a GPUI paint and uses the reviewed compositor timestamp. Unicode alignment requires an exact block of at least two words and uses the earliest proved visible match for each reference word. It measures visible final latency separately against the independent utterance-end timestamp. The planned p95 gates are 0.9 seconds for a correct visible word and 1.2 seconds for visible final text. Missing and unmatched words or replays stay in the denominator. Review coverage and alignment errors before treating the report as native acceptance.

## Windows hidden idle

Use the signed candidate installed on a native Windows 11 client and a disposable QA profile. Complete the local Parakeet download, disable cloud providers for the test, and close Freely before starting the observer. Get the expected `freely-desktop.exe` SHA-256 from the signed candidate component inventory. Use a new absolute report path in an evidence directory you control.

```powershell
$audit = Start-Process -FilePath $installedFreelyExe `
    -ArgumentList "--hidden-idle-audit `"$newReportPath`" $expectedExeSha256" `
    -RedirectStandardOutput "$newReportPath.stdout.log" `
    -RedirectStandardError "$newReportPath.stderr.log" -NoNewWindow -PassThru
```

For each of ten cycles, start a meeting with both real sources, speak and play audio until both sources have delivered text, then choose **End** and confirm the end. Wait for meeting preparation to return before using **Hide Freely for full-display sharing**. Keep the panel hidden until the observer records both samples. For the next cycle choose **Freely End Display Sharing**, then **Freely Show**. Follow the progress in the standard-output log. The test exits after ten cycles or a failed observation and closes its contained test instance. Recover the persisted display-sharing lock with the same two Start menu actions before reopening the panel.

The observer runs the ordinary installed app in a Windows Job Object and keeps all owned descendants in that job. After a fresh, successfully ended capture, the owner timestamps verified concealment on the system performance counter (QPC). Each of the twenty observations reports individual working sets and their sum. The +2 and +30 second checkpoints use the owner’s timestamp, and the receipt records separately when the observer saw it. Each sample must complete within 125 ms of its checkpoint and each sum must be at most 30 MiB. Archive the JSON report and process exit code with the verified installer hash and Windows machine inventory. A complete gate requires exit code zero and `passed: true` in the report.

### Windows paced ONNX replay

The December 12 [direct ONNX diagnostic](../Benchmarks/results/macos-onnx-draft-diagnostic-20261212.json) ran on Apple Silicon with two CPU threads. Four empty-decode tone pairs took a median 971 ms with limited partial recovery versus 2,906 ms with full recovery. On 24 five-second AMI speech pairs, all texts matched and the medians were 502 and 498 ms respectively. No general speech throughput gain was observed. Native Windows scheduling and queue losses remain open.

Windows replay receipts record the guest CPU model, visible memory and process
CPU count. Hosted receipts also record the runner image version when available.

Both hosted component runs used the unsigned `9da8336` packages and a paired AMI
fixture paced over 14,490 seconds. The Windows 11 ARM64 worker ran throughout
and recorded a working-set change of −23.74% between the comparison windows.
Both input producers submitted 724,500 frames. The audio ingress queues reached
their two-second cap and dropped 1,246.64 seconds from the local track and
1,186.62 seconds from the system-audio track. On Windows Server x64, the first
memory sample without a worker was at 315 seconds, so the replay has no valid memory
comparison. Both runs failed the component gate. [Reports and trace digests](../Benchmarks/results/windows-onnx-four-hour-9da8336.json)

The 360-second `a5f4cc9` diagnostics recorded two decode deadlines in the
default x64 run, at 27.991 and 219.069 seconds after observation started.
That run stopped receiving new frames on both tracks. The x64 run with
intra-op spinning disabled processed the entire input timeline with its
original worker and still reported 26.50 and 20.08 seconds dropped. Both ARM64
runs also dropped audio. These are four observations from separate hosted
guests. All four missed the loss threshold. [Diagnostic results and hashes](../Benchmarks/results/windows-onnx-short-diagnostic-a5f4cc9.json)

The `f52d16d` diagnostics compared default ONNX decoding to the optional
encoder crop. All four runs received 18,000 frames per source and recorded
loss at the two-second queue limit. The default ARM64 run lost 26.56 and
26.08 seconds across its two tracks. The crop ARM64 run lost 1.62 and 2.86
seconds. The separate x64 guests recorded 198.84 and 199.66 seconds lost in
default mode and 101.78 and 102.92 seconds with the crop. No run met the
zero-loss gate. [Exact-source replay measurements](../Benchmarks/results/windows-onnx-short-diagnostic-f52d16d.json)

The two-minute `a81f859` comparison ran default then crop on the same guest
for each architecture. Both legs received 6,000 frames per track and verified
process retirement. ARM64 recorded 5.60 and 7.02 seconds lost in default mode
and 4.32 and 4.10 with crop. The x64 Server guest recorded 74.42 and 77.68
seconds lost in default mode and 35.28 and 32.10 with crop. It recorded four
decode deadlines in default mode and none with crop. All four legs missed the
zero-loss gate. [Same-guest replay measurements](../Benchmarks/results/windows-onnx-crop-pair-a81f859.json)

A separate Apple M5 Max diagnostic ran the pinned Parakeet encoder with ONNX
Runtime 1.24.4 on two frozen AMI tracks. Cropping the zero mel tail after the
same preprocessor kept the valid encoder length in all 16 pairs. At 0.32 seconds
the encoder took 407–441 ms with padding and 22–23 ms after cropping. Valid
encoder values differed in 14 of 16 pairs. A same-host Windows replay with the
shipped runtime must measure tokens, WER and queue losses before a production
change. [Shape diagnostic and input digests](../Benchmarks/results/onnx-encoder-length-local-macos-20261203.json)

#### Short-window recognition quality

Build a private quality fixture from the verified AMI `paired-corpus-v1` inputs.
The five-second profile divides the existing 300-second interval on each
track. The one-second profile uses the first minute on both tracks, including
the quiet local track. A word belongs to the window that contains its annotated
end. The receipt counts words that cross a window boundary and windows with no
reference words. Score all planned windows and record empty and failed decodes.
Use the same PCM and references for both modes. The 15-second WER regression
and its 24% threshold remain separate. [Frozen short-window receipt](../Benchmarks/results/onnx-short-quality-ami-en2001a.json)

```sh
kb run project-script -- script-benchmarks-stt-run product-ami prepare-short-quality \
  --cache /absolute/path/to/ami-cache --output /absolute/path/to/private-quality-fixture
```

On a new QA host, place the five `EN2001a.Headset-N.wav` files and
`ami_public_manual_1.6.2.zip` in the input directory and add
`--from-original-ami`. This path verifies the original SHA-256 values against
the pinned receipt, reconstructs the held-out local channel and four-headset
mix, and checks every PCM and metadata digest before generating the same
short-window plan. It uses Python's standard library.

`short-quality-fixtures.json` contains the reference text and exact PCM sample
ranges. Keep this file, the PCM, and the output transcripts in private scratch.
Publish paired measurements, aggregate references and errors, and input hashes.

For the hosted Windows comparison, dispatch **Rust desktop** with
`windows_onnx_soak` and `windows_onnx_short_quality`. Supply the completed
PR run for the same head and both provenance hashes. Each guest reconstructs
the frozen AMI fixture and compares default and crop using the installed MSI.
The artifact contains the input hashes, run receipt and aggregate window,
error, timing and worker counts.

The installed Windows quality probe uses the verified EXE and ONNX Runtime
hashes from the candidate inventory. Supply the frozen plan SHA-256 and the
verified model directory. Each mode gets a fresh owned worker and an explicit
warmup. The probe records aggregate errors and timing for all planned windows.

```powershell
& $freely --speech-soak --quality-pair --seconds 5 --fixture-plan $planPath `
  --fixture-plan-sha256 $planSha256 --model-root $modelRoot --output $newReceiptPath `
  --installed-exe-sha256 $executableSha256 --installed-onnx-sha256 $onnxSha256
```

A local comparison on the same Mac with ORT 1.24.4 alternated both modes
across all 240 windows. At five seconds, system-audio errors rose from 343 to
346 over 893 reference words. Median decoding for both tracks together fell
from 486 to 178 ms, and 32 of 120 windows changed final token IDs. At one
second, system-audio errors rose from 134 to 135 over 153 reference words, and
the median fell from 426 to 51 ms. The direct window probe ran without VAD.
Windows correctness and the release WER threshold require separate evidence.
[Paired quality measurements](../Benchmarks/results/onnx-short-quality-local-macos-20261203.json)

## STT gate

[The Swift speech benchmark ledger](archive/swift-preview/stt-gate.md) is the detailed candidate/source/methodology ledger. All five required candidate families were exercised against the same initial licensed natural AMI audio; TDT and whisper.cpp advanced to longer calibration and shared-process dual tests. The natural corpus has 25 min with 20 min calibration and 5 min held-out. It is one technical meeting, not a representative population.

| Candidate | 20 min calibration WER | Dual processing RTF (two sources / one source timeline) | Aligned first-correct-word p50 / p95 |
| --- | ---: | ---: | ---: |
| FluidAudio TDT v3 default variant | 29.66% | 0.550 | 383.7 / 3,082.1 ms |
| whisper.cpp base.en | 30.93% | 0.390 | 303 / 1,559 ms |

Both models failed the initial 900 ms partial p95 objective under this reference-alignment proxy. Matching coverage was 82.98% / 79.42%; errors/repeated words limit alignment. These numbers include source-time cadence/lookahead/correction delay; dispatch time is not substituted for speech latency.

The shared-process 20 min workloads had no skipped input and bounded scheduling delay (TDT 17.9 ms, cpp 11.4 ms). TDT recorded an RSS peak of 180.7 MB, a physical-footprint peak of 82.6 MB and a neural-allocation peak of 490.5 MB; cpp recorded an RSS peak of 636.5 MB and a physical-footprint peak of 748.9 MB. These categories overlap and must not be added together. Neural allocation was observed; actual ANE/GPU utilization and energy in joules are unmeasured. `powermetrics` requires unavailable elevated privileges.

The subsequent corpus with distinct audio for each source exposed quiet remote speech lost by the initial VAD floor. Calibration lowered the remote RMS floor from 0.004 to 0.001 while retaining the microphone threshold at 0.004. Pure silence still produces no inference calls. The frozen held-out decision selected TDT: remote WER 23.38% versus 29.19% for whisper.cpp, with weighted scores 0.8990/0.9024 inside the declared 0.02 tie band; accuracy and footprint determined the choice. The remote sample contains 894 words, three technical terms and only one recognized question. That question finalized 3.360 seconds after its annotated end (cpp 3.268 seconds): both missed the initial 1.2-second objective because another participant continued speaking inside the same system source. The local held-out reference contains only 28 words and cannot establish general microphone accuracy.

Five supplemental system-voice framework fixtures produced TDT WER 25.27% and exact identifier recall 37.5%; these synthetic results were not used to rank human-speech accuracy. Initial and failed runs are retained. See the [selection](../Benchmarks/STT/results/backend-selection.json), [held-out summary](../Benchmarks/STT/results/paired-heldout-summary.json) and [synthetic regression](../Benchmarks/STT/results/synthetic-regression-summary.json).

On December 1, the Rust `ami-heldout` replay at revision `25ed97cce09fa7317c54adafb9fd19cb7f1aff99` met the 24% English regression threshold on the same frozen AMI EN2001a remote source. The verified Core ML Parakeet TDT v3 model (`7dd20fe6b1797d35f5e3307e8b1732d9a178edfe`) processed 300 s and 15,000 frames per source on the Mac listed above. The whole-source [endpoint scorer](../Benchmarks/STT/endpoint_analyze.py) counted 210 errors over 894 remote reference words (23.49%) and 14 over 28 microphone reference words (50.00%). The executable SHA-256 is `73bc3102aa231a9521c9822f583c7cc4d0871acf6a51dc7d676b506fe9b32c19`. The unpaced direct Core ML replay covers this accuracy regression. Installed-app recognition, other languages and visible latency require separate evidence.

The December 2 run on `162c1bd` reproduced 210 errors across 894 remote reference words, for 23.49% WER. The local channel had 14 errors across 28 words. Cargo confirmed the exact replay executable hash and the model check verified all 21 files. The raw hypotheses were rescored independently. [Result and input digests](../Benchmarks/results/macos-parakeet-ami-heldout-162c1bd.json)

To repeat the same unpaced WER check through a packaged Parakeet worker, build `spike_a_stt` with `--features freely-desktop/ami-product-benchmark`. Add `--packaged-worker` with the absolute path to the verified DMG's `Contents/Helpers/FreelySession.app/Contents/MacOS/FreelySession` executable after `MODEL_DIR`. Record the DMG and helper hashes. Use the same verified AMI cache and model, a fresh private results directory and the endpoint scorer's default AMI word profile. This launches the helper's headless Core ML entry point. The replay still feeds the same paired sources in 20 ms frames and applies the same VAD and endpoint rules.

The paired unpaced replay through the `f086626` packaged worker matched the
in-process control's decode schedule, endpoint boundaries and hypothesis
bytes. Both scored 210 errors over 894 system-audio words (23.49% WER) and
14 over 28 local words (50%). Each processed 15,000 frames per source with
external networking blocked. [Packaged held-out receipt](../Benchmarks/results/macos-parakeet-ami-packaged-f086626.json)

Use the opt-in `ami-heldout-paced` mode of the same benchmark binary for direct Core ML component timing. Use the exact verified model and paired AMI cache and a fresh output directory.

```sh
"$spike_a_stt" verify-model "$model_dir"
"$spike_a_stt" ami-heldout-paced "$ami_cache" "$new_run_dir" "$model_dir"
kb run project-script -- script-benchmarks-stt-aligned-latency \
  "$new_run_dir/paced-heldout.jsonl" "$new_run_dir/paced-fixtures.json" \
  --expected-replays "$new_run_dir/paced-replay-plan.json" --require-input-clock \
  --output "$new_run_dir/paced-aligned.json"
kb run project-script -- script-benchmarks-stt-endpoint-analyze \
  "$new_run_dir/paced-heldout.jsonl" --output "$new_run_dir/paced-endpoints.json"
```

An independent feeder follows absolute 20 ms deadlines for the paired PCM frames. Recovery leaves at least 10 ms between frames. An input more than 40 ms past its original deadline or a full queue fails the run. Both scorers check the declared paced replay against these bounds using the actual input timestamps. Each `input` row records source, integer sample boundary and actual arrival on the shared monotonic elapsed clock. The trace records cumulative hypotheses for word alignment, includes the final decode as a labeled hypothesis observation, and retains separate per-window final texts for WER. Question final and silence final timing use the observed input boundary containing the respective annotated question end or latest reference word end. Missing input clocks and unmatched words remain in the alignment denominator. These component measurements do not establish application publication or compositor timing. The trace contains the benchmark's speech hypotheses and is written only by the explicit benchmark command.

On December 2, `c3c244a` delivered all 30,000 paired input frames in 300.00549 seconds. The maximum observed input-clock deviation was 12.34 ms. Remote first-correct-word p95 was 1.503 s over 759 matched words from 893 timed reference words. The local channel matched 15 of 28 words at p95 0.414 s. These times end at observed Core ML hypotheses. [Paced result and trace digests](../Benchmarks/results/macos-parakeet-ami-paced-c3c244a.json)

### macOS product-path AMI timing

A second controlled comparison on December 12 added 160 ms of silence to Core ML draft inference only. The extra samples never enter the transcript clock, the capture queue or final inference. Both 300-second coordinator trials delivered all frames and identical text and endpoints for all 81 finals. First-correct-word p95 was 1.719 s for the control and 1.468 s with silence. Stable-word p95 moved from 2.356 s to 1.973 s. Of 921 timed words, 775 and 777 matched respectively, with 653 and 693 matched within 900 ms. The 900 ms p95 target remains unmet. Three earlier trials missed the input timing bound. [Calibration, failed attempts and paired results](../Benchmarks/results/macos-parakeet-draft-padding-20261212.json)

In the earlier December 12 comparison, limiting draft recovery to one retry produced 769 matched words from 921 timed references across both tracks. The baseline matched 775. Correct words reaching the coordinator within 900 ms rose from 658 to 665. The matched-word p95 went from 1.591 s to 1.533 s. All final hypotheses matched the baseline. Two runs missed the feeder deadline and remain recorded. The held-out final regression measured 210 errors in 894 system-audio words and 14 in 28 microphone words through both the direct and packaged Core ML paths. [Method, tradeoffs and digests](../Benchmarks/results/macos-parakeet-draft-recovery-20261212.json)

Use the same fixed paired AMI data and prepare outside the checkout. This opt-in benchmark feeds both production source pipelines through a headless SessionCoordinator and one Core ML child. The response timestamp records when the source task receives the worker result. The accepted revision time follows conversation reconciliation and precedes transcript watch publication.

```sh
kb run project-script -- script-benchmarks-stt-run product-ami prepare \
  --cache "$ami_cache" --output "$prepared_ami"
kb run project-cargo -- cargo-build --locked --offline --release \
  --target aarch64-apple-darwin \
  --features freely-mac-host/desktop-release,freely-desktop/whisper-local,freely-desktop/ami-product-benchmark \
  -p freely-desktop --bin ami_product_timing
"$ami_product_timing" "$prepared_ami" "$model_dir" "$new_private_trace"
kb run project-script -- script-benchmarks-stt-run product-ami score \
  --trace "$new_private_trace" --prepared "$prepared_ami" --output "$new_component_report"
```

Use absolute paths for the native command. It feeds the frozen 300 seconds and a second of silence per source so the product can finalize before End. The denominator is the original 28 local and 893 remote timed word endings. The scorer checks both loaded PCM hashes against the prepared inputs. The raw trace includes the benchmark transcript and is created privately by the explicit binary built with `ami-product-benchmark`. The measurement covers accepted transcript revisions from a fixture. Live capture, foreground presentation and compositor timing require separate evidence.

For a hypothesis checkpoint, append `--record-decoder-hypotheses` after the
new trace path. Each successful decode row then contains
`preSuppressionHypothesis`, the exact text received by the source pipeline
before its empty and repeated-text checks. That field can be an empty string.
The private trace pairs it with `emittedRevision` and the existing clock fields.
Keep these hypotheses in the private trace and share aggregate timing results.
Each new decode row records `representedStartSeconds` and
`representedEndSeconds` relative to the paced input origin. The scorer
validates the nonempty input frame range when the start is recorded and
continues to read older traces that contain only the end.

The fixed-tail replay used the same Parakeet model, VAD and 60-second AMI
excerpt, with an experimental 80 ms cadence. All six earlier windows contained
the complete annotated word by the 0.9-second deadline. The expected token
appeared in the matching decode of each case after adding 1.22–3.28 seconds
of input from the same starting frame. The test checks token presence in
decoder hypotheses. [Fixed-tail receipt](../Benchmarks/results/macos-parakeet-prefix-window-3dba2e1.json)

On December 3, a paired replay on `20e303a` compared 160 ms and 80 ms on the
same 60-second excerpt, using a fresh Core ML worker each time. Among the same
159 of 181 matched words on the system-audio track, p95 at coordinator
acceptance moved from 1.838 s to 1.811 s and the maximum rose from 3.443 s to
3.707 s. The experiment ran 536 system-audio decodes, up from 308. Both runs
accepted all 3,050 input frames per track. The timings describe experimental
intervals. The product's windowed pipeline uses a 320 ms interval. [Aggregate timing and input digests](../Benchmarks/results/macos-parakeet-partial-cadence-ami-20e303a.json)

The standalone macOS CPU Whisper Small q5_1 worker decoded all 12 requests
for those six prefix pairs. The expected token appeared in one early window
and four later windows. The earlier Parakeet replay found it in zero early
windows and all six later windows. The 12 requests used seven distinct PCM
ranges, and the Whisper socket-to-result time was 564–616 ms. This measures
token presence and standalone worker time. [Verified comparison receipt](../Benchmarks/results/macos-whisper-fixed-ami-f086626.json)

The December 2 run on `aa6eb9b` delivered 15,050 frames per source through
the product coordinator and Core ML worker. Remote p95 to the first
accepted correct word was 1.530 s across 756 matches from 893 timed words.
Local p95 was 0.774 s across 13 of 28. The separately ranked p95 between
observing a worker response and accepting the revision was about 0.09 ms.
The raw trace was rescored independently. [Product-path result and digests](../Benchmarks/results/macos-parakeet-ami-product-timing-aa6eb9b.json)

Use the retained trace and verified prepared inputs to decompose that same
matched-word cohort. This command writes only aggregate timings and digests.

```sh
kb run project-script -- script-benchmarks-stt-run product-ami decompose \
  --trace "$private_product_trace" --prepared "$prepared_ami" \
  --source-receipt /absolute/path/to/macos-parakeet-ami-product-timing-aa6eb9b.json \
  --output "$new_decomposition_json"
```

On the same 756 remote words, p95 was 306 ms to the first represented decode
boundary at or after the word's input frame and 1.460 s to the boundary of its
first matched revision. Reported native processing for those matching windows
was 96.8 ms at p95. With one-word matching blocks on the same cohort, p95 to the
accepted revision was 1.496 s. The decode boundary is a point on the input
timeline. It gives no evidence of what the listener could see. [Aggregate decomposition](../Benchmarks/results/macos-parakeet-ami-product-decomposition-aa6eb9b.json)

A sequential A/B replay on the same M5 Max changed only the benchmark build's
partial cadence, from 320 ms to 160 ms. Across the 759 remote words matched in
both runs, p95 to the accepted revision was 1.538 s at 320 ms and 1.392 s at
160 ms. Both runs accepted 15,050 frames per lane, with 683 stable remote word
matches. Remote decode windows increased from 841 to 1,483. The experiment
retains the paired timing, input and executable digests. [Cadence comparison](../Benchmarks/results/macos-parakeet-partial-cadence-ami-aa6eb9b.json)

For the next profiling checkpoint, retain each decoder hypothesis before the
empty or repeated-text filter in a private benchmark trace. Review the first
temporal boundary and the following windows for a predeclared set of delayed
words. Compare each hypothesis with the emitted and accepted revisions so that
recognition delay and publication delay can be measured separately.

The explicit decoder-checkpoint replay on `e43cade` recorded 848 successful
remote decodes. All 630 emitted hypotheses matched the text accepted by the
coordinator exactly. The other 218 checkpoints contain 100 empty hypotheses and
118 repeats of already emitted text. Of the 61 remote words first matched after
1.2 s, 58 had an earlier successful decode past the word end in the matching
segment and 24 had an earlier published hypothesis. For 48 of the 58, the
normalized reference word was absent from all such earlier hypotheses. The
accepted-word p95 was 1.398 s over 755 of 893 timed remote words. This replay
measures the decoder and coordinator stages.
[Aggregate checkpoint receipt](../Benchmarks/results/macos-ami-decoder-checkpoint-e43cade.json)

Among the 67 remote words first matched after 1.2 s, 65 first appeared in
partial revisions and two in final revisions. These timings start at each
word ending. The final-revision target requires independently annotated
utterance ends and the corresponding displayed text.

The packaged macOS Core ML worker from `fc027d4` recognized the final two
reference words on 110 of 133 spontaneous AMI question windows from 11
speakers across three meetings. Three responses were empty and 20 did not
match. Automatic-assistance precision and recall require real start events
and reviewed negative intervals. [Question-tail result and trace digests](../Benchmarks/results/macos-packaged-ami-question-tails-fc027d4.json)

On December 1, the packaged macOS speech worker from `6f5cc49` decoded 539 read Russian questions from 437 Common Voice contributors with networking blocked. Each backend received the same 2,294.97 seconds of audio, one 16 kHz window per recording. The Unicode scorer used all 3,302 reference words. Both backends completed every clip and produced no empty output. [Corpus](../Benchmarks/STT/release-corpus.md#rebuild-the-russian-scripted-cohort) · [Hashes and measurement receipt](../Benchmarks/results/macos-packaged-russian-common-voice.json)

| Model | Word errors | WER |
| --- | ---: | ---: |
| Core ML Parakeet TDT v3 int8 | 262 | 7.93% |
| Whisper base q5_1 with Russian language selected | 1,005 | 30.44% |

On December 12 a separate ad hoc Desktop worker repeated the 539 Russian clips with all three local profiles. Parakeet measured 7.93% WER, Whisper base 30.44% and Whisper small 15.93%. All 1,617 final hypotheses matched earlier results. On one 8.1-second RUEG retelling, none of nine model and language combinations preserved the complete English insertion. This single failure cannot estimate overall mixed-language accuracy. [Russian and mixed-language diagnostic](../Benchmarks/results/macos-packaged-russian-mixed-20261212.json)

The recordings have unknown acoustic conditions. Conversation, mixed-language speech, live capture, visible-text timing and automatic assistance require separate runs.

The packaged Core ML worker from `6bc6c60` repeated the offline Parakeet run on all 539 questions. It made 262 errors across 3,302 reference words for 7.93% WER. All decoded texts matched the earlier run, with zero failed or empty clips. The receipt binds the result to the DMG and the packaged worker. [Packaged Parakeet receipt](../Benchmarks/results/macos-packaged-russian-wer-6bc6c60.json)

## Integration and platform timing

- Real model installation through the app verified 21 files / 483,105,645 bytes. The Core ML load/silence sanity check passed inside the proper app bundle.
- Actual bundled idle SIGTERM graceful termination: 60.08 ms in `Benchmarks/results/app-idle-termination.json`. Native capture/decoder teardown is a separate measurement.
- The first 60 s paced two-source integration smoke **failed no-audio-loss**: 40 ms lost through ingress lock contention. Its [original result](../Benchmarks/results/integrated-soak-60s-before-ingress-fix.json) is preserved. After replacing the try-lock ingress with a preallocated SPSC queue, the [60 s rerun](../Benchmarks/results/integrated-soak-60s.json) passed: zero drops/gaps in both sources, 25 retained segments, at most 80 ms observed queue, 16.85 ms teardown, and zero owned tasks afterward. RSS at the 30 s warm reference was 635.11 MB and 639.03 MB before stop (+3.92 MB). This run predates the UI-host mode and is not four-hour evidence.
- The [actual native microphone smoke](../Benchmarks/results/native-microphone-smoke.json) received 6,564 native 48 kHz frames and produced ten retained segments using the selected real model, with zero observed drops. Stop took 28 ms and cleared the transcript. The last observed RTF was 0.271, local processing delay 52 ms and finalization delay 524 ms; these single observations are not p50/p95 or accuracy estimates. The artifact identifies the exact earlier Release binary; subsequent presentation/logging changes require separate final-bundle UI evidence.
- The [passive overlay check](../Benchmarks/results/overlay-passive-focus.json) delivered 100 fixture updates through the production NSPanel without activating the test process or changing the frontmost application. It does not cover a live endpoint, Spaces/fullscreen or meeting receiver capture.

- No real Grok credentials/registered OAuth client are configured. Text/vision first-delta/useful-answer timing, provider token/cache/cost usage and internet p95 are **unmeasured**.

## Historical Swift four-hour paced integration soak

The [raw result](../Benchmarks/results/integrated-soak-14400s.json) and [run/audit metadata](../Benchmarks/results/integrated-soak-14400s-run.json) bind the immutable packaged source, test binary, corpus manifests and complete log. The original process completed normally; four selected tests in two suites passed in 14,401.149 seconds. The raw result SHA-256 is `2346be8a0d9769b573a01a08a0e03e6c2e1954ab8db386daaf7069d7cfddcbdd`.

| Measurement | Observed result | Original limit / interpretation |
| --- | ---: | --- |
| Active processing duration | 14,400.000220 s | Full four hours, independently checked beyond the pass flag |
| PCM offered, each source | 14,400.06 s; 720,003 frames; 230,400,960 samples | Each 1,500 s licensed source repeats 9.60004 times |
| Dropped audio / retained gaps | 0 / 0 for both sources | No normal-workload audio loss |
| Maximum observed ingress queue, local / remote | 0.14 / 0.24 s | 2 s per-source ingress cap; sampled observations |
| Maximum retained transcript | 167 segments / 9,736 UTF-8 bytes | 2,000 segments / 2 MiB |
| RSS at 600.0019 s warm reference | 658.516 MiB | Warm baseline includes this scenario's resident assets and views |
| RSS immediately before stop | 669.906 MiB | Growth is measured before cleanup |
| Additional retained RSS | **11.391 MiB / 1.730%** | **128 MiB** allowance: max(128 MiB, 5% of warm RSS) |
| Sampled RSS peak | **670.641 MiB** | 4 GiB objective; samples do not establish an instantaneous absolute peak |
| Coordinator / UI cleanup | 55.959 / 13.247 ms | **69.206 ms total**, below 2 s |
| Owned tasks / provider jobs after stop | **0 / 0** | Two immutable model caches intentionally remain resident |
| Recorded provider requests / completions | 239 / 239 | 191 foreground answers observed; no live provider quality/latency claim |
| Memory / thermal samples | 481, approximately every 30 s; all nominal | Full monotonic timeline retained; host was not otherwise idle |

The workload is **sparse local inference alongside sustained remote inference**. Local decoded-window coverage was 664.84 s (4.62% of offered PCM), remote 12,837.96 s (89.15%). `SourcePipeline.analysisSeconds` accumulates newly covered VAD-window time after successful inference, including padding/silence. It is not ground-truth speech duration, all offered audio, or a repeated-prefix work count. Source floors differ (0.004 local, 0.001 remote). Processing time was 132.582 s local and 2,974.082 s remote; processing/offered-audio RTF was 0.00921/0.20653, a combined 0.21574 against one source timeline. This does not establish four hours of dense simultaneous speech or quiet-microphone recognition accuracy.

The hidden production views received 171,232 state updates and 1,260 answer updates, performed 15,671 layouts and retained two native text views (maximum 200 text bytes). Cleanup removed the temporary store; no credential/token-store access or preference file was observed. No window was shown or made key/main. This measures retention in a test process, not visible long-answer rendering, a proper app-bundle session, actual microphones/ScreenCaptureKit, or a meeting receiver. The recorded provider had **zero cancellations**, so provider cancellation relies on separate focused regressions, not this soak. The last monitor was five frames (100 ms) behind each feeder; session stop intentionally releases queued tail audio, and complete tail transcription is not claimed.

OAuth fixture diagnosis/regression builds and the [clean-checkout build intervals](../Benchmarks/results/clean-checkout-verification.json) overlapped the run; no other model jobs ran. Power/thermal and overlap context are preserved rather than presenting this as an isolated laboratory run. The passing paced soak is separate from the accelerated core replay and does not override failed STT latency objectives or blocked live integrations.

### Reproduce the Swift preview benchmarks at revision `5e324d2`

```sh
./script/benchmark.sh --core
Benchmarks/STT/run.sh build
Benchmarks/STT/run.sh corpus
Benchmarks/STT/run.sh models
Benchmarks/STT/run.sh test
./script/benchmark.sh --stt-initial
./script/benchmark.sh --stt-dual 1200
./script/benchmark.sh --soak 60
FREELY_SOAK_UI=1 ./script/benchmark.sh --soak 14400
```

The soak requires cached verified models and the paired licensed corpus. It performs real paced local inference/context/generation coordination with a recorded LLM fixture. The optional UI mode hosts production SetupView and NativeAnswerView in a hidden NSWindow, retains actual coordinator updates and verifies cleanup without accessing credentials, writing preferences or activating a window. This measures view retention inside the test process; proper app-bundle usability and visible interaction are separate checks. It is opt-in and ordinary CI skips it. Raw hypothesis/audio/model assets are kept in ignored local folders; compact source/metric summaries are checked in. No synthetic provider result is counted as internet/model performance.

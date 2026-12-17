# Test Freely in a silent Mac

Use [the runner](../script/qa/macos.py) on Apple Silicon to exercise the
real signed application bundle on its own virtual display. You can keep
working in your current login. The runner needs no Accessibility, recording
or microphone access on your Mac.

## First run

Use Python 3.11 or newer, the normal [build tools](../CONTRIBUTING.md) and
[Tart](https://tart.run/quick-start/) with guest execution support. The
tested Tart version is 2.43.0. Pass `--tart /absolute/path/to/tart` if it is
outside your PATH. Run from the repository root.

```sh
./script/build_and_run.sh --release --build-only
app="/absolute/path/printed/by/the/build/Freely.app"
python3 script/qa/macos.py --app "$app" --prepare --conflict
```

`--prepare` allows the initial download of the pinned macOS image.
The default is macOS 15. Use `--macos 26 --prepare` once to cache the
second guest, then use `--macos 26` alone. Allow roughly 26 GB of
transfer per image and additional space for the unpacked image and
temporary clone. Subsequent runs reuse only the base image. Omit
`--prepare` for cache-only operation. Set `FREELY_QA_TART_HOME` to choose
a dedicated Tart cache before the first run. Its default is
`~/Library/Caches/Freely-QA/tart`. The guest gets five virtual CPUs,
8 GiB of memory and a 1440 × 900 display.

The default **smoke** run starts with an empty profile. It switches the
window behind Freely from black to white and compares the welcome panel
in `01-backdrop-black.png` and `01-backdrop-white.png`. The margin must
change while the primary button stays solid.

The runner checks the native `⌘\` registration, sends real macOS key events with Freely and
Finder active, holds the chord, clicks Hide and uses the menu item. It
checks the process IDs, window number, focus, exact visibility revision and
window position. A guest observer retains the native menu bar item and
**Show Freely** command to detect replacement. It also checks releasing
Command first. The driver holds the grip and checks both dotted guides
against the center of the usable screen. It captures the desktop mid-drag,
moves through the snap, holds Option for precise placement and checks that
mouse-up removes both guides without changing focus. Look for
`dragging-onboarding.png` and, in a meeting, `dragging-compact.png` and
`dragging-meeting.png`. The English smoke run at 100% text size also saves
each backdrop opacity in Settings, then restores an unsaved draft after
hiding the panel with the profile import sheet open.
It also checks 100 passive updates and deliberate panel retirement for
full-display privacy. `--conflict` reserves the chord before launch and
checks the conflict message and automatic recovery when the other owner
releases it. The old Control–Option–Space chord must leave visibility and
the revision unchanged, both while hidden and while visible.

Add `--locked-position` to start with a synthetic unfinished guide, no saved
placement and the current shortcuts. The runner checks that the locked panel
stays put and that **Unlock position** changes only the lock. It drags by
the grip, title, blank header and gap just before **Hide**, checks the guides
and Option, then quits and reopens the unfinished guide at the saved position.
Use `--scenario meeting --whisper "$speech"` to exercise all five steps,
the model chooser and the answer connections page. After the meeting, the
runner locks the panel through **Actions**, checks Hide and another relaunch,
then unlocks it again.

For a full layout check without starting capture, use the verified Parakeet
files described below. The **guide** scenario checks the lock on every page,
unlocks on Review, then repeats the steps with the panel movable.

```sh
python3 script/qa/macos.py --app "$app" --scenario guide --parakeet "$model_dir" --language ru --text-size 200
```

To test an upgrade, add `--upgrade-from /path/to/1.0.0/Freely.app`.
The runner copies both bundles to the guest and seeds a synthetic Desktop
profile with the 1.0.0 shortcuts and position lock. It reproduces the denied
keyboard tap and the old panel exit, quits that idle host, then opens the
updated app and uses Tab and Enter or Space to unlock it.
With `--conflict`, the runner also holds the guest settings file lock during
the first unlock attempt. The panel must stay locked, report the write error
and allow a retry after the writer releases the lock.
It checks the new binding on disk and compares every other shortcut.
The English upgrade smoke run also checks a custom chord, an unbound
toggle, both types of opt-out and a conflict with a custom Hint.
The guest never receives your Mac's settings or credentials.

## Exercise a meeting

Supply the public model files separately. Use the exact
[Whisper Base Q5_1](../crates/freely-stt/models/whisper-cpu.json) file or
replace `--whisper "$speech"` with `--parakeet /path/to/model-directory`
for [Parakeet](../Resources/Models/macos-parakeet-v3.json). The runner
checks the hashes. Freely must also discover and verify the files in
the guest. The offline scenario leaves the network download untested.

```sh
speech="/path/to/ggml-base-q5_1.bin"
python3 script/qa/macos.py --app "$app" --scenario meeting --whisper "$speech" --cycles 8
python3 script/qa/macos.py --app "$app" --scenario transcription-only --whisper "$speech" --idle-samples
python3 script/qa/macos.py --app "$app" --scenario deny-audio --whisper "$speech"
```

**Meeting** exercises audio selection, model availability, an optional
answer connection, review, start and the native permission dialog. It
moves the compact panel, hides it, plays synthetic speech into the guest
audio path and requires new transcript segments while hidden. It restores
via the menu and the shortcut, moves the expanded panel, asks for an answer,
checks an unsent question across Hide, pauses and resumes the original
meeting, ends without saving and quits. A fresh launch must recover the
saved placement, skip completed onboarding and leave capture off.
**Transcription only** skips the
answer connection. **Deny audio** refuses the selected permission and
checks recovery guidance and the absence of captured audio.

The meeting journeys also test screen privacy against a solid green window
behind the real panel. The driver captures the whole guest display and
requests a separate window screenshot before, during and after protection.
It checks the underlay pixels, the original local window and the meeting
processes, repeats the check with Actions open and exercises compact pause
and resume. The streaming fixture toggles privacy while the first answer
is still arriving. Inspect `privacy-*.png` and the corresponding sample
counts in `result.json`. The driver also checks the recording warning
on the native accessibility button. These checks describe only the pinned
guest and its screenshot tool.

Check video separately in a disposable guest with synthetic content.
Start a silent full-display recording with privacy already on, switch it off,
then switch it back on. Repeat with a region recording starting with privacy
off. Keep a moving clock behind the panel, open Actions while protected
and inspect the saved video. Check the receiving participant's video too.
The [observed results](privacy-and-permissions.md#why-a-screenshot-alone-is-insufficient)
varied by macOS version and capture method.

By default, **meeting** connects to a loopback HTTP server with a scripted
model list and streaming response. This fixture and both custom modes keep
the answer in flight until Hide completes. The original request must finish
while hidden with no duplicate request. Choose one of these options for more
coverage. With llama.cpp, the driver briefly pauses only its own guest
server while the Hint request starts. It resumes inference as soon as Hide
completes, then checks for a completed answer on the same hidden meeting.
Never pass credentials, a personal server profile or a home
directory as input.

| Additional arguments | What runs in the guest |
| --- | --- |
| `--llama /path/to/bin --gguf /path/to/model.gguf` | A local llama.cpp server with its runtime libraries, using the supplied model on CPU |
| `--ollama /path/to/bin --gguf /path/to/model.gguf` | The Ollama CLI and a fresh local model store with cloud access disabled |
| `--lm-studio /path/to/official.tar.gz --gguf /path/to/model.gguf` | LM Studio's headless server with the [pinned archive and Qwen model](../script/verify_hosted_lm_studio.py) |
| `--custom key` | A custom endpoint that rejects the first synthetic key. The replacement must pass a reviewed test and generate an answer through the guest Keychain. |
| `--custom no-key` | A custom endpoint that rejects any authorization header |

The three local servers start **after** the first connection attempt.
The same UI must retry successfully, list the actual models, verify the
selection and complete a meeting answer. Check [provider coverage](connection-checks.md)
before interpreting a result.

## Other checks

- Use `--microphone /path/to/BlackHole2ch-0.7.1.pkg` with a meeting or
  denial scenario for the microphone path. The runner checks the pinned
  [BlackHole](https://github.com/ExistentialAudio/BlackHole) package,
  installs it and restarts Core Audio only in the disposable guest.
  Synthetic speech goes directly to the guest loopback device.
- `--cycles N` repeats 1–100 hide/show pairs, both before and during a
  successful meeting. The first pair includes a held chord and six repeat
  events. Eight rapid backslash presses with Command held must then
  produce eight toggles.
- Add `--hidden-minutes 15` to a successful meeting scenario to check a
  longer call. The guest stays awake and plays a distinct synthetic sample
  at the start and each minute for up to an hour. The same meeting must
  keep transcribing without bringing up a window. The private status reply
  exposes the meeting-relative start time of the latest finalized line.
  This advances even when the ten-minute retention window keeps the
  number of segments steady. Drafts and audio gaps do not count. A long
  transcript opens at the latest line. The driver scrolls back to the
  meeting controls before pressing Hint or Pause.
- Use `--scenario smoke --language ru` for the language switch or add
  `--text-size 200` to use a synthetic locked profile with current shortcuts.
  These layout checks skip the separate Settings and display-sharing tests.
- Add `--narrow` to the Russian large-text smoke run to open at 520 points
  wide. It requests an offline update check inside the guest and verifies
  that the notice leaves both **Unlock position** and **Hide** accessible.
- Add `--dark` to switch the guest to Dark Mode using System Events.
  The runner handles the guest agent's automation prompt only in that
  disposable login and checks the background in the welcome screenshot.
- `--input-test /path/to/spike_b_gpui` adds a native AppKit editor test.
  `--vault-tests /path/to/freely_llm-test /path/to/llm_tests-test` runs
  the three isolated, normally ignored vault tests with disposable data.
  Build both test executables with `cargo test --locked -p freely-llm --no-run`.
- `--idle-samples` adds the [benchmark](benchmarks.md) process inventory
  to one transcription-only run. Read the timing, per-process bytes and
  `within_limit` values separately from the journey result. A release
  measurement still needs ten cycles of the installed signed candidate.

## Inspect a run

The first output line names a new private directory under `target/qa/`.
Use `--output /path/to/new-directory` to choose another. Start with
`overview.md` to review the numbered PNGs and follow each process and
visibility change without switching to a live guest.
`run.json` identifies the image, executable hashes, fixtures and options.
`result.json` records the steps, identity checks, counters and outcome.
The runner also collects `guest.log` and, when the guest is reachable,
`failure.txt` and `failure.png`. A missing receipt or an incomplete run
is a failure. Keep these files private.

## Isolation

The runner uses a new clone for each invocation. Graphics, host audio,
clipboard and USB accessories are disabled. A private socket discards
guest Ethernet frames. Guest loopback stays available. Only a temporary
read-only input directory is mounted. The driver checks the virtual
hardware, logged-in console user, run token and absence of a previous
Freely profile before doing any UI work. The native probe also checks
its environment. The keyed fixture can approve one-time access to its
exact synthetic Keychain entry inside this clone. It never grants
persistent access.

The runner collects individual evidence files, stops the VM and deletes
its own clone on success or failure. It has no host GUI fallback. After
an interrupted host process, check the dedicated Tart cache for the
specific run's clone before removing anything. For offline guard tests,
run `python3 -m unittest discover -s script -p 'test_macos_qa.py'`.

<p align="center">
  <img src="docs/assets/freely-banner.svg" width="100%" alt="Freely">
</p>

**Freely transcribes both sides of a call on your Mac.** Choose a microphone and a meeting app, then follow the live transcript without a Freely account. Connect an AI model if you want help drafting a reply or catching up on the last five minutes.

[Releases](https://github.com/4wl2d/Freely/releases) · [Privacy](docs/privacy-and-permissions.md) · [Build from source](#build-from-source) · [Documentation](docs/README.md)

## Your first meeting

1. **Choose your audio.** Select a microphone for your voice, a meeting app for other speakers, or both. A browser can include sound from other tabs.
2. **Set up transcription.** Download and verify Parakeet or choose multilingual Whisper. Either model works offline after setup.
3. **Choose whether to use AI.** Connect a model and verify it, or go on without one (**Not now**). You can change this later in Settings.
4. **Review and start.** Click **Start meeting**, then allow the selected audio sources when macOS asks. Check the source levels as people speak.
5. **Save what you need.** Export the transcript or a completed summary as Markdown or plain text. **End meeting** clears the meeting from memory.

To use a **ChatGPT plan**, install the complete Mac app from [Releases](https://github.com/4wl2d/Freely/releases). Choose **ChatGPT plan** and **Continue with ChatGPT**, sign in through your browser, then approve plan use and [verify a model](docs/connection-checks.md#answers). The test and meeting answers count toward your plan limits.

## Keep the panel out of the way

On Mac, drag the grip, title or empty header space at any setup step. If the panel is locked, choose **Unlock position** beside **Hide** first. Freely remembers the new position when you hide it or quit.

While you drag, dotted lines mark the center of the usable screen. A line brightens when the panel snaps to it. You can also align the panel with an edge, a corner or the upper guide. Keep dragging to pass a guide, or hold <kbd>Option</kbd> on Mac or <kbd>Alt</kbd> on Windows for precise placement. The guides disappear when you let go.

The panel starts at 76% backdrop opacity, including during setup. Open **Settings → General → Panel background** and choose **Balanced 85%** for a darker tint in Dark Mode or **Solid 100%** for a solid background; **See-through 76%** returns to the default. Freely 1.2.0 treats the previous 94% preset as the new default. On Windows, the same choice is also under **Actions → Shortcuts and panel** during a meeting with AI answers. macOS Reduce Transparency and high-contrast modes, and Windows contrast themes, keep the background solid.

On Mac, press <kbd>⌘</kbd> + <kbd>&#92;</kbd> (Command–backslash) to hide or show Freely from any app. The shortcut works without Accessibility permission. **Hide** keeps your meeting, transcription, answers and drafts alive. Press the shortcut again or choose **Show Freely** in the menu bar. Use the [display-sharing control](docs/privacy-and-permissions.md#before-sharing-a-display) before broadcasting a full display.

## During a meeting

Use **Privacy off** (the shield in the compact panel) to request screen capture protection while you keep working in Freely. Select it again to restore normal capture. The setting applies to all Freely windows, including Presentation, until you switch it off or quit. **Check the shared view or recording before showing sensitive content.** The built-in macOS recorder can show Freely even when a screenshot hides it. See [screen privacy and its limits](docs/privacy-and-permissions.md#screen-privacy).

The compact panel keeps the timer, audio levels, pause or resume, and **Hint** within reach. Expand to type a question, read the transcript or work with an answer. Each audio source has its own controls. **End meeting…** opens a page that asks what to save: the transcript, the summary or nothing.

Open **Actions** with <kbd>Cmd</kbd> + <kbd>K</kbd> on Mac or <kbd>Ctrl</kbd> + <kbd>K</kbd> on Windows. Search for **What to say**, **Clarify**, **Summary · 5 min**, **Presentation**, **Ask about screen** or **Lock position**. Type in English or Russian, use the arrow keys to choose, and press Enter to run or Escape to close. With an answer model connected, you can also enable the extra Hint shortcut.

## What leaves your Mac?

Speech recognition runs locally by default. Cloud transcription needs your approval for each meeting. Screen context starts off and has its own permission.

For offline answers, connect a local server such as Ollama. If you choose a remote model, it receives the relevant parts of the transcript, even when you transcribe locally. [How sharing and storage work](docs/privacy-and-permissions.md)

## Build from source

Freely 1.2.0 targets **macOS 15 or later on Apple Silicon**. Build from the project root with [Rust](rust-toolchain.toml), Xcode, Metal tools and CMake installed.

```sh
./script/build_and_run.sh --release --build-only
```

The script prints the path to `Freely.app`. Open it to set up your first meeting. If you used the Swift preview, select your sources and reconnect your services in the new app. Your preview settings stay intact.

The desktop clients use Rust and GPUI. [Windows x64 and ARM64 builds](script/windows/README.md) are available for testing.

[Contributing](CONTRIBUTING.md) · [Isolated UI tests](docs/isolated-macos-tests.md) · [Architecture](docs/architecture.md) · [Benchmarks](Benchmarks/STT/README.md) · [Apache 2.0](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md)

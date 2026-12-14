<p align="center">
  <img src="docs/assets/freely-banner.svg" width="100%" alt="Freely">
</p>

**Freely transcribes both sides of a call on your Mac.** Choose a microphone and a meeting app, then follow the live transcript without a Freely account. Connect an AI model if you want help drafting a reply or catching up on the last five minutes.

[Releases](https://github.com/4wl2d/Freely/releases) · [Privacy](docs/privacy-and-permissions.md) · [Build from source](#build-from-source) · [Documentation](docs/README.md)

## Your first meeting

1. **Pick your audio.** Select your microphone and the app carrying the call. If you choose a browser, audio from other tabs may be included.
2. **Download a speech model.** Start with Parakeet or choose multilingual Whisper. Once the download is verified, either model works offline.
3. **Start transcription.** Choose **Transcription only** or connect an answer model, then click **Start meeting**.
4. **Save what you need.** Export the transcript or a completed summary as Markdown or plain text. **End** clears the meeting from memory.

With AI answers enabled, press <kbd>Cmd</kbd> + <kbd>Enter</kbd> for a hint. Press <kbd>Cmd</kbd> + <kbd>K</kbd> to search actions, including **Clarify** and **Summary · 5 min**.

## What leaves your Mac?

Speech recognition runs locally by default. Cloud transcription needs your approval for each meeting. Screen context starts off and has its own permission.

For offline answers, connect a local server such as Ollama. If you choose a remote model, it receives the relevant parts of the transcript, even when you transcribe locally. [How sharing and storage work](docs/privacy-and-permissions.md)

## Build from source

Freely 1.0.0 targets **macOS 15 or later on Apple Silicon**. From the project root, with [Rust](rust-toolchain.toml), Xcode, Metal tools and CMake installed, run:

```sh
./script/build_and_run.sh --release --build-only
```

The script prints the path to `Freely.app`. Open it to set up your first meeting. If you used the Swift preview, select your sources and reconnect your services in the new app. Your preview settings stay intact.

The desktop clients use Rust and GPUI. [Windows x64 and ARM64 builds](script/windows/README.md) are available for testing.

[Contributing](CONTRIBUTING.md) · [Architecture](docs/architecture.md) · [Benchmarks](Benchmarks/STT/README.md) · [Apache 2.0](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md)

<p align="center">
  <img src="docs/assets/freely-banner.svg" alt="Freely meeting assistance with local transcription for macOS." width="100%">
</p>

Freely transcribes the microphone and meeting audio you select, then helps you answer questions and summarize the conversation. The Rust desktop app uses GPUI with native interfaces for audio, screen capture and keyboard shortcuts. Local transcription works without a Freely account.

## Install

Freely 1.0.0 is in candidate testing for Apple Silicon Macs with macOS 15 or later. The candidate installer is `Freely-1.0.0-macos-arm64.dmg`. The public [0.2.0 macOS preview](https://github.com/4wl2d/Freely/releases/tag/v0.2.0-preview) is still available.

Test builds and acceptance evidence are tracked in the [1.0.0 pull request](https://github.com/4wl2d/Freely/pull/12). Use the SHA-256 receipt that accompanies the installer. The 1.0.0 Desktop profile leaves the older preview's files in place. Choose your sources and reconnect the services you want to use during setup.

## Start a meeting

1. Choose your microphone and meeting application. Choose **All system audio** explicitly if you want that broader scope.
2. Download the recommended local Parakeet model or select a multilingual Whisper profile. Once the files are verified, local recognition works offline.
3. Choose **Start meeting** when you are ready to capture. **Transcription only** lets you skip a saved answer connection for this meeting. For AI help, choose **Hint** or use **Cmd+Enter** on Mac or **Ctrl+Enter** on Windows. Search Actions with **Cmd+K** or **Ctrl+K**.
4. Choose **End** to stop capture and requests. You can explicitly save a transcript or completed summary as TXT or Markdown before ending.

## Choose what you share

- **Speech stays local by default.** If you select cloud speech, setup shows the destination, region or service profile, model, and selected sources. Freely asks for separate consent before it sends meeting audio. You can revoke it during the meeting.
- **Answers use the connection you choose.** A local server supports offline answers. A remote answer provider receives the selected conversation context needed for the request, including relevant text produced by local transcription.
- **Automatic answers are optional.** Enabling them also allows background summaries. You can separately allow microphone triggers and early requests on partial speech. Each request can consume quota or incur charges.
- **Screen context starts off.** Preview a source and the destination before granting one-frame or automatic image access. **Freely Presentation** has separate controls for the window you share with participants and for adding an approved answer.
- **Meeting content is temporary by default.** End clears the retained session data in Freely. An explicitly saved export remains at the chosen location.

See the [Desktop privacy and permission details](docs/privacy-and-permissions.md).

## Development and evidence

The workspace builds a macOS app bundle and Windows x64 and ARM64 clients.
The Windows installers are for testing. Start with the [contributor guide](CONTRIBUTING.md)
or follow [one meeting through the code](docs/architecture.md).

- [Run a focused test and choose a module](CONTRIBUTING.md#find-the-right-code)
- [Build locally on Windows](script/windows/README.md)
- [Understand CI and troubleshooting](docs/ci.md)
- [Debug a session](docs/debugging.md)
- [Build, sign and verify the macOS package](docs/freely-1.0.0-release.md)
- [Verify a Windows installer](docs/freely-1.0-windows-release.md)
- [Migration parity and open acceptance checks](docs/freely-1.0.0-parity.md)
- [Run benchmarks and interpret results](Benchmarks/STT/README.md)
- [Project history and the earlier macOS preview](docs/history.md)

Model weights and corpus audio are downloaded separately. The project code is available under the [Apache License 2.0](LICENSE). Dependencies, model weights and benchmark data keep their own licenses and attribution. [Third-party notices](THIRD_PARTY_NOTICES.md)

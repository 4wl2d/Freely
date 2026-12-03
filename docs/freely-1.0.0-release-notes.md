# Freely 1.0.0

*Draft for the release candidate. Platform and provider acceptance is tracked in the pull request.*

Freely listens to the microphone and meeting app you choose, transcribes both sides and offers short answers while you keep working in your meeting window. Freely 1.0.0 supports Apple Silicon Macs with macOS 15 or later.

## Start a meeting

Choose a microphone and a meeting app, then prepare a speech model. Parakeet is the default. Multilingual Whisper is available in several sizes. The first model download needs a connection. A verified local model can transcribe offline.

Press **Start meeting** when you are ready to capture. Use **Hint** or the configurable shortcut to get help. The default is **Cmd+Enter**. Choose **End** to stop capture and optionally export the transcript or completed summary as plain text or Markdown.

## Choose where data goes

Local speech works without a Freely account. For offline answers, connect a local server such as Ollama, LM Studio or llama-server. You can connect your own OpenAI-compatible server by selecting its exact address and model. You can also choose a direct model API, authorize your ChatGPT plan, or sign in to Grok Build through Freely. Freely uses a dedicated Grok Build sign-in.

Cloud speech setup shows the destination and model before the meeting. Freely asks separately before sending meeting audio. Screen context has its own approval and preview. Use the separate **Freely Presentation** window to show a selected source to the audience, and approve any answer you want to add to it.

## Install

Use `Freely-1.0.0-macos-arm64.dmg` and its SHA-256 receipt. Freely 1.0.0 keeps its settings in a separate Desktop profile and preserves older Freely files. During first setup, select your audio sources and reconnect the services you want to use.

# Checking a connection

First choose the recipient. Load its models, select the exact one you
want and review the test request. A model in a list only proves that
discovery worked. Freely saves the answer selection after a successful
test. A paid service may charge for the test. You can always go on
without AI answers (**Not now**) and connect an answer provider later.

A list of models that is longer than a page has a field over it. Type a
part of a name to find a model. With an API key you can also type the
exact name of a model that the list leaves out. Freely tests it like any
other model before it saves the selection.

When a connection takes the place of another one, Freely deletes the
earlier key. If the system refuses, the page says so and offers **Remove
unused key**.

## Answers

| Choice | How Freely connects | 1.1.0 verification |
| --- | --- | --- |
| Ollama | Local server, no key, local model list | Real server and model in a disposable Mac |
| LM Studio | Local server, no key, compatible model list | Real headless server and model in a disposable Mac |
| llama-server | Local llama.cpp server, no key | Real server and model in a disposable Mac |
| Custom OpenAI-compatible server | Explicit base URL, with a scoped bearer key or explicit no authentication | Native UI with a scripted loopback endpoint in both modes. The keyed case includes an HTTP 401, a replacement key and guest Keychain access. |
| OpenAI | API key, Responses | Simulated provider |
| Anthropic | API key, Messages | Simulated provider |
| Google Gemini | Google API key | Simulated provider |
| xAI | API key, Responses | Simulated provider |
| DeepSeek | API key, compatible chat | Simulated provider |
| Mistral | API key, compatible chat | Simulated provider |
| Groq | API key, compatible chat | Simulated provider |
| OpenRouter | API key, compatible chat | Simulated provider |
| ChatGPT Plan | Browser sign-in, per-account grant, model list and separate plan approval | Simulated sign-in, renewal and relay. Guest Keychain round-trip with synthetic data. |
| Grok Build | Dedicated login in the installed official app, account and model selection, explicit usage approval | Simulated client and account transitions |

The [local server journey](isolated-macos-tests.md) starts with an
unavailable endpoint. It retries, checks the selected model, starts a
meeting and requests an answer from that same server. A local server
requiring a key needs **Custom server**. Only use a server you trust
with the conversation context.

The [named API adapters](../crates/freely-llm/src/desktop_api_answer.rs)
use separate credential scopes. After replacing a key, let Freely check
it, then choose a model and repeat the test. If the store is locked,
unlock it or re-enter the key. An authentication rejection requires a valid credential. A
permission rejection can mean the project or model is unavailable to
that credential. Check the spending limit for a billing refusal and
wait before retrying a rate-limited request. An interrupted request
alone says nothing about the key's validity. See the
[failure mapping](../crates/freely-llm/src/desktop_api_answer/issue.rs).

For **ChatGPT plan** on macOS, copy the entire `Freely.app` from the GitHub
disk image. Freely checks that the [helpers belong together](architecture.md#macos).
If that check fails, quit Freely and reinstall the complete app. An ad hoc
build can still trigger a macOS warning when opened.

1. Choose **ChatGPT plan** and **Continue with ChatGPT**. Sign in with an
   eligible account in the system browser and review the requested permissions.
2. Back in Freely, choose **Allow plan use**. The account's models load by
   themselves. Choose one and click **Use this model**. This sends a short
   synthetic question and uses some of the plan allowance.
3. After a successful test Freely returns to the page the connection was
   opened from, which names the model in use. Meeting answers send relevant
   context to OpenAI. **Usage limits** in the saved connection opens ChatGPT
   settings.
   The [account owner](../crates/freely-desktop/src/connections/chatgpt_plan.rs)
   handles renewal and keeps credentials out of the meeting process.

If a grant was revoked, sign in again. If Keychain access fails, unlock it and
finish any active meeting. An ad hoc build can have a different Keychain
identity after an update. Open the saved connection and choose **Ask for
Keychain access** to let macOS ask for permission to reuse the sign-in.
If the previous record remains inaccessible, choose **Sign in again** and
test its model once more.
Remove unneeded grants in ChatGPT settings.

For **Grok Build**, install the official app, use the dedicated Freely
login and repeat verification after switching accounts. Disconnecting
the Freely login should leave the default client login alone. The older
xAI subscription vault belongs to the preview. Its isolated rotation
test does not establish a live Grok Build login.

## Speech

Parakeet and Whisper run locally and need no provider account.
The [streaming check](../crates/freely-desktop/src/connections/cloud_speech/streaming.rs)
uses the configured recognizer without connecting it to meeting audio.
The [file transcription check](../crates/freely-desktop/src/connections/cloud_speech/chunked.rs)
requires approval for a synthetic WAV and any applicable billing.
Azure can also check a regional key without sending audio.

All cloud speech coverage below uses synthetic credentials and simulated
services or adapter tests. No live account, billable end-to-end request
or remote receiver was verified.

| Speech service | Credential and scope | Check |
| --- | --- | --- |
| Deepgram | Token, selected service region | Streaming |
| OpenAI Realtime | Bearer API key | Streaming |
| AssemblyAI | API key in the authorization header | Streaming |
| ElevenLabs Scribe | `xi-api-key` | Streaming |
| Mistral Voxtral | Bearer API key | Streaming |
| Amazon Transcribe | Access key ID, secret and optional session token, signed for the selected region | Streaming |
| Google Cloud Speech V2 | OAuth access token, project and regional recognizer | Streaming |
| Yandex SpeechKit V3 | Service account API key | Streaming |
| Groq Whisper | Bearer API key | Completed audio chunks |
| Custom OpenAI-compatible transcription | Full server address and an explicit key or no-key choice | Completed audio chunks |
| Azure Fast | Regional Speech resource key | Regional credential and completed audio chunks |

Check the region, project, endpoint, language and model before retrying.
Replace expired temporary tokens. A key from a different project or
endpoint must not be silently reused. After a rejected connection,
verify the intended recipient again before relying on the saved route.
Check that a newly rejected replacement cannot overwrite a working
credential or get treated as a fresh confirmation.

## Consent and evidence

An answer test, automatic answers, microphone triggers, screen context
and cloud audio each have their own approval rules. Cloud speech needs
fresh approval at the start of every meeting, including transcription
only. The approval covers the selected audio sources and recipient.
Review [privacy and capture](privacy-and-permissions.md) before testing.

The offline suite exercises request construction, responses, errors,
credential storage boundaries and recovery with fixtures. It cannot
establish current service availability or account entitlements. A live
check needs an authorized test account, a reviewed request and explicit
approval for possible charges. Use synthetic meeting content. Record
only the route, result, model and redacted failure category. Never put a
key, token, callback URL, customer transcript or raw response in a report.

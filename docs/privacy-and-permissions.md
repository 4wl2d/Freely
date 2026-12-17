# Privacy, permissions and capture coverage

## What happens when you start a meeting

Choose **Transcription only** to keep a saved answer provider disconnected for this meeting. This leaves the chosen speech route in place. Cloud transcription still requires separate approval.

Automatic answers are off by default. When you allow them, the displayed recipient can receive relevant conversation text and context for answers and background summaries. Microphone triggers require another choice. The experimental early-request option can send partial meeting questions before the speaker finishes. Cancelled requests may still be billed. Changing the answer destination, model or credential scope requires fresh approval.

On Windows, locking or disconnecting the session pauses capture. Returning to an active, unlocked session enables manual recovery. On either platform, resuming a meeting leaves individually paused sources paused when another source was running before the interruption.

Freely begins capture when you choose **Start meeting**. The microphone and application-audio selections are independent. Choose **All system audio** explicitly to widen capture. Selecting a browser for audio covers the application and may include other tabs. Losing the selected application stops that source. macOS uses its native microphone and screen or system-audio permissions. Windows uses native microphone and app-audio capture and the Windows Graphics Capture picker for eligible screen sources.

On Mac, **Hide** and `⌘\` keep meeting audio, any approved cloud transcription and in-progress answers running. The default shortcut works without Accessibility permission. Hiding the panel clears its screen-context approval. Use **Pause**, **Stop sending audio** or **End meeting** when you need capture or transmission to stop. A separately shared Presentation has its own controls. Before a broadcast, use the full-display procedure below.

If the call is audible but no words appear, expand the panel and check the selected source. In **System Settings → Privacy & Security**, check **Microphone** or **Screen & System Audio Recording** for Freely. Retry an unavailable source or pause and resume the source after granting access. A quiet input alone cannot identify a refused permission.

On macOS, system sleep, display sleep, switching away from the login session and a reported screen lock pause capture and revoke screen context and Presentation. After all reported interruptions clear, choose **Resume**. Unlocking alone never restarts capture. The lock-only signals use undocumented distributed notifications, so delivery still needs [signed-client verification](freely-1.0.0-release.md#verify-macos-capture-interruptions). If an unlock signal is missed, end the meeting and start a new one. [AppKit workspace notifications](https://developer.apple.com/documentation/appkit/nsworkspace?language=objc)

| Data | Destination and controls |
| --- | --- |
| Meeting audio | The default Parakeet engine and the optional Whisper engine decode audio on the device. A selected cloud speech route requires separate approval for each meeting. The approval names the provider, region or service profile, model and audio sources. Streaming routes send live audio. Chunked routes send completed audio fragments. Revoking cloud speech pauses the sources and stops sending new audio. |
| Answer context | Freely sends the relevant selected transcript, question and context to the configured answer model. Local answer servers can handle this on the device. For remote connections, the provider's terms govern handling of transmitted content. |
| Screen context | Each meeting starts with screen context off. Preview the selected window, display or region and the recipient before approving one frame or enabling automatic context separately. Changing the source, revoking approval or ending the meeting invalidates the previous frame. |
| Presentation | The separate **Freely Presentation** window shows an explicitly selected source. A completed answer is added only after separate approval. A lost source clears the output. When sharing the full display, use Freely's display-sharing hide control and check the recipient's view. |
| Settings and credentials | The [Desktop settings file](integration-settings.md) stores preferences and any saved profile text separately from the earlier preview. API credentials use Keychain or Windows Credential Manager. Plan credentials use protected per-account storage. Older files and explicit exports remain separate from the meeting state. |
| Retention and diagnostics | Freely keeps its meeting state in bounded session memory until End. Explicit transcript and summary exports use the chosen file path. Desktop diagnostic reports contain lifecycle state, versions, counters and error codes. Review OS crash reports and memory dumps before sharing. |

Grok Build stages the selected context, request instructions and any approved
image in a private temporary workspace for its official client. On macOS, Freely
confirms that the owned process group has exited before removing that workspace.
Launch failures before a child starts remove the staged files. Abrupt termination
or an unconfirmed teardown can leave a workspace behind. The Desktop data-removal
command clears these workspaces while Freely is stopped.

Provider checks explain what they send. A completed-chunk speech check needs approval before sending a synthetic audio sample. Choosing an answer provider does not approve cloud speech or screen context. [Migration and native acceptance checks](freely-1.0.0-parity.md)

See [connection checks](connection-checks.md) for each credential type, test request and recovery path.

## Screen privacy

Choose **Privacy off** on the compact or expanded panel to ask the operating system to exclude Freely from screenshots, screen sharing and recording. Freely stays visible and interactive on your display. Choose **Privacy on** again to restore normal capture. You can also search **Actions** for “screen privacy”. The choice applies across meetings and newly opened windows until you turn it off or quit. It starts off at the next launch.

On Mac, **Limited** or a warning triangle beside **Privacy on** means that an app may still capture the window. On Windows, **Check capture** means that a request failed or only partial protection was available.

This covers the panel, Settings, app-owned menus, popovers, guides and dialogs, and the separate **Freely Presentation** window. You can use it without starting Presentation. If you do intend to share Presentation, the same protection may hide its output. Check the recipient’s view. Turning protection off also makes other Freely windows eligible for capture.

The switch leaves audio, transcription, pending answers and screen-context approvals alone. It cannot retract frames already captured. Allow time for a change to reach other windows and the recipient. The status shows Freely’s request. Only the recipient or recording can confirm what was captured.

| Platform | What to expect |
| --- | --- |
| macOS 15 and later | **Privacy on · Limited** uses the [AppKit window sharing setting](https://developer.apple.com/documentation/appkit/nswindow/sharingtype-swift.enum/none). Apple calls it a legacy setting. Capture clients, including clients using [ScreenCaptureKit](https://developer.apple.com/documentation/screencapturekit/sccontentfilter), may still show Freely. A shield replaces the Freely menu bar title when protection is on. The system can still display the icon, a menu highlight or a permission request naming Freely. |
| Windows x64 and ARM64 | Freely requests [exclusion from capture](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowdisplayaffinity) on its own top-level windows. This needs desktop composition and a capture method that honors Windows display affinity. Windows 10 version 2004 and later support exclusion. Older versions or a fallback may leave a blank rectangle. If you see **Check capture**, verify the result and use **Retry privacy**. |

Even when a window disappears from a recording, its title may remain in a window picker. OS-owned surfaces, first frames of transient windows, remote or virtual desktops, video hardware, cameras and tools that ignore capture restrictions can behave differently. An individual window stream can go blank, stop or retain an earlier frame. **Check a recording or the actual recipient’s view** with harmless content, including after you change apps, displays or capture modes.

### Why a screenshot alone is insufficient

The built-in screen recorder showed Freely and its Actions menu with privacy on in a macOS 15.7.7 virtual machine. Both full-display and region recordings included the panel. Still screenshots and a Chrome WebRTC display share on that same machine excluded it.

In a macOS 26.6.2 virtual machine the built-in recorder excluded the panel in both recording modes. On that system a LiveKit Meet participant saw the desktop behind Freely during a display share. Sharing the Presentation window directly produced black video apart from the pointer. A separate app's shared window stayed visible throughout. These observations apply to the tested configurations. They do not establish a safe OS version or capture method.

## Before sharing a display

Choose the specific window you intend to share. For full-display sharing,
use the separate **Hide for display sharing** command in **Actions** on Mac
or **Hide…** on Windows if you need Freely removed from your own display too.
Check what the other participant can see, including the transition back to
the meeting panel. End the broadcast before unlocking and showing the panel.

On Mac, showing Freely after this lock creates a new panel. With **All system audio**, Freely may stop the source if its audio filter cannot exclude the new panel. Choose **Retry meeting audio** to resume. The screen privacy switch keeps the panel in place and leaves the audio filter alone.

Visual context for an answer has a different recipient. A one-frame approval
belongs to the reviewed pixels and verified answer connection. Turning it off,
changing the source or ending the meeting invalidates outstanding permission.
Anything the recipient has already received is subject to that recipient's
retention rules.

For installed-client checks see [macOS](freely-1.0.0-release.md#verify-macos-sharing-with-a-physical-recipient)
and [Windows](freely-1.0-windows-release.md). The earlier
[Swift preview capture matrix](archive/swift-preview/privacy-and-permissions.md)
records the applications and versions tested with that build.

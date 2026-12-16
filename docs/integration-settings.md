# Desktop settings and connections

Start in [DesktopSettings](../crates/freely-storage/src/desktop_settings.rs).
Its defaults turn off automatic answers and system audio. The nested
`AppPreferences` type also serves the older preview, whose defaults differ.
Create a new Desktop profile through `DesktopSettings::default()`.

## What belongs where

| Data | Owner |
| --- | --- |
| Desktop preferences, chosen models, profiles, shortcuts and connection metadata | [DesktopSettingsStore](../crates/freely-storage/src/desktop_settings/store.rs) |
| API keys and region or endpoint scopes | [Native credential stores](../crates/freely-llm/src/credentials) and [cloud speech credentials](../crates/freely-desktop/src/connections/cloud_speech/credentials.rs) |
| Plan registration and grants | [Account metadata](../crates/freely-storage/src/chatgpt_plan.rs), [Plan vault](../crates/freely-llm/src/chatgpt_plan_vault.rs) and [the desktop account owner](../crates/freely-desktop/src/connections/chatgpt_plan.rs) |
| Unsaved profile text and delete confirmation | [Profile editor](../crates/freely-desktop/src/ui/profiles.rs) |
| Session notes, audio, transcript and current screen permission | The active meeting. An export is a separate user-selected file. |

Desktop stores `settings.json` under
`~/Library/Application Support/Freely/Desktop/` on macOS and
`%LOCALAPPDATA%\Freely\Desktop\` on Windows. Each platform keeps downloaded
models separate from the app binary. Windows saves compact and expanded panel
coordinates in separate files so moving the panel keeps the meeting's settings
revision intact.
The earlier macOS preview's `Freely/preferences.json` and its credential
namespace stay separate.

## Add or edit a setting

1. Define its default, persisted shape, validation and load behavior in
   `freely-storage`. Preserve existing IDs, field names and optional-field
   defaults. Test an older document, malformed input and a future version.
   Start with [the storage tests](../crates/freely-storage/tests/desktop_settings_tests).
2. Add shared editing rules in [ui](../crates/freely-desktop/src/ui).
   The screen that renders a choice owns a draft and a revision. A button or
   delayed callback must still refer to that revision at commit time.
3. Expose it through [Mac Settings](../crates/freely-desktop/src/bin/freely_mac_panel/view/settings_pages.rs)
   and [Windows Settings](../crates/freely-desktop/src/windows_app/view/settings.rs).
   Include labels for both languages, keyboard behavior and native accessibility.
4. Acquire the writer, read the current document and compare the relevant
   fields before merging the edit. Preserve unrelated changes. Release the
   writer before starting asynchronous work. The [store example](../crates/freely-storage/src/desktop_settings/store.rs)
   demonstrates the order. Use `read_with_revision` when a later action needs
   to validate the exact saved bytes.
5. Check how the setting reaches a meeting. `for_meeting(true)` produces a
   disposable transcription-only snapshot, clearing answer routes, approval
   and profile context. It keeps the speech choice. Never save this projection
   back over the user's profile.

## Change an answer connection

Use the [route selectors](../crates/freely-storage/src/desktop_settings/routes.rs).
Desktop v1 stores one optional field per route. A successful selection replaces
its peers. Clearing a particular route must leave a different active selection
intact. The approval identity includes the recipient, account or credential
scope and exact model. Preserve its encoded field order.

A verification request can finish after another Settings window commits.
Compare the reviewed route again under the writer lock. Confirm the saved
selection before retiring a replaced key. A failed directory sync can follow
a successful rename. Read the committed state before deciding which credential
is safe to remove. [Custom answer setup](../crates/freely-desktop/src/connections/custom_answer.rs)
shows this sequence.

## Change a speech connection

Both panels use [SpeechDisclosure](../crates/freely-desktop/src/connections/cloud_speech/disclosure.rs)
to show the effective language and destination before opening a vault or
transmitting audio. A provider can use a locale, a language code or its own
default. A file upload also has a chunk duration and billing terms. Verify the
displayed destination against the [configured recognizer](../crates/freely-desktop/src/connections/cloud_speech.rs)
using a fixture key.

The credential scope can depend on a project, region or endpoint. A model
change alone need not create a different key. [The per-meeting grant](../crates/freely-app/src/session/cloud_speech.rs)
binds the reviewed sources and recipient to one start request. A previously
rendered button must never approve a later request.

## Position the panel

On macOS, drag the top grip, title, status or empty part of the header.
During first setup, a locked panel offers **Unlock position** beside **Hide**
on every step. The lock stays in effect until you choose to unlock it.
On Windows, drag the title bar. The panel snaps to the usable edges, either centerline and
a row above center. Keep dragging to release a guide, or hold **Option**
on macOS or **Alt** on Windows while dragging for precise placement.
After setup, open Actions with **Command+K** or **Ctrl+K** and choose **Lock position**
or **Unlock position**. The compact and expanded panels remember their
positions independently across Hide, restore and relaunch.

The [shared guides](../crates/freely-desktop/src/panel_snap.rs) use the space
left after subtracting the panel size from the work area. The upper guide is
one quarter of the way down that space. The [Mac panel](../crates/freely-desktop/src/bin/freely_mac_panel/placement/drag.rs)
tracks the initial grab point and the [Windows panel](../crates/freely-desktop/src/windows_app/compact_position.rs)
adjusts the native move rectangle. Both constrain the final frame to the
available work area when the user releases it.

## Shortcuts

On macOS the resident host registers `⌘\` (Command–backslash) with
[Carbon](../crates/freely-mac-host/src/bin/freely_mac_host/host/quartz/carbon.rs)
on its main thread. This uses the physical backslash key (42) and Command (1).
It works without Accessibility permission, even with another app in front.
A held key toggles once. The optional Quartz shortcuts still need their
own permission. Full-display sharing suspends the toggle until an explicit Show.

Freely 1.1.0 replaces the saved Control–Option–Space default on first launch.
It keeps custom assignments, unbound actions and a previous opt-out.
If another Freely action already uses the new default, that action keeps
its binding and the menu reports a conflict. If another app owns the shortcut,
Freely retries every ten seconds. Both the idle and meeting menus show
the current binding and availability. You can always use **Show Freely**
or **Hide Freely** during ordinary use.

The [saved shortcut types](../crates/freely-storage/src/shortcuts.rs) represent
physical keys and modifier masks. Registration lives in the
[macOS host](../crates/freely-mac-host/src/bin/freely_mac_host/host/quartz.rs)
and [Windows hotkey owner](../crates/freely-desktop/src/windows_app/hotkey.rs).
The Hint defaults are Command+Enter and Ctrl+Enter respectively. Keep a panel
action available when registration fails. Check held keys, a non-English
keyboard layout and marked text in the native editor.

See [privacy and permissions](privacy-and-permissions.md) for the user's
choices and [the Swift preview record](archive/swift-preview/integration-settings.md)
for historical compatibility.

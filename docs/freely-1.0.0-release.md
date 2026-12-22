# Build and verify Freely 1.0.0 for macOS

Freely 1.0.0 targets Apple Silicon with macOS 15 or later. Use the same clean Git tree to build and accept `Freely-1.0.0-macos-arm64.dmg`. Archive the Git revision and tree, the Rust toolchain, the installer SHA-256 receipt, native payload inventory, Cargo SBOM, and acceptance results.

## Prepare the trusted signing host

Record the publisher name and signing identity verified by Apple. Apple enrolls sole proprietors as individuals under their personal legal name. The signing host needs a Developer ID Application identity and a notarization keychain profile for the approved Apple team. Verify the installed package from a separate QA profile. [Apple enrollment](https://developer.apple.com/programs/enroll/) · [Apple Developer ID](https://developer.apple.com/help/account/certificates/create-developer-id-certificates)

Keep credential-bearing signing runners attached only to a private release control repository. Its workflow dispatch selects the Freely candidate by the reviewed full Git revision and source tree. Use the read-only preflight first. Run the signing mode after the native tools and signing identities are ready. The workflow builds and archives the candidate. Release publication remains an independent step after acceptance.

Configure the notarization profile through the signing host's keychain. With app-specific password authentication, `notarytool store-credentials` can prompt for the password instead of receiving it on the command line. Set `FREELY_SIGN_IDENTITY` and `FREELY_NOTARY_PROFILE` in the signing session. [Apple notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)

## Build the signed candidate

Run the following from the approved clean checkout with the pinned native Rust toolchain, Xcode, CMake, Python 3.11 or newer, Developer ID Application and the notarization profile configured. The entry point checks the reviewed Git revision and tree before calling the package builder. The builder builds the CPU Whisper engine, signs the helpers and app, notarizes and staples the disk image, verifies the mounted app and checks Gatekeeper. The entry point generates provenance and an SBOM for the stapled DMG before moving the complete candidate into a new output directory outside the checkout or under an ignored directory such as `dist/`.

~~~sh
kb run project-script -- script-script-build-signed-macos-release \
  --revision "$FREELY_ACCEPTED_GIT_REVISION" --tree "$FREELY_ACCEPTED_GIT_TREE" --preflight
kb run project-script -- script-script-build-signed-macos-release \
  --revision "$FREELY_ACCEPTED_GIT_REVISION" --tree "$FREELY_ACCEPTED_GIT_TREE" \
  --output-dir /absolute/path/to/new-macos-candidate
~~~

Retain the signed build log in the trusted release record. Its `Signed candidate SHA-256` line pairs the final stapled DMG digest with the digest of the original Apple response. Use both values for the [signed macOS acceptance run](benchmarks.md#macos-hidden-idle). The provenance binds the Cargo build graph and toolchain to the installer and native payload inventory. Use a new output directory for a different candidate.

## Accept and publish the same bytes

Check clean installation and upgrade on Apple Silicon with macOS 15. Attach the resulting runtime, permissions, provider, accessibility, presentation, timing and memory evidence to the PR candidate identified by SHA-256. The ad hoc CI packages support build and smoke testing.

For the macOS upgrade test, use the public 0.2.0 preview ARM64 ZIP in a disposable login profile. The ZIP SHA-256 is `83bba6116c69dbf585ae166640347fbb95ecd6d85cdbf2aea6eb0d24478e1772`. Check that digest and verify the preview's embedded ad hoc signature with `codesign --verify --deep --strict`. Record hashes for the profile's existing settings and a saved transcript. Exit the preview, replace `Freely.app` at the same path with the signed 1.0.0 candidate, and launch it. Confirm that the candidate uses its own Desktop settings and that the recorded files keep their original hashes. [Freely 0.2.0 preview](https://github.com/4wl2d/Freely/releases/tag/v0.2.0-preview)

Compare the merged Git tree with the accepted tree. When they differ, rebuild and repeat the affected acceptance before the release. Review the [draft release notes](freely-1.0.0-release-notes.md) against the accepted candidate. After merge, create `v1.0.0` and publish the accepted DMG with its SHA-256 receipt, component inventory, SBOM and release notes.

## Audit the macOS release archive offline

Gather the canonical DMG, its SHA-256 receipt, native inventory, SPDX document, provenance and Apple notarization response in one directory. Use the separately retained macOS hidden-idle report that verified the final DMG, Apple response digest and Developer ID team. Supply the accepted Git tree and expected team from the trusted release record.

~~~sh
kb run --offline project-script -- script-script-verify-release-set \
  --macos-only \
  --directory dist \
  --tree "$FREELY_ACCEPTED_GIT_TREE" \
  --macos-team "$FREELY_MACOS_RELEASE_TEAM" \
  --macos-receipt /absolute/path/to/macos-hidden-idle.json \
  --output /absolute/path/to/new-macos-release-audit.json
~~~

The audit compares archived bytes with the independently retained acceptance records. Use the platform commands to establish signature and timestamp trust. In the macOS report, `candidate_verified` records the native candidate check and `passed` records the memory result separately.

## Verify text size on macOS

In meeting preparation, open **Settings → General** and choose a **Text size** from 100% through 200%. Freely saves this choice to its Desktop profile. The control applies to the GPUI panel and its AppKit input fields. Apple exposes a preferred reading size in Accessibility settings for the desktop, sidebars and listed apps. The public AppKit interface provides styled fonts and display accessibility notifications. Freely uses its own saved percentage. [Apple Mac Help](https://support.apple.com/guide/mac-help/mchld786f2cd/mac) · [AppKit display options](https://developer.apple.com/documentation/appkit/nsworkspace/accessibilitydisplayoptionsdidchangenotification)

On a fresh hosted runner with an existing Screen Recording grant, the mounted Desktop diagnostic loads synthetic 100% and 200% profiles and then relaunches with the same 200% settings. It uses window-only screenshots and measures the visible **Welcome to Freely** title through Vision. A separate 100% Russian launch requires the visible **Добро пожаловать в Freely** title. The `freely-hosted-desktop-text-size` artifact records the English scale samples and Russian Welcome image separately, with settings and executable hashes and pixel heights. The keyboard, VoiceOver, settings save and AppKit field checks below need interactive acceptance.

On `d66719c` the macOS 26 runner measured 24.57 px at 100% and 43.71 px at 200% for the English welcome heading. The 200% frame matched byte for byte after relaunch. A separate native launch captured the Russian welcome. The installer and PNG hashes were verified against the package inventory and the native receipt. [Measurement and package binding](../Benchmarks/results/macos26-welcome-text-size-d66719c.json) · [200% welcome](assets/qa/macos-welcome-d66719c-200-macos26.png) · [Russian welcome](assets/qa/macos-welcome-d66719c-ru-macos26.png)

On `9da8336` the macOS 15 runner measured the same 24.57 px and 43.71 px heading heights, with a byte-identical 200% frame after relaunch and a separate Russian welcome. All four PNG hashes and the mounted DMG inventory were verified independently. [macOS 15 measurement and package binding](../Benchmarks/results/macos15-welcome-text-size-9da8336.json) · [Native frames](https://github.com/4wl2d/Freely/actions/runs/46989399760/artifacts/15664794872)

On `cd5e9d8`, macOS 15 and 26 measured 24.57 px at 100% and 43.80 px at 200%. Both 200% windows were byte-identical after relaunch, and both runs captured the Russian welcome. The captures matched the executable hashes in their respective mounted DMG inventories. [macOS 15 receipt](https://github.com/4wl2d/Freely/actions/runs/47051438018/artifacts/15694001847) · [macOS 26 receipt](https://github.com/4wl2d/Freely/actions/runs/47051438018/artifacts/15694067692)

On macOS 15 and the current macOS candidate, use the keyboard and VoiceOver to change to 200%. Verify the selected size after Hide and a full relaunch. In EN and RU, scroll through setup, capture controls, answer and transcript, and check native field alignment, sustained typing and retained selection. Verify the draft at the same scroll position after reopening. At 520 × 360, tab through the four native Google Cloud Speech fields as their GPUI rows scroll. Check clipping and marked-text input. Repeat after resizing.

In a fresh QA profile, use VoiceOver to read the local model status and invoke download in preparation. Cancel while progress is reported and resume from **Settings → Sound and transcription**. Confirm the status and available action change together. On the isolated QA copy, exercise the repair action after the model check reports a failure. Repeat in English and Russian.

## Verify the macOS compact panel

With an answer connection saved, select **Transcription only**. Cancel any speech consent sheet and confirm that the opt-out remains selected. On Start, verify no provider login, answer controls or image input appear. After End, confirm the saved connection is available. In a separate answer-enabled meeting, test **Cmd+K**, Freeze, a replacement response, Unfreeze, Copy and Detailed. Changing the image recipient or source must invalidate earlier approvals.

Start a meeting and verify the timer, both source states and the transition to **Listening** after audio readiness. Drag the empty top strip to a second display, expand for a hint and collapse again. Check the saved compact origin after Hide → Show and a full relaunch in the same Desktop profile. Disconnect the active display and confirm that the panel returns to a visible work area, that the other app keeps focus, and that neither audio source restarts. Check **End** and its export options from the compact panel. Repeat controls with VoiceOver and at 200% text size. Record a separate full-display sharing check before treating the restored panel as accepted.

## Verify macOS capture interruptions

Use an installed signed candidate in a disposable macOS login. In separate trials, start a meeting with approved test audio and screen context or Presentation active, then put the Mac to sleep, put only the displays to sleep, or switch away from the QA login. Confirm capture pauses and active visual approvals are revoked. After waking or switching back, confirm capture stays paused until **Resume**.

Repeat with one audio source manually paused before the interruption. Confirm **Resume** restarts only the source that was running. Also test screen lock with the displays kept awake and record its outcome separately. [Capture and privacy behavior](privacy-and-permissions.md)

## Verify macOS graphical display-sharing recovery

In the disposable QA profile, open **Settings → Privacy** and test both recovery keys before choosing full-display Hide. Verify that the panel, Settings, save sheets and status item are absent before the sharing lock reports ready. While the lock is active, invoke Show and restart the host. The receiving machine should continue to see no Freely UI. Stop sharing in the meeting client and have the recipient confirm that the broadcast ended. Press `⌃⌥⌘U` and check that the window is still hidden. Press `⌃⌥⌘O` separately to reopen it.

Repeat after revoking Accessibility before Hide, which must prevent accepting a stale shortcut test. In another run revoke the permission while the lock is active. Verify the lock remains active, regrant the same host permission in macOS settings, and stop the broadcast before using the two recovery keys. Retain the receiving-machine evidence alongside the local result. [Apple Accessibility settings](https://support.apple.com/en-ie/guide/mac-help/mh43185/27/mac/27)

## Verify macOS sharing with a physical recipient

Use the installed signed and notarized candidate in a disposable QA login. Record the accepted Git tree, installer SHA-256 and Developer ID team. For each of Meet in Chrome, Zoom and Teams, have a second participant join the same call from a separate device using approved test accounts. Both participants agree to the test and the recipient recording. Use the normal macOS and meeting client permission prompts. Record both machines' OS and client versions and the sender's selected display and scale.

Prepare a window outside Freely with a unique synthetic source phrase. Use a distinct phrase in the Freely question draft and a third phrase in a completed test answer. Use an authorized answer connection and keep screen context off. Keep the entire selected display free of personal content for the deliberately visible before-Hide control.

1. In a Freely meeting, expand the panel, open **Presentation**, select the source window and choose **Start Presentation**. In the meeting client, share only **Freely Presentation**. Choose **Back** on the Presentation page. Have the recipient confirm that the source is readable while the sender shows the draft, unapproved answer and Privacy settings locally. Close Privacy without hiding Freely. Choose **Show this answer** under the answer and verify that the approved answer joins the source. Choose **Remove answer** and verify that the answer disappears. Approve it again, close the selected source window, and verify the neutral output with neither phrase. The recipient should see no draft or Settings content throughout.
2. In meeting preparation, open **Settings → Privacy** and test both recovery keys. Start a full-display share of the synthetic QA display while the Settings window is visible so the recipient can record the source phrase and Settings before Hide. Choose **Hide Freely for full-display sharing**. Use `/Applications/Freely.app/Contents/MacOS/Freely --status` to check that `display_share.active` and `display_share.ready` are true, `visible` is false, and `panel_pid` is null. The recipient should still see the source phrase with the private UI absent.
3. While that full-display share remains active, try Show, then run the installed launcher with `--quit` and reopen Freely from Applications after the host exits. Record `host_pid` before and after restart and check that the lock returns to ready and the panel stays absent in the recipient recording. Stop the full-display share and confirm on the receiving device before using the separate Unlock and Show keys. For normal sharing, wait for Hide readiness before starting the broadcast.
4. Repeat the full-display share with an active Freely session and the synthetic draft visible. Expand the meeting panel and choose **Hide Freely for full-display sharing…** to open Privacy. Test the recovery keys there and choose **Hide Freely for full-display sharing**. Compare `--status` before and after Hide and check the same ready and hidden conditions and unchanged `session_pid`. Use identifiable speech from each configured test source on either side of Hide and verify both in the session transcript after stopping the broadcast and reopening Freely.

Keep each continuous recipient recording, its SHA-256, the action times on that recording's timeline and the sender's matching status snapshots in the private acceptance record. Check selected frames with the [offline recipient marker review](benchmarks.md#review-markers-in-recipient-frames) and record the result of watching the full frames through all transitions. Report window sharing and full-display sharing separately for each client. Record an unavailable account, permission, unreadable positive control or missing recording as blocked or inconclusive as appropriate.

## Remove Desktop data before uninstalling

To clear the Freely Desktop profile, exit Freely and run the installed executable with `--clear-desktop-data` as the user who owns the profile. This action removes Desktop settings, managed models and stored connections. Save new meeting exports in regular folders outside the managed model and temporary workspaces so they survive model replacement.

On macOS, use the executable inside the installed app bundle.

```sh
/Applications/Freely.app/Contents/MacOS/Freely --clear-desktop-data
```

On Windows, wait for the GUI-subsystem process and check its exit code.

```powershell
$freely = Join-Path $env:ProgramFiles 'Freely\freely-desktop.exe'
$result = Start-Process -FilePath $freely -ArgumentList '--clear-desktop-data' -Wait -PassThru
$result.ExitCode
```

After a successful exit, uninstall the app and verify that a clean reinstall opens first-run setup. Verify a normal uninstall separately in a disposable profile to exercise settings retention during upgrade and reinstall.

## Restore a previous signed version

Verify the previous installer's archived SHA-256 and signature before reinstalling. Exit Freely and retain its application data. On macOS, replace the app from the previous signed DMG and check the installed copy with Gatekeeper. On Windows, use the previous signed MSI on the matching architecture. If Windows Installer blocks the downgrade, uninstall the current application before installing the older package. Inspect the startup result and preserved data before resuming capture.

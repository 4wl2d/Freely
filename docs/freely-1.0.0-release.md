# Build and verify Freely 1.0.0 packages

Use the same clean Git tree to build and accept the three installers. Archive the Git revision and tree, the Rust toolchain, the installer SHA-256 receipts, native payload inventories, Cargo SBOMs, and the acceptance results.

## Build signed candidates

- For macOS ARM64, run `script/package.sh --notarize --output-dir dist` from the approved checkout with Xcode, CMake, a Developer ID Application identity, and the notarization keychain profile configured. The script builds the CPU Whisper engine with Xcode's libclang, signs the helpers and app, submits the disk image, staples it, verifies the mounted app and stable identifiers, and checks Gatekeeper.
- For native Windows x64 and ARM64, build `freely-desktop` in Release with the pinned Windows SDK and run the [Windows package and signature procedure](freely-1.0-windows-release.md) on each architecture.

| Platform | Installer |
| --- | --- |
| macOS ARM64 | `Freely-1.0.0-macos-arm64.dmg` |
| Windows x64 | `Freely-1.0.0-windows-x64.msi` |
| Windows ARM64 | `Freely-1.0.0-windows-arm64.msi` |

Run `python3 script/release_sbom.py --target aarch64-apple-darwin` on macOS or `python script/release_sbom.py --target <windows-target>` in PowerShell. Use `x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc` for the corresponding installer. This step records the Cargo runtime and build graph and binds it to the installer receipt and native component inventory. Run it in the checkout that built the package.

## Accept and publish the same bytes

Check clean installation and upgrade on the minimum supported client OS for every architecture. Attach the resulting runtime, permissions, provider, accessibility, presentation, timing and memory evidence to the PR candidate identified by SHA-256. A hosted Windows Server x64 smoke complements the Windows 11 x64 client run. The unsigned CI packages support build and smoke testing.

For the macOS upgrade test, use the public 0.2.0 preview ARM64 ZIP in a disposable login profile. Verify the published ZIP digest and the app's embedded signature. Record hashes for the profile's existing settings and a saved transcript. Exit the preview, replace `Freely.app` at the same path with the signed 1.0.0 candidate, and launch it. Confirm that the candidate uses its own Desktop settings and that the recorded files keep their original hashes. [Freely 0.2.0 preview](https://github.com/4wl2d/Freely/releases/tag/v0.2.0-preview)

Compare the merged Git tree with the accepted tree. When they differ, rebuild and repeat the affected acceptance before the release. Review the [draft release notes](freely-1.0.0-release-notes.md) against the accepted candidate. Create `v1.0.0` and publish the accepted packages with their receipts, component inventories, SBOMs and release notes after merge.

## Audit the archived release set offline

Gather the three canonical 1.0.0 installers and their hash receipts, native inventories, SPDX documents and provenance in one directory. Include the macOS notary result. Use the macOS hidden-idle report that verified the final DMG and Developer ID team, plus the [standard client launch reports](freely-1.0-windows-release.md#launch-from-a-standard-windows-client-account) on Windows x64 and ARM64. Supply the accepted Git tree and expected signing identities from the trusted release record.

~~~sh
kb run --offline project-script -- script-script-verify-release-set \
  --directory dist \
  --tree "$FREELY_ACCEPTED_GIT_TREE" \
  --macos-team "$FREELY_MACOS_RELEASE_TEAM" \
  --macos-receipt /absolute/path/to/macos-hidden-idle.json \
  --windows-x64-signer "$FREELY_WINDOWS_X64_RELEASE_SIGNER" \
  --windows-x64-receipt /absolute/path/to/windows-x64-standard-launch.json \
  --windows-arm64-signer "$FREELY_WINDOWS_ARM64_RELEASE_SIGNER" \
  --windows-arm64-receipt /absolute/path/to/windows-arm64-standard-launch.json \
  --output /absolute/path/to/new-release-set-audit.json
~~~

The audit checks the archived bytes and ties them to the recorded native checks. Use the platform commands to establish signature and timestamp trust. In the macOS report, `candidate_verified` records the native candidate check and `passed` records the memory result separately.

## Verify text size on macOS

In meeting preparation, open **Appearance and shortcuts** and choose a **Text size** from 100% through 200%. Freely saves this choice to its Desktop profile. The control applies to the GPUI panel and its AppKit input fields. Apple exposes a preferred reading size in Accessibility settings for the desktop, sidebars and listed apps. The public AppKit interface provides styled fonts and display accessibility notifications. Freely uses its own saved percentage. [Apple Mac Help](https://support.apple.com/guide/mac-help/mchld786f2cd/mac) · [AppKit display options](https://developer.apple.com/documentation/appkit/nsworkspace/accessibilitydisplayoptionsdidchangenotification)

On macOS 15 and the current macOS candidate, use the keyboard and VoiceOver to change to 200%. Verify the selected size after Hide and a full relaunch. In EN and RU, scroll through setup, capture controls, answer and transcript, and check native field alignment, sustained typing and retained selection. Verify the draft at the same scroll position after reopening. The 520 × 360 minimum window still needs a larger frame for the longest provider forms at 200%, including Google Cloud Speech's four pinned AppKit rows. Record minimum-window and resized-window results separately.

## Verify the macOS compact panel

Start a meeting and verify the timer, both source states and the transition to **Listening** after audio readiness. Drag the empty top strip to a second display, expand for a hint and collapse again. Check the saved compact origin after Hide → Show and a full relaunch in the same Desktop profile. Disconnect the active display and confirm that the panel returns to a visible work area, that the other app keeps focus, and that neither audio source restarts. Check **End** and its export options from the compact panel. Repeat controls with VoiceOver and at 200% text size. Record a separate full-display sharing check before treating the restored panel as accepted.

## Verify macOS graphical display-sharing recovery

In the disposable QA profile, open **Settings → Privacy** and test both recovery keys before choosing full-display Hide. Verify that the panel, Settings, save sheets and status item are absent before the sharing lock reports ready. While the lock is active, invoke Show and restart the host. The receiving machine should continue to see no Freely UI. Press `⌃⌥⌘U` after readiness and check that the window is still hidden. Press `⌃⌥⌘O` separately to reopen it.

Repeat after revoking Accessibility before Hide, which must prevent accepting a stale shortcut test. In another run revoke the permission while the lock is active. Verify the lock remains active, regrant the same host permission in macOS settings, and then use the two recovery keys in order. Retain the receiving-machine evidence alongside the local result. [Apple Accessibility settings](https://support.apple.com/en-ie/guide/mac-help/mh43185/27/mac/27)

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

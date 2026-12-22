# Continuous integration

[The Rust desktop workflow](../.github/workflows/rust.yml) runs for every
pull request and push to `main`. **Rust desktop required** is the single check
to require in GitHub. It runs after the `verify` matrix even on failure and
accepts only `needs.verify.result == success`. The four jobs use
`fail-fast: false` so one failing host does not suppress the others.

## What a pull request runs

All four hosts use [Rust 1.100.0](../rust-toolchain.toml) and the locked graph.
They check formatting, Clippy with warnings denied, workspace tests, release
builds, package contents and the software bill of materials. The tested
features are `freely-desktop/whisper-local` and `freely-mac-host/desktop-release`.
The latter switches the Mac helpers to the Desktop identity.

| Host | Additional checks |
| --- | --- |
| Apple Silicon macOS 15 | Type-check native QA tools, run package and benchmark fixtures and the tests of the optional speech measurements. |
| Apple Silicon macOS 26 | Type-check the same tools, build the locked Swift speech comparison package, then lint and test the Rust Preview, host and native Mac code without Whisper. The hosted runner also captures a synthetic meeting in the Preview, from listening to a failed answer. |
| Both Macs | Check marked text and Return in an AppKit editor. Exercise synthetic Keychain items for the Plan, subscription and API key stores on hosted runners. Build all four product binaries, verify an ad hoc DMG and launch from the mounted image. |
| Windows Server 2025 x64 and Windows 11 ARM64 | Check candidate identity, generated Whisper bindings, GPUI shader bytes and the app-local runtime. Hosted jobs exercise synthetic credentials and unsigned MSI upgrade and launch, then walk and capture the synthetic product surfaces. ARM64 also compiles the Text size probe without changing system settings. |

Use [the contributor commands](../CONTRIBUTING.md) for local checks. The
[Windows build helper](../script/windows/BuildTools.psm1) selects the compiler
and interprets Cargo events for both CI and release packaging.
[CI utilities](../script/ci) contain the mounted Mac smoke test, fixture
archiving and manual Windows artifact selection. Run the offline Python
tests from the root with `python3 -m unittest discover -s script -p 'test_*.py'`.

## Required status configuration

The [Protected branches ruleset](https://github.com/4wl2d/Freely/rules/22571376)
requires **Rust desktop required** from **GitHub Actions** on the default
branch and `release/**/*`. Pull requests must be up to date with the base
branch. Keep the aggregate job name stable when changing the platform matrix.

The [former workflow](https://github.com/4wl2d/Freely/blob/4f79b8f/.github/workflows/ci.yml)
tested the root Swift app and `Packages/FreelyCore`. Both manifests and
`script/ci_tests.py` were removed. The retired **Swift · debug** and
**Swift · release** jobs no longer report statuses. The remaining Swift sources are
[speech comparisons](../Benchmarks/STT/Package.swift), a [capture fixture](../Tests/Fixtures/CaptureFixture.swift),
[an AppKit probe](../Benchmarks/MacPreview/DesktopProbe.swift) and macOS
utilities under `script/`. Their checks run within the Mac jobs. Keep the
Swift Dependabot entry scoped to `/Benchmarks/STT`. CodeQL's Swift analysis is
a separate check.

To diagnose an expected check, compare actual reports with GitHub's effective
rules for the **base** branch. The classic protection endpoint can return 404
for a branch protected by a ruleset. These requests are read-only.

```sh
gh pr view 12 --json baseRefName,headRefOid,statusCheckRollup \
  --jq '{base: .baseRefName, sha: .headRefOid, checks: [.statusCheckRollup[] | {name, conclusion}]}'
gh api repos/4wl2d/Freely/rules/branches/main \
  --jq '.[] | select(.type == "required_status_checks") | {ruleset_id, parameters}'
```

[GitHub's ruleset reference](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets#require-status-checks-to-pass-before-merging)
describes how to restrict reports to the expected app.

## Read a run correctly

- The synthetic captures are required on both systems: a missing control, a
  changed sentence or a scene that never appears fails the job. Only the
  uploads of their images are optional. On Windows, check the separate
  release fixture build first. Capture runs only if Cargo identified exactly
  one test executable for the desktop binary. On the Mac the scenes need a
  pinned speech model, so an outage of its host can also fail the step.
- The Mac text-size measurement needs the runner's Screen Recording grant.
  Without it the step leaves a notice and goes on.
- Manual dispatch can run Windows application loopback, text size discovery,
  installed text sizing, ONNX replay or the isolated LM Studio adapter. Pick
  one diagnostic at a time. A manual run reports as **Rust desktop manual
  run** and never satisfies the branch rules. For installed Windows checks supply the successful
  PR run ID and the independently verified package provenance digests for the
  requested architectures.
- A green build leaves live audio, external accounts, physical input, speech
  accuracy, recipient-side sharing and trusted installation to separate checks.
  See the [acceptance ledger](freely-1.0.0-parity.md) and the [macOS](freely-1.0.0-release.md)
  and [Windows](freely-1.0-windows-release.md) release procedures.

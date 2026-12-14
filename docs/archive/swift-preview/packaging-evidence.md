# Packaging the Freely 0.2.0 Swift preview

> Historical Swift preview. For the Rust desktop app, see [the contributor guide](../../../CONTRIBUTING.md). [Archive index](README.md)

These instructions refer to revision `5e324d2`. Current packaging uses [Rust Desktop](../../../CONTRIBUTING.md).

`script/package.sh --legacy-swift` builds the preview Release executable and stages `dist/Freely.app` with bundle identifier `local.freely.app`, version `0.2.0`, and build `2`. It checks the code signature, archives the bundle as `Freely-0.2.0-macOS-arm64.zip`, and writes a SHA-256 sidecar. Resources, the model manifest, icon and license notices are included. Speech weights are downloaded separately; Grok Build is an external prerequisite for subscription mode. [Freely 1.0.0 packaging](../../freely-1.0.0-release.md)

The first-meeting check and final artifact verification are recorded in [first-meeting-ux.md](first-meeting-ux.md). The [current release](https://github.com/4wl2d/Freely/releases/tag/v0.2.0-preview) is a preview.

## Signing

The original preview artifact is ad hoc signed with hardened runtime. `FREELY_SIGN_IDENTITY` and `FREELY_NOTARY_PROFILE` enable the legacy Developer ID and notarization workflow when valid credentials are supplied. The explicit `--legacy-swift --debug` launch mode adds the debugger entitlement `get-task-allow` to the Swift debug bundle.

macOS may require explicit first-launch approval and capture permissions. An ad hoc development rebuild can require granting permissions again; tested permissions apply to the tested artifact. No global Gatekeeper or TCC settings are disabled by the scripts.

## Historical provenance

The [original packaging ledger](../packaging-evidence-2026-09-07.md) retains the prior artifact names, identities, hashes, failures and inspection commands. Those files belong to the immutable v0.1.0-preview release and are kept for reproducibility.

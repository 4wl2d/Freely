# Freely development state

Use the [Rust architecture](architecture.md), [build commands](../CONTRIBUTING.md), [parity and acceptance ledger](freely-1.0.0-parity.md) and [benchmarks](benchmarks.md) for current work. Release packaging and physical acceptance are tracked separately for [macOS](freely-1.0.0-release.md) and [Windows](freely-1.0-windows-release.md).

## Archived Swift preview state

Current product identity: Freely, executable/Swift target `Freely`, domain package `FreelyCore`, bundle `local.freely.app`, repository [4wl2d/Freely](https://github.com/4wl2d/Freely).

The normal Grok subscription connection uses the installed official Grok Build client with isolated temporary request state and disabled tools. It does not need Freely OAuth registration. A separately registered native OAuth path and optional API key remain available. See [connection contract](oauth-evidence.md).

The [first-meeting UX record](first-meeting-ux.md) is the current evidence for setup, account access and capture. The [verification index](verification.md) links both current and preserved pre-rebrand measurements. Do not infer a broad receiver/device matrix, trusted distribution, or a new long-soak result from a narrow smoke test.

Use the [debugging guide](debugging.md) and the app's Debug console for classified events and state. Credentials and raw meeting content must not enter diagnostics. Source, model and request shutdown must retain bounded ownership and await cancellation.

Original implementation context is archived in [the 2026-09-07 state record](archive/agent-state-2026-09-07.md). Its registration/capture blockers describe that original snapshot, not the current connection implementation.

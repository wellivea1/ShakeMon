# Your first run

[Guides](README.md) · [Console tour →](console.md)

The quickest way to explore ShakeMon is the local authored demo. It lets you
inspect changing products and replay controls before preparing a dataset.

## Before you start

- Use a working Rust installation with the native build and linker tools for
  your platform. The repository selects **Rust 1.97.0**, Rust 2024, Clippy and
  rustfmt through [rust-toolchain.toml](../rust-toolchain.toml).
- Run the console in a desktop graphics session. Its wgpu backends cover
  Windows, Linux and macOS; a configured backend is not a claim that every
  device or platform is qualified.
- Run the commands below from the repository root. The first build may download
  Rust components and dependencies and take longer than later launches.

ShakeMon is the working app name. The executables are still `eewd` (the service),
`eew-console` (the window) and `eewctl` (command-line tools). The current window
title may still say **EEW Console**.

## Start the service and open the app

In the first terminal:

```sh
cargo run -p eewd -- --serve
```

Leave that terminal running. In a second terminal:

```sh
cargo run -p eew-console
```

The default service supplies a bundled, project-authored replay scenario. The
app connects over a local named pipe on Windows or a Unix-domain socket on
Unix. This demo does not contact a waveform provider.

## Take a first look

1. Check the **mode** and **connection state** at the top of the app. The demo is
   authored data, not an earthquake happening now.
2. Use **Play**, **Pause**, stepping and the replay slider to explore the scenario.
3. Visit **Map** and **Products** to inspect values and their revisions. Open
   **Lineage** when you want to trace where a result came from.
4. Press **F1** for the current keyboard shortcuts.

Some views need a verified historical session. In particular, the authored demo
is not a general waveform corpus: an empty Waveforms view does not mean a live
feed has failed. Follow [historical replay](historical-replay.md) to open your own
permitted data.

> [!IMPORTANT]
> ShakeMon does not issue earthquake warnings. Apparent arrival times, motion
> values and policy previews in development modes are not safety advice.

## Stop and reconnect

Closing the console leaves the background service running. Reopen the console
to reconnect. When you are done, press **Ctrl+C** in the service terminal.

The default site registry is session-only. Use the explicit private registry
and checkpoint options in [local service and recovery](reference/local-service.md)
when you need persistence; do not assume closing a window saves a session.

## Check the local tools

To build all workspace packages and inspect the default configuration:

```sh
cargo build --workspace
cargo run -p eewctl -- config validate
cargo run -p eewctl -- doctor --json
cargo run -p eewd -- --dry-run
```

For a small synthetic capture and integrity check:

```sh
cargo run -p eewctl -- fixture capture --json
cargo run -p eewctl -- fixture verify --json
```

These fixture commands contact no provider. The default profile uses the
platform data directory. Repeating capture in the same directory reports a
duplicate and preserves the original immutable record.

<details>
<summary><strong>Inspect the network-free schema-3 acquisition example</strong></summary>

```sh
cargo run -p eewctl -- --config config/reserved_multi_inflight.example.toml config validate --json
cargo run -p eewd -- --config config/reserved_multi_inflight.example.toml --dry-run
cargo run -p eewctl -- --config config/reserved_multi_inflight.example.toml provider inspect --json
```

This [example](../config/reserved_multi_inflight.example.toml) is network-free.
Its dry-run prepares or verifies empty raw-capture and ledger roots. Inspection
classifies retained state without repairing, deleting or promoting it.

</details>

## If something looks wrong

| Symptom | What to check |
| --- | --- |
| The console cannot connect | Keep `eewd --serve` running. Both processes must use the same local endpoint and compatible options. |
| The endpoint is already in use | Check for another daemon. On Unix, an ungraceful exit can leave a socket; follow the [endpoint rules](reference/local-service.md#local-endpoints) before removing it. |
| The console opens but a value is unavailable | Read the reason beside the value. Missing inputs, warm-up, expired products and unqualified clocks are meaningful states. |
| Waveforms is empty | Open a verified historical session with local waveform data. |
| A historical session is refused | Check the descriptor, original file hashes, metadata and supported processing profile. The previous session is not replaced by a failed preparation. |
| A build or graphics launch fails | Record your platform, toolchain and exact error. Platform/device validation is still ongoing. |

For command-line options, use `cargo run -p eewd -- --help` or
`cargo run -p eewctl -- --help`. For app controls, use **F1** in the console.

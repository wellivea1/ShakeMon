# Your first run

[Guides](README.md) · [Console tour →](console.md)

The quickest way to explore ShakeMon is the local authored demo. It lets you
inspect changing products and replay controls before preparing a dataset.

## Before you start

- Use a working Rust installation with the native build and linker tools for
  your platform. The repository selects **Rust 1.97.0**, Rust 2024, Clippy and
  rustfmt through [rust-toolchain.toml](../rust-toolchain.toml).
- Linux console builds require ALSA development headers (the Debian and Ubuntu package is `libasound2-dev`).
- Run the console in a desktop graphics session. Its wgpu backends cover
  Windows, Linux and macOS; a configured backend is not a claim that every
  device or platform is qualified.
- Run the commands below from the repository root. The first build may download
  Rust components and dependencies and take longer than later launches.

ShakeMon is the working app name. The executables are still `eewd` (the service),
`eew-console` (the window) and `eewctl` (command-line tools).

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

## Choose your starting layout

For a map and local alerts, choose **Use map + alert now**. ShakeMon opens on that same map every time. The card’s **Details** button lets you check the connection, see which data source is running, or try **Preview an alert** without leaving the map. **End test** closes the example.

Choose **Set up monitoring…** on first launch to review your regional feed and set a location before opening the selected layout. Later, **Setup and status…** opens from the card’s **Details** menu or an analytical workspace’s **Tools** menu.

For a more detailed workspace, choose a layout, then **Continue** and **Save and open**.

- **Station explorer** starts with the **Station array**. Compare components from several stations on the same time axis.
- **Network monitor** starts with the analysis **Map** and linked station traces. Traces sit beside a wide map and below a narrower one.
- Either layout lets you choose a different starting workspace. For example, someone who spends most of their time reviewing waveforms can open directly to **Waveforms**.

You can always visit a different workspace. On the personal map, open **Details → Workspaces and map layers**. In a detailed view, use **Map + alert** to return. To change what opens next time, use **Details → Startup layout…** on the watch map or **Tools → Startup layout…** elsewhere.

The demo identifies itself as **Authored demo**. **Alert status unavailable** means ShakeMon lacks current local alert state. Experimental alerts and display tests appear inside the window. External warning delivery and protective actions are disabled. Keep official earthquake alerts enabled where available.

The authored demo illustrates changing products and replay controls. In Station explorer, **Open recording…** lets you load a permitted recording with waveforms. In Network monitor, use **Tools → Open recording…**. [Historical replay](historical-replay.md)

## Stop and reconnect

To try the connection indicator with the local demo you just started, leave the console open, stop that demo service, and watch the card change to **Alert status unavailable**. Restart the demo service at the same endpoint. Once it reconnects, the card shows the state supplied by the new service. A labelled **Preview an alert** tests only the local display. [Watch-card states](console.md#watch-map)

Closing the console leaves the background service running. Reopen the console
to reconnect. Your startup layout is saved separately from the data session. Set
`SHAKEMON_CONFIG_DIR` to choose a different local directory for layout preferences.
When you are done, press **Ctrl+C** in the service terminal.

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

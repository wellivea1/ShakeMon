# ShakeMon

ShakeMon is an experimental earthquake-monitoring application with a native desktop map and a Rust background service. The first product milestone is a map and one local alert card that a person can use throughout an earthquake. The first engineering priority is the station processing that makes that card and its shaking estimates trustworthy. [GlobalQuake parity, gaps and acceptance checks](guide/operator-parity.md)

> [!IMPORTANT]
> ShakeMon shows experimental decisions inside the app. Public warning delivery and automated protective action are disabled. Use official earthquake alerts as your primary source where available.

<a id="what-works"></a>

## What you can explore

| Starting layout | What you can do |
| --- | --- |
| **Map + alert** · Personal | Stay on the full-window map with one alert card. Open **Details** for the connection, data source or a labelled display test. Use Details to change the map layers or open another workspace. |
| **Station explorer** · Citizen scientist | Compare original station components on one time axis, inspect gaps and units, and open a channel in **Waveforms**. |
| **Network monitor** · Professional | Follow events on the analysis map with linked station traces. Inspect the original arrival or shaking field, monitored-site references and revisions. |

The three choices set a starting layout. All use the same service, scientific products and delivery permissions. [First-run setup](guide/getting-started.md#choose-your-starting-layout) · [Console tour](guide/console.md)

<a id="quick-start"></a>
<a id="historical-console"></a>

## Windows tester

The Windows x64 tester packages the map and background service together.
Southern California can connect to the public station feed for experimental
in-app monitoring. Both bundled regions can open without a network connection.
[Install and check the supported workflows](guide/windows-install.md)

## Try the local demo

From the repository root, run the service in one terminal and the console in another. The repository pins Rust 1.97.0. The console needs a desktop graphics session. [Toolchain](rust-toolchain.toml)

```sh
cargo run -p eewd -- --serve
```

```sh
cargo run -p eew-console
```

Choose **Use map + alert now**. The card identifies the bundled scenario as **Authored demo**. **Shaking alerts unavailable** explains when the recording has no assessment for your location. **Alert status unavailable** means ShakeMon could not verify the current alert state. Closing the console leaves the service running. [Getting started](guide/getting-started.md)

<a id="dataflow-and-timing"></a>
<a id="built-for-inspection"></a>
<a id="read-the-screen-with-confidence"></a>
<a id="workspace"></a>

## From stations to the map

The service retains original station and channel identities, response metadata and sample times. Capture and processing keep separate records of receipt and availability. A qualifying station window can produce observed motion before an earthquake has an associated source. Event-based arrivals and shaking forecasts use their own source revision, model and geographic support. The map shows the published values at their native resolution. An unsupported cell has no numeric estimate. [Reading the data](guide/reading-the-data.md) · [Architecture](guide/architecture.md)

<a id="live-acquisition-status"></a>
<a id="find-your-next-step"></a>
<a id="development-checks"></a>

## Project status

Historical replay and bounded development capture support testing of the native client and processing chain. The GlobalQuake comparison covers desktop workflows and a separately pinned scientific baseline. Calibrated detection accuracy, warning lead time, continuous service availability and public alert delivery remain unqualified. [Parity assessment](guide/operator-parity.md) · [Replay](guide/historical-replay.md) · [Bounded live development](guide/live-development.md)

The console uses egui/wgpu with Windows, Linux and macOS graphics backends. Device, platform and accessibility qualification is ongoing. [Desktop design](guide/design-language.md) · [All guides](guide/README.md)

<a id="license-contributions-and-publication"></a>

## License and contributions

Project-authored code, documentation, tooling and synthetic fixtures use GNU GPL v3.0 only. Provider data and other third-party material keep their own terms. Source and binary releases require their outstanding reviews. [License](LICENSE) · [Notices](NOTICE) · [Development guide](guide/development.md)

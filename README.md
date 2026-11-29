# ShakeMon

### Explore earthquake signals, from the waveform to the map.

ShakeMon is an experimental desktop app and Rust backend for earthquake
monitoring and early warning research. Replay recorded signals, inspect what
individual stations observed, and explore how source estimates and ground-motion
maps evolve—with the original data, timing and uncertainty close at hand.

**[Try the app](guide/getting-started.md)** ·
**[Take a tour](guide/console.md)** ·
**[Read the guides](guide/README.md)** ·
**[Contribute](guide/development.md)**

> [!IMPORTANT]
> ShakeMon is research software. It does **not issue earthquake warnings** and is
> not qualified for safety decisions. Automated protective action is disabled.
> Use official earthquake alerts as your primary source where available.

*ShakeMon is the preliminary app name. Command-line tools and Rust packages
currently keep their `eew-*` names.*

<a id="what-works"></a>

## What you can explore

Choose **Use map + alert now** on first launch for a persistent map and a single alert card. **Station explorer** opens on synchronized waveforms. **Network monitor** opens on the analysis map with linked traces. [First-run setup](guide/getting-started.md#choose-your-starting-layout)

| In the app | What you can do |
| --- | --- |
| **Map + alert** | Open the quiet monitoring window and follow its local alert card. Additional workspaces and map layers are available from Details. |
| **Station array** | Compare original station components at a common UTC cursor and open channels from their map locations. |
| **Map** | Inspect published fields in their original grids, select station observations, and use offline geographic context. |
| **Stations** | Read station motion, processing health and development detections, with explicit missing-data reasons. |
| **Waveforms** | View historical traces alongside candidate detections and phase picks. |
| **Products & Lineage** | Follow original identities, revisions, expiry and the inputs behind a result. |
| **Sites** | Save private locations and inspect separate arrival and motion references. Exact coordinates stay behind the explicit Details view. |
| **Replay** | Play, pause, step and revisit a verified local session while the background service owns its state. |

The included **authored demo** is the easiest place to start. Historical replay
uses your own permitted data; optional development modes can acquire a short,
bounded live capture. These modes have different evidence and timing limits:
[choose the right one](guide/reading-the-data.md#three-ways-to-explore).

<a id="quick-start"></a>
<a id="historical-console"></a>

## Try the local demo

You need a Rust development environment and a desktop graphics session. The
repository pins **Rust 1.97.0** in [rust-toolchain.toml](rust-toolchain.toml).
Run these commands from the repository root, in **two terminals**:

**1 · Start the background service**

```sh
cargo run -p eewd -- --serve
```

**2 · Open ShakeMon**

```sh
cargo run -p eew-console
```

The default service provides a project-authored replay scenario. It does not
contact a waveform provider. Use **Play**, **Pause** and the replay controls to
explore it; press **F1** for the current keyboard shortcuts.

Closing the console leaves the service running. Stop the service with
**Ctrl+C** in its terminal when you are finished.

**Next:** [First-run setup and troubleshooting](guide/getting-started.md) ·
[Open your own historical session](guide/historical-replay.md)

<details>
<summary><strong>Prefer the command line?</strong></summary>

`eewctl` inspects configuration, local captures and retained records:

```sh
cargo run -p eewctl -- config validate
cargo run -p eewctl -- doctor --json
cargo run -p eewctl -- fixture capture --json
cargo run -p eewctl -- fixture verify --json
```

The fixture is synthetic and network-free. Repeating capture in the same storage
directory preserves the original and reports a duplicate. See
[local checks](guide/getting-started.md#check-the-local-tools) for storage details.

</details>

## Read the screen with confidence

ShakeMon keeps **observations**, **model estimates** and **unavailable results**
distinct. A station pick is not yet an associated earthquake. A blank or
withheld value is not zero motion. An arrival band describes a conditional model
reference, not a qualified countdown.

The interface exposes original units, clock quality, data age, revisions and
uncertainty so you can see those distinctions. The
[guide to reading the data](guide/reading-the-data.md) explains the terminology
and the current limits in plain language.

<a id="dataflow-and-timing"></a>
<a id="workspace"></a>

## Built for inspection

The Rust background service owns processing, replay time and product revisions.
The native console is a separate client, so it can disconnect and reconnect
without becoming the scientific authority. Python tools support offline research
and reference checks; they are not production inference.

[Explore the architecture and workspace →](guide/architecture.md)

<a id="live-acquisition-status"></a>
<a id="development-checks"></a>

## Find your next step

| I want to… | Start here |
| --- | --- |
| Inspect the native interface and vector identity | [Desktop design language](guide/design-language.md) |
| Understand the app's views and controls | [Console tour](guide/console.md) |
| Replay local waveform data | [Historical replay](guide/historical-replay.md) |
| Inspect PGA, PGV, development MMI or a local motion field | [Station-motion reference](guide/reference/station-motion.md) |
| Explore development source and arrival models | [Source-model reference](guide/reference/source-models.md) |
| Work with a permitted live provider | [Bounded live development](guide/live-development.md) |
| Configure private persistence or a trusted local connection | [Local service and recovery](guide/reference/local-service.md) |
| Find wire formats and compatibility rules | [Contract reference](guide/reference/README.md) |
| Build, test or contribute a change | [Development guide](guide/development.md) |

## Project status

ShakeMon is in active research and development. The app has useful replay,
inspection and development-processing paths, but the full system and its
scientific qualification are unfinished. Detector thresholds and several model
choices remain unselected; calibrated accuracy, warning-time and operational
latency claims are not established.

The native client uses **egui/wgpu** with Windows, Linux and macOS graphics
backends. Platform, device and accessibility qualification remain ongoing.
This source build is not a qualified public warning service.

<a id="license-contributions-and-publication"></a>

## License and contributions

Project-authored code, tooling, documentation and synthetic fixtures use
[GNU GPL v3.0 only](LICENSE). [NOTICE](NOTICE) describes attribution, exceptions
and release obligations. Provider data and other third-party material keep their
own terms; the source license does not grant data redistribution rights.

Contributions are welcome: start with the [development guide](guide/development.md).
Public source and binary release still require the outstanding release reviews;
this README does not authorize publication.

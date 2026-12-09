<p align="center">
  <img src="assets/brand/app-icon.svg" width="80" height="80" alt="">
</p>

<h1 align="center">ShakeMon</h1>

<p align="center">An open-source desktop earthquake monitor for watching live seismic stations, ground shaking, and local alert status.</p>

<p align="center">
  <a href="#get-started">Get started</a> ·
  <a href="#workspaces">Workspaces</a> ·
  <a href="#live-monitoring-and-alerts">Live monitoring</a> ·
  <a href="#documentation">Documentation</a>
</p>

> [!IMPORTANT]
> Please don't judge, I hastily rushed out something half usable when I decided the time and token budget required to finish this properly was too much. It was almost kept private forever, but ehh.

## Overview

ShakeMon pairs a Rust background monitoring service (`eewd`) with a native desktop console (`eew-console`) so you can follow live seismic stations on an interactive map, inspect real-time three-component waveforms, and see whether ShakeMon can assess shaking at your location.

You can explore ShakeMon right away using two bundled offline recordings (Southern California and Metropolitan France) or connect to live public Southern California Seismic Network (`CI`) strong-motion stations over EarthScope SeedLink.

<a id="get-started"></a>
<a id="quick-start"></a>

## Get started

### Windows (x64)

1. Download the MSI installer and `SHA256SUMS.txt` from the [latest release](https://github.com/wellivea1/ShakeMon/releases/latest).
2. Verify the installer checksum, then run the MSI. ShakeMon installs per user with no administrator rights required (Windows will show an unknown-publisher prompt because tester builds are unsigned).
3. Leave **Open ShakeMon** checked on the Finish screen, or launch **ShakeMon** from the Start menu.

The Windows package bundles the desktop map, background service, and two offline demonstration recordings. See the [Windows installation guide](guide/windows-install.md) for setup, repair, and removal details.

<a id="historical-console"></a>
<details>
<summary><strong>Build and run from source</strong></summary>

From the repository root, start the background service in one terminal:

```sh
cargo run -p eewd -- --serve
```

Open the desktop console in a second terminal:

```sh
cargo run -p eew-console
```

Choose **Use map + alert now** to explore the bundled offline **Authored demo** recording. Closing the map leaves the background service running. See [Your first run](guide/getting-started.md) and the [pinned Rust toolchain](rust-toolchain.toml) for build prerequisites.

</details>

<a id="workspaces"></a>
<a id="what-works"></a>
<a id="workspace"></a>

## Workspaces

ShakeMon organizes monitoring into three linked workspaces. Choose your preferred starting layout on first launch or switch anytime from **Details → Workspaces** (or press **F10** / move to the top center of the map for the menu). [Choose your starting layout](guide/getting-started.md#choose-your-starting-layout)

| Workspace | Purpose |
| --- | --- |
| **Map + alert** | A clean geographic map paired with a status card for your saved location. Displays live stations, direct-observed shaking fields (PGA, PGV, and MMI), and an in-window alert banner that updates, cancels, or expires when supported measurements cross threshold. [Map + alert guide](guide/console.md#watch-map) |
| **Station explorer** | Inspect three-component station waveforms on a shared time axis, toggle between **Raw**, **2–5 Hz** band-pass, and **Ratio** display views, and review instrument units, clock quality, and data gaps. [Station explorer guide](guide/console.md#station-explorer) |
| **Network monitor** | Follow regional activity on the analysis map alongside linked station traces, live 2–5 Hz peak station ratios on map labels, available shaking and arrival estimates, and revision history. [Network monitor guide](guide/console.md#network-monitor) |

<a id="live-monitoring-and-alerts"></a>
<a id="live-acquisition-status"></a>

## Live monitoring and alerts

- **Station coverage:** Open **Tools → Station coverage** to browse presets, toggle providers, search for stations under **Custom**, or draw a **Box** or **Polygon** on the **Map** tab. Applying coverage saves your subscription selection. The installed live profile streams and processes selected Southern California `CI` strong-motion stations over EarthScope SeedLink, while additional networks remain visible as catalog selections. [Install and start monitoring](guide/windows-install.md#install-and-start-monitoring)
- **Private local location:** Open **Your location** to search for a place, click on the map, or enter coordinates. Saved locations stay private on your computer. [Set your location](guide/console.md#set-your-location)
- **Automatic clock sync and continuous monitoring:** ShakeMon synchronizes its internal clock against public NTP servers automatically (without modifying your operating system clock or requiring administrator privileges), recovers full instrument responses across the default Southern California station roster, and carries active station state smoothly across rolling runs. Closing the map keeps monitoring active in the background; use the notification-area icon to reopen the map or quit ShakeMon. [Seismic data status](guide/console.md#set-up-shakemon) · [Restart and removal](guide/windows-install.md#restart-repair-and-removal)
- **Live map labels and palettes:** Turn on **Peak STA/LTA on labels** under **Details → Map** (or the **Map** menu) to display each station's live 2–5 Hz 60 s peak display ratio right on the map, with active stations prioritized in label placement, and switch between day and night map palettes. [Work with the map](guide/console.md#inspect-the-map-without-changing-the-science)
- **Optional alert sounds and sample preview:** Under **Tools → Alert display and sound**, choose from six optional in-window chimes (**Tap**, **Blip**, **Electro**, **Triad**, **Rise**, and **Pulse**; sound starts off on new installs) and test them directly. To see how an alert appears above the map without waiting for an earthquake, open **Details → Preview an alert** and select **End test** when finished.

![ShakeMon sample alert above the map with an illustrative timing range, an intensity range, and the End test button](guide/images/watch-alert-preview.png)

*Sample alert preview above the map. Timing estimates shown in previews are uncalibrated.*

<a id="dataflow-and-timing"></a>
<a id="built-for-inspection"></a>
<a id="read-the-screen-with-confidence"></a>

## Experimental status and limits

- **In-window alerts only:** System notifications, external alert delivery, and automated protective action are disabled. Alert sounds play only while the ShakeMon window is open.
- **Transparent uncertainty and coverage:** ShakeMon separates direct station observations, nearby interpolated shaking, and source-based estimates. Areas without supporting station data remain blank on the map rather than extrapolated. [Reading the data](guide/reading-the-data.md) · [Historical replay](guide/historical-replay.md)
- **Ongoing evaluation:** Alert accuracy, warning lead time, and long-term operational reliability are still under evaluation. See the [workflow comparison and roadmap](guide/operator-parity.md) for current coverage and open work.

<a id="documentation"></a>
<a id="find-your-next-step"></a>
<a id="development-checks"></a>

## Documentation

- [Guide index](guide/README.md) — walkthroughs for installation, monitoring, and inspection
- [Using the console](guide/console.md) — detailed reference for map layers, waveforms, and status cards
- [Architecture](guide/architecture.md) and [Desktop design](guide/design-language.md) — how `eewd` and `eew-console` fit together
- [Development guide](guide/development.md) — building, testing, and contributing
- [Project planning, ADRs, and evaluation records](https://github.com/wellivea1/ShakeMon-docs) — planning documents, architecture decision records, and scientific evaluation reports

<a id="license-contributions-and-publication"></a>

## License and notices

Project-authored code, documentation, tooling, and synthetic fixtures are licensed under the GNU General Public License v3.0 only ([LICENSE](LICENSE)). Provider data, cartographic sources, and third-party components retain their respective terms ([NOTICE](NOTICE)).

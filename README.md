<p align="center">
  <img src="assets/brand/app-icon.svg" width="80" height="80" alt="">
</p>

<h1 align="center">ShakeMon</h1>

<p align="center">Watch earthquakes and shaking on a desktop map, explore station waveforms, and check whether ShakeMon can monitor for shaking at your location.</p>

<p align="center">
  <a href="#try-shakemon">Get started</a> ·
  <a href="#where-to-see-the-improvements">See what’s improved</a> ·
  <a href="#three-workspaces">Explore the workspaces</a>
</p>

> [!IMPORTANT]
> ShakeMon is experimental. Alerts and sample previews appear inside the app window. Use official earthquake alerts as your primary source where available.

<a id="quick-start"></a>

## Try ShakeMon

**Have a Windows x64 PC?** Download the MSI and `SHA256SUMS.txt` from the [latest release](https://github.com/wellivea1/ShakeMon/releases/latest). Check the MSI against the checksum, then open it to install. Leave **Open ShakeMon** selected on the Finish screen, or start the app from the versioned **ShakeMon** entry in Start. The unsigned tester installs per user and includes the map, station service, and two recordings you can play offline. [Windows installation guide](guide/windows-install.md)

<a id="historical-console"></a>
<details>
<summary><strong>Run the bundled demo from source</strong></summary>

From the repository root, start the background service in one terminal and leave it running.

```sh
cargo run -p eewd -- --serve
```

Open the console in a second terminal.

```sh
cargo run -p eew-console
```

Select **Use map + alert now**. The card identifies the local recording as **Authored demo**. Closing the map leaves the service running. The first build may download dependencies. [Build requirements and first run](guide/getting-started.md) · [Pinned toolchain](rust-toolchain.toml)

</details>

### Set up regional monitoring

In the Windows tester, open **Tools → Station coverage**. Expand a preset to include or remove providers, search for individual stations under **Custom**, or select an area with **Box** or **Polygon** on the **Map** tab. **Apply coverage** saves the exact station subscriptions. The installed live profile processes the selected Southern California CI strong-motion stations. Other sources remain visible as catalog selections. [Station coverage and monitoring](guide/windows-install.md#install-and-start-monitoring)

Open **Your location** and search for a place, pick a point on the map, or enter coordinates. Select **Save location** to store it privately on this computer. [Set your location](guide/console.md#set-your-location)

Move the pointer to the top center of either map, or press **F10**, to open the program menu. **Workspaces** opens the station and network views. Under **Tools → Alert display and sound**, choose a sound and select **Test sound** to hear it: **Tap** and **Blip** are short, **Electro** is half a second, **Triad** and **Rise** last about a second and **Pulse** repeats for over three seconds. New installations start with sound off.

### Preview a sample alert

In **Map + alert**, open **Details → Preview an alert**. Select **End test** to close the sample.

![ShakeMon sample alert above the map with an illustrative timing range, an intensity range, and the End test button](guide/images/watch-alert-preview.png)

*The sample shows how an alert looks on the map. Its timing estimate is uncalibrated.*

<a id="live-acquisition-status"></a>

## Where to see the improvements

| What changed | Where to look |
| --- | --- |
| **Automatic NTP clock sync without admin rights** | ShakeMon queries public SNTP servers automatically in-process so a slow or fast PC clock never blocks live station motion. Check **Details → Setup and status** or **Stations** for the measured clock offset or host-clock fallback. [Seismic data status](guide/console.md#set-up-shakemon) |
| **Live station ratios on map labels and waveforms** | Turn on **Peak STA/LTA on labels** under **Details → Map** (or the **Map** menu) for each station’s live 2–5 Hz 60 s peak display ratio, with active stations prioritized in label placement. Switch between **Raw**, **2–5 Hz**, and **Ratio** in **Waveforms** and **Station array**. [Work with the map](guide/console.md#inspect-the-map-without-changing-the-science) |
| **Seamless rolling handover and full 44-station recovery** | Installed Southern California monitoring recovers all 44 default CI accelerometer stations with delay-search equalization and carries the active SeedLink TLS session, warmed filters, and recent traces cleanly across finite rolling runs. [Windows installation guide](guide/windows-install.md) |
| **Stations, events, and shaking are on by default** | Open **Map + alert**. The layers show the data available in this session. Change them under **Details → Map**. [Map and alert guide](guide/console.md#watch-map) |
| **Live feed startup shows progress** | Open **Details → Setup and status → Seismic data**. ShakeMon prepares station responses, connects, and waits for data automatically while the map is open. **Receiving** counts stations with current verified data. **Station data delayed** appears when those readings age out. Use **Retry live data** after a reported startup failure. [Seismic data status](guide/console.md#set-up-shakemon) |
| **ShakeMon keeps monitoring after you close the map** | Closing the map leaves the ShakeMon icon in the notification area. Select it to reopen the map, or open its menu and choose **Quit ShakeMon** to stop monitoring. [Restart and removal](guide/windows-install.md#restart-repair-and-removal) |
| **Setup wizard and per-user Windows MSI** | Open the MSI to see the installation folder, review, progress, and Finish screens. Reopen the same version’s MSI for **Repair** or **Remove**. [Install and maintain ShakeMon](guide/windows-install.md#restart-repair-and-removal) |

<a id="what-works"></a>
<a id="workspace"></a>

## Three workspaces

Choose what opens first. From **Map + alert**, use **Details → Workspaces** to visit the other workspaces. [Choose your starting layout](guide/getting-started.md#choose-your-starting-layout)

| Workspace | What you can do |
| --- | --- |
| **Map + alert** | Follow the map with one card for your location. When the service has a current below-threshold assessment, the card explains that recent measurements are below the alert level. A supported active alert appears above the map and can update, be cancelled, or expire. [Map and alert](guide/console.md#watch-map) |
| **Station explorer** | Compare original waveform components on the same time axis and inspect measurement units and gaps. [Station explorer](guide/console.md#station-explorer) |
| **Network monitor** | Follow events on the analysis map alongside linked station traces, available shaking and arrival estimates, and event revisions. [Network monitor](guide/console.md#network-monitor) |

<a id="dataflow-and-timing"></a>
<a id="built-for-inspection"></a>
<a id="read-the-screen-with-confidence"></a>

## Trust and project status

ShakeMon has received live Southern California station data. Controlled and retained sessions exercise in-app alert updates and expiry. Alert accuracy, warning lead time, and long-term service availability are still being evaluated. Optional sound accompanies a current in-window alert at the saved location. Desktop notifications, public delivery, and automated protective action are disabled. [GlobalQuake workflow comparison and remaining work](guide/operator-parity.md)

ShakeMon distinguishes station readings, shaking measured nearby, and estimates based on an earthquake source. When the data cannot support an estimate for an area, the map leaves it blank. [Reading the data](guide/reading-the-data.md) · [Historical replay](guide/historical-replay.md)

<a id="find-your-next-step"></a>
<a id="development-checks"></a>

## Guides and development

- Explore all the app guides and the supported workflows. [Guide index](guide/README.md)
- See how the Rust background service and native desktop app fit together. [Architecture](guide/architecture.md) · [Desktop design](guide/design-language.md)
- Build, test, or contribute to the project. [Development guide](guide/development.md)

<a id="license-contributions-and-publication"></a>

## License and notices

Project-authored code, documentation, tooling, and synthetic fixtures use GNU GPL v3.0 only. Provider data and other third-party materials retain their own terms. Source and binary releases require their outstanding reviews. [License](LICENSE) · [Notices](NOTICE)

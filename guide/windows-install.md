# ShakeMon on Windows x64

The per-user tester MSI installs the ShakeMon launcher, map console, station
service and two authored recordings. Install it with Windows Installer and open
the versioned **ShakeMon** entry in Start. The runtime requires no Rust, Python,
Java or separate ShakeMon checkout. The package also opens offline.

## Install and start monitoring

1. Compare the downloaded MSI’s SHA-256 with the build checksum. Use this
   PowerShell command.

   ~~~powershell
   Get-FileHash .\ShakeMon-*-x64.msi -Algorithm SHA256
   ~~~

   The unsigned tester shows an unknown publisher. Follow the installation
   rules for your device.
2. Open the MSI. The wizard shows the version and installation folder.
   Select **Next**, review the installation, then select **Install**.
   When setup is complete, leave **Open ShakeMon** selected and choose
   **Finish**. You can also open the versioned **ShakeMon** entry in Start.
   The default program folder is
   ~~~text
   %LOCALAPPDATA%\Programs\ShakeMon\Versions\<version>
   ~~~
3. Open **Station coverage** in the setup guide or from the map’s **Tools**
   menu. **Presets** contains expandable regions with provider checkboxes.
   **Custom** searches the inventory by network, station or name. **Map** lets
   you pan, draw a box or finish a polygon. Choose **Add** or **Remove** before
   drawing. All three tabs edit the same selection. **Cancel** discards edits.
   **Apply coverage** saves the exact provider and station identifiers.
   The footer identifies how many selected sources belong to the installed CI
   strong-motion profile. Epos-France and other catalog stations can be included
   in the plan. They do not open an unprovisioned stream. Clearing all stations
   pauses input. **Open offline replay** opens a bundled recording separately.
   In **Live data**, leave **Connect to live data** enabled for acquisition.
   Setup shows metadata preparation, automatic in-process SNTP clock sync (no
   administrator privileges required), and verified station receipts. The
   installed profile uses delay-search response equalization across all 44
   default CI stations and keeps the active SeedLink session and warmed state
   across rolling run boundaries.
4. Open **Your location**. Search for a place, choose a point on the map or enter
   coordinates. Use the location entry tabs, then select **Save location**.
   Start with **Map + alert**, which shows stations, events and shaking by
   default. A location edit can take up to the next eligible rolling boundary
   before evaluation begins at the revised site.
5. Open **Details → Setup and status**. **Seismic data** shows whether
   stations are reporting. **Alerts** shows whether ShakeMon is monitoring
   your location, waiting for usable shaking data, or unable to alert.
   **No shaking alert** appears on the map while monitoring is ready and
   there is no active alert. A connection failure shows its stage and retries
   automatically. **Retry live data** starts another attempt immediately. The location, starting layout and live data choice survive
   relaunch.

ShakeMon shows experimental, uncalibrated alerts in its window. Use official
earthquake alerts as your primary source. Move the pointer to the top center
of the map or press **F10**. Open **Tools → Alert display and sound** to choose
and test an optional local sound. It plays once per new active decision for
your location while the window is running. The map preview is silent.
System notifications, public distribution and automated protective action are disabled.

## Restart, repair and removal

Closing the map keeps the measurement service running. ShakeMon stays in
the notification area while it runs. Select its icon or open the same version
from Start to reopen the map. Choose **Quit ShakeMon** from the icon's menu to
stop the background service. Before maintenance you can also ask that
version's launcher to stop the service. From PowerShell replace the example
version with your installed version.

~~~powershell
$launcher = Join-Path $env:LOCALAPPDATA 'Programs\ShakeMon\Versions\0.1.18\ShakeMon.exe'
Start-Process -FilePath $launcher -ArgumentList '--stop' -Wait
~~~

Rerun the same MSI and choose **Repair** to restore this version or **Remove**
to uninstall it. You can also remove it through **Settings → Apps →
Installed apps**. Setup leaves your preferences, private location and retained
research data in `%LOCALAPPDATA%\ShakeMon`.
A newer tester installs beside the previous version. Stop the old version,
open the new Start entry, and confirm the saved settings before removing the
older version.

## Workflows and scientific coverage

| GlobalQuake workflow | ShakeMon Windows tester |
| --- | --- |
| Start live monitoring for a region | Southern California receives all 44 default CI accelerometer stations over a persistent EarthScope SeedLink 4/TLS session with automatic in-process SNTP clock offset handling and warm rolling run handover. The station roster distinguishes configured channels from those with usable current receipts. Metropolitan France is offline while its live transport is unsupported. |
| Set a home location and check shaking | A private saved location can receive an assessment from supported nearby measured motion. The product identifies the motion basis and coverage. A source-based home forecast, reliable countdown and global station coverage are still open. |
| Follow a changing local alert | Map + alert shows experimental site decisions, their revisions and the withdrawal of current evidence. Playback and display previews carry separate labels. |
| Inspect a station or the monitoring network | Station explorer shows original component waveforms, optional causal 2–5 Hz and Ratio views, units and gaps. Map labels can show live 2–5 Hz 60 s peak ratios with active stations prioritized. Network monitor links station traces, provenance and any available event and shaking products. |
| Listen for alerts or receive them outside the map | The tester presents alerts inside ShakeMon. |

The desktop comparison follows the [GlobalQuake operator guide](https://globalquake.net/guide/features/earthquake-alerts).
The scientific comparison uses the [archived 0.11.0 source](https://raw.githubusercontent.com/xspanger3770/GlobalQuake/c96985c86d5fb10c05d46054b0efc27d9cab7f53/pom.xml)
and shared retained station records. See [GlobalQuake parity and acceptance](operator-parity.md)
for the evidence boundaries and remaining gaps. See the [EarthScope streaming
service](https://docs.earthscope.org/service/seedlink/) for availability and
connection limits and the [CI network DOI](https://doi.org/10.7914/SN/CI) for
waveform attribution.

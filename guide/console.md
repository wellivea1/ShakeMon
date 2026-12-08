# Using the ShakeMon console

Choose a home in setup. All three layouts follow the same data source and backend clock. Visit any other workspace without changing your saved home. Use **Details → Startup layout…** on the watch map or **Tools → Startup layout…** in a detailed workspace to change what opens next time. [First run](getting-started.md#choose-your-starting-layout)

<a id="watch-map"></a>
<a id="start-with-the-mode-and-health"></a>

## Select station coverage

Open **Tools → Station coverage** from either map. A preset can include several providers. Expand its disclosure arrow to see the provider rows and uncheck a provider to remove those station sources. **Custom** offers a searchable, paged list. **Map** shows the same inventory and accepts box, polygon and individual station edits. Switch tabs to check the resulting list before applying. The selected station codes and providers persist across restarts. A catalog entry describes availability in the dated inventory. Current measurements and site alert readiness are reported by the running service.


## Map + alert

The personal view opens on a map. One lower-left card shows the current source and whether ShakeMon is monitoring, needs more data, or has an alert. An active site alert or a labelled display test replaces the card with a band at the top. The map remains available when the local service disconnects.

### Set up ShakeMon

Choose **Use map + alert now** to keep the map as your home. **Station explorer** opens synchronized traces and **Network monitor** opens a map with linked traces. To configure the service first, select your layout and choose **Set up monitoring…**. Closing monitoring setup returns to the layout choice. **Finish** saves the selected layout.

In monitoring setup, choose **Station coverage**, review the public feed, set your location and preview the alert. **Apply coverage** saves the provider and station choices. **Open offline replay** opens the preset’s bundled recording when available. The current step’s menu and the **Back** and **Next** buttons navigate the sheet. Each feed has a copyable address, station metadata and terms.

In the Windows tester, **Connect to live data** enables EarthScope’s SeedLink 4 feed for Southern California. The map opens while ShakeMon checks station responses. Turn the setting off to return to offline replay or use **Retry live data** after a startup failure. Metropolitan France supports offline playback and lists Résif’s SeedLink 3.1 feed for reference. [Windows tester installation](windows-install.md)

Use **Details → Setup and status…** on the map or **Tools → Setup and status…** in an analytical workspace. Each row pairs a setting with its current value and action. **Seismic data** tracks station metadata and response preparation, connection, and receipt of station data. Response preparation can take a minute or more on first startup, and designs are reused across rolling runs. ShakeMon automatically synchronizes an in-process SNTP clock offset (without modifying the operating system clock) so PC clock drift does not reject live station motion; **Live data**, **Status**, and **Stations** report the measured NTP offset or host-clock fallback while keeping prospective latency scientifically unqualified. ShakeMon continues automatically through **Connecting to station feed** and **Waiting for station data**. **Receiving** shows the number of configured stations with current verified receipts. If all receipts on the current stream go stale, the status shows **Station data delayed**. Read the **Alerts** row separately. **On in this window** means the alert service is current and monitoring the saved location. **Waiting for usable measurements** means stations are reporting and ShakeMon needs usable shaking data near the location. A display test checks how the alert looks. During replay, **Play recorded demo** restarts the open region recording. **Keep this window on top** applies for the current session.

| What the card shows | How to read it |
| --- | --- |
| **Preparing station responses**, **Connecting to station feed**, or **Waiting for station data** | Live startup or reconnection is underway. Watch names the current step. |
| **Receiving station data** | Stations are sending current readings. Check the second line for alert availability. |
| **Station data delayed** | The feed is connected and earlier receipts have gone stale. |
| **No shaking alert** | ShakeMon is monitoring your location. When a current assessment is available, the card says that recent measurements are below the alert level. |
| **Waiting for usable shaking data** | Stations are reporting. ShakeMon needs usable measurements near your location to check for shaking. |
| **Shaking below alert level in replay** | The recorded measurements scored below the alert level for the selected location. |
| **Local alert preview** | The service supplied a test presentation. Check its revision in Details. |
| **Shaking alert** | In an explicitly configured regional development session, the selected site has an admitted observed-motion decision. Time spent in local IPC counts against the original decision and measurement leases. The card requires a fresh publication from the service. |
| **Last shaking alert · Expired** or **Cancelled** | The regional policy producer published a terminal revision for the selected site. |
| **Recorded alert** | The card shows the last recorded state and revision. Current alert status is unknown. Open Details for the timing and original record. |
| **Alert status unavailable** | The console cannot present current decision state. Examples include disconnection, stalled regional publications, a stale replay clock, or an ambiguous or faulted decision owner. Read the reason beneath the headline. The map itself can still be explored. |
| **Sample alert** | You chose **Preview an alert** in setup or Details. A band across the top is labelled **Sample alert** and **Sample · not a real earthquake** and shows every part a full alert can carry. **End test** closes it. The current card remains visible. |

**Details** shows the service connection, data source and alert output. For a current live-shadow assessment, **Inspect original motion field** opens the exact parent revision in the Map inspector. That inspection follows the original Watch assessment and lease. A below-threshold result shows the original site score and issue threshold in the decision's motion units. Map inspection shows published grid cells. Acknowledging an available local presentation records that choice on the device. Map + alert shows stations, published events and shaking by default. Open the **Map** tab in **Details** to toggle **Stations and traces** or **Published event and shaking layers**. Move the pointer near the top center of either map, or press **F10**, for **Workspaces**, **Map** and **Tools**. **Escape** dismisses the menu. Open **Tools → Alert display and sound** to choose a local sound and try **Test sound**. It plays once for a new, current experimental alert at the selected location. Desktop notifications, speech and automated protective actions are disabled.

### Reading the alert band

The top band identifies a **Shaking alert** and its experimental status. The timing figure shows an estimated range, such as **≈9–14 s**, when the model and clock support one. **NOW** and **PASSED** describe the arrival window. The mark along the lower edge places that window on a 0–30 s scale. A rose band indicates the source is too close for advance warning.

A supplied intensity range appears in Roman numerals. Each of the twelve bars corresponds to one intensity level. Solid bars reach the lower bound, and a lighter shade extends to the upper bound. The measured-motion path can instead say **Measured near you**. The band also shows the conditional protective action and the original decision revision. **Details** exposes the timing basis and source when available. At compact widths these elements occupy two rows.

### Reading a full alert card

Under the headline, a card can carry more when the service supplies it. Each line names its basis:

- **Strong shaking possible in about 9–14 s** with a bar: the window when strong shaking (S waves) could reach your saved location. It is a range from the model's fast and slow speeds, labelled *not calibrated*, with its clock. It is never a single countdown and never shows zero or a negative time. Later it reads **may be arriving now**, **expected arrival passed … ago**, or **too close for advance warning**.
- The shaking line says whether shaking was measured nearby or is expected, and whether the relation is calibrated.
- **If you feel shaking or get an official alert: Drop, Cover, Hold On.** appears on an active alert. ShakeMon does not issue official warnings.
- The distance from the estimated source, magnitude and revision are preliminary.
- The footer points to official alerts, which come first.

### Set your location

Choose **Your location** in monitoring setup, or **Details → Set your location…** on the map. Search a town or city, click **Choose on map** and then your location, or enter decimal coordinates. Place search uses the place names bundled with the map and works offline. A chosen town is marked as accurate to about 5 km, a South Bay name to about 1 km, and a map click to its map scale. **Save location** stores it on this computer only; nothing is sent elsewhere. The map marks it with **Your location**. **Remove saved location** deletes it.

The installed launcher keeps the location in `%LOCALAPPDATA%\ShakeMon\monitored-sites.json`. A service started without `--site-registry` keeps it for the session only, and the sheet says so. A saved location does not by itself produce alerts. Live alerts for it need a configured regional feed and a site policy, reviewed below.

### Review personal test alerts

Open **Review alert setup…** from Watch **Details** or the analytical **Tools** menu. The review reads the currently configured local regional session. It shows whether station receipts and publication timing are current, and whether an observed-motion policy applies to the recorded private site. Host UTC can remain unqualified while the local publication timing is available. A policy can be bound to a site while it awaits its first evaluation.

When the local inputs, publication timing and applicable saved site are available, **Use this location for alerts** stores the exact site and policy choice on this machine and opens the personal map for this window. **Save and open** separately saves the starting layout. If the remembered site or policy differs, review it in **Sites**. The Watch card continues to follow the current backend assessment. [Regional development setup](live-development.md)

<a id="find-your-workspace"></a>

## Station explorer

**Station array** puts up to three stations on the same time axis. Each component shows its own numerical amplitude scale and units. Use it to check whether a station really supplied samples for a decision window. A channel in raw counts still needs a supported instrument response and processing path to yield physical motion. If the session offers no channels, **Open recording…** is available when the service accepts recordings. [Station motion](reference/station-motion.md) · [Open a recording](historical-replay.md)

On a map with stations enabled, hover over a triangle to inspect its components. Click to pin the preview or follow the station into **Station array** or **Waveforms**. An open triangle can have a known position and unknown sample coverage. A clock beside it reports receipt freshness separately. A gap breaks the trace. Click a channel or use the keyboard to inspect its identity and timing. In **Stations**, the observation inspector exposes the original window, component peaks and waveform links.

**Raw**, **2–5 Hz** and **Ratio** beside the trace controls in **Waveforms**, **Station array** and **Live waveforms** choose how every station trace is drawn. **2–5 Hz** draws it through a causal 2–5 Hz Butterworth band-pass. The archived GlobalQuake 0.11.0 station detector examines this band. **Ratio** draws the ratio of a 0.5 s average of the band-pass magnitude to a 200 s average, the ratio that detector tests. The long average stops learning while the ratio is 4 or more, so an arrival does not raise its own reference. Steady background sits near 1. Ratio lanes use a log scale from 0.5 to at least 20, so background and an arrival thousands of times larger share a lane. Both choices change only what is drawn: detection, station motion and alerts read the original samples, and ShakeMon's own detector uses neither. The service applies them before reducing the trace to the screen width. They start before the window when samples allow, 2 s early for the band-pass and 202 s for the ratio, and restart from rest after every gap. A tinted span marks values that are still settling: 1 s after a restart for the band-pass and 201 s for the ratio, whose first second is drawn as zero. Live history is bounded, so the oldest part of a long live ratio trace can stay tinted. Each channel label names what its trace was drawn through. **Raw** returns to raw counts.

For a regional live-shadow channel, **Waveforms** ends the recent window at the newest retained sample time. **Station array** uses a common endpoint from the retained channels. A late record can fill a gap in either view without moving the endpoint backward. A held trace can remain visible with a stale label. Check transport receipt freshness separately in **Connection and alerts → Station processing**. [Regional station setup](live-development.md)

For a configured regional count detector, **Stations** shows how many samples from the last completed window reached the detector and how many opening tests ran. When the same publication includes the reason, it distinguishes refused input, health withholding and filter warmup. Detector warmup refers to samples that reached the detector. A newer service also reports detector startup after the window, for example *Detector startup 482/1000 samples since reset*; the detector tests for onsets only after its startup count, so repeated resets explain a station that never reaches a test. Earlier recordings without this report keep their original rows. The window's input receipt age appears separately from the latest channel receipt. The row withholds the window when the channel expires or changes session. Open **Waveforms** for the original window UTC and capture record. When one update finishes several slices, the same panel lists up to eight earlier refusals with their original intervals and capture records.

A station declared vertical-only in a regional session shows **Vertical only** with its response profile, the newest window's PGA and PGV (or why each is unavailable) and its window counts. These values come from the vertical channel alone and understate horizontal shaking, so they never produce intensity or a site decision. They are withheld while the station's link is lost. [Vertical-only motion](reference/development-regional-ingress.md#declared-vertical-only-motion)

## Network monitor

The analysis **Map** opens with linked station traces. They sit beside a wide map and below a narrower one. When only station observations are available, the dock shows the readings. Use **Events** to open a published field for a particular source revision. The inspector identifies which product and native cell you are reading. **Products** and **Lineage** expose revisions, parents and model identities. **Map + alert** returns directly to the watch map.

<a id="inspect-the-map-without-changing-the-science"></a>

### Work with the map

When several source forecasts are published, **Displayed source** pairs the
chosen source's shaking with its current conditional P and S fields. Automatic
shows the available phase fields. When the displayed measure is source MMI, the
map inspector reads that intensity field on its native grid.

Drag to pan, use the wheel to zoom, or use the map controls to fit the available geography. **Inspector** opens the property pane. Select the displayed field and read its measure, units, age, support and scale. A coordinate graticule is an optional geographic reference. Scientific cell edges follow the actual data grid.

**Peak STA/LTA on labels** adds a live station's current ratio to its map label, for example `PASC 1.85`. On a configured count-detector vertical, it shows the largest tested STA/LTA ratio from the latest completed window. On ordinary live regional stations, it shows the station's continuous 2–5 Hz 60-second peak display ratio (computed with the same 0.5 s / 200 s ratio recurrence as the **Ratio** trace view, prefixed with `~` while the 200 s long average settles). The word `open` and an emphasized border mark a ratio at or above the threshold (the detector's opening threshold, or 6.18 for display ratios). Selected, hovered, and highest-ratio stations take priority in label placement so active stations remain visible on dense networks. Hovering or clicking a live station and viewing **Stations** also show the live display ratio. A dash means no current ratio because the station is offline, its receipt is stale (older than 15 s), or its band-pass filter is still in its initial 1 s warmup. The display ratio changes only what is drawn and never triggers detections or alerts.

A station observation, a field estimated from nearby stations and a source-based shaking forecast have different meanings. Changing map opacity or zoom leaves each underlying value alone. A regular grid paints a single value per native cell. Missing coverage leaves the cartography visible. Each eligible source revision can have its own footprint. In the bundled finite-fault demo, peak acceleration decays with the shortest three-dimensional distance to the 40 km rupture. The example reports cells within 300 km of that surface. Its solid cyan P line and dashed violet S line mark equal arrival times. These can look nearly round even where the shaking values follow the fault. The backend's named models and available station data determine real coverage. A reported JMA station intensity is a point on its own ordinal scale. [Source-model footprint](reference/source-models.md#inspect-conditional-ground-motion-scenarios) · [Reported JMA intensities](historical-replay.md#reviewed-jma-station-intensities) · [Map sources](../assets/map-context/operator/README.md)

![Near-fault comparison using the authored replay’s native PGA cells. The corrected high-shaking region follows the northwest–southeast rupture.](images/finite-fault-shaking.png)

### Keep sites private

In **Sites**, **Arrivals** shows the available conditional P and S references. **Motion** keeps observed and forecast quantities separate. **Policy** shows recorded development decisions and **Review** shows later outcomes. Exact private coordinates require the explicit **Details** disclosure. The saved startup layout and the private site registry are separate. [Site persistence](reference/local-service.md)

In live shadow mode, **Policy** can show a current conditional source assessment for the matching site revision and configured profile. It displays the original evaluation time, retained checkpoint, and exact input revisions. A successful assessment shows its conditional exceedance score and original lease. The display expires when that lease or any of its four inputs expires. The score includes the source model's aleatory uncertainty. Total uncertainty is unknown.

In a live-shadow session with a configured observed-motion policy, select its locally saved site in **Sites**, then choose **Remember for Personal Watch**. On restart the current service must match the saved registry, site revision and policy before Watch uses that choice. The card still needs current decision evidence. Use **Forget Personal Watch site** to clear the preference. For a legacy registry, the first explicit site save in this version establishes the registry identity used by this control.

## Use replay controls

In an expanded replay workspace, use the bottom controls to play, pause, step or seek. Publications appear at their recorded or declared availability times. **Last observed** identifies a held replay position when its running clock goes stale. Live shadow uses the station and service clocks. **F1** lists current shortcuts and **F11** toggles fullscreen. [Playback and seeking](historical-replay.md#playback-and-seeking)

## When the connection changes

The background service continues when a console closes. After reconnecting, the console requests the service's coherent state. An old trace, last position or terminal decision can still be inspected with its recorded status. For performance, warning-time or alert-delivery comparisons, keep sample time, receipt, decision, presentation and receiver clocks distinct. [Reading the data](reading-the-data.md) · [Parity and recovery checks](operator-parity.md) · [Native screenshots](reference/ui-capture.md)

# A tour of ShakeMon

[Guides](README.md) · [Reading the data →](reading-the-data.md)

Think of the console as a way to inspect what the background service knows at a
particular point in a replay or development run. The service owns the data and
clock; the window presents them.

## Start with the mode and health

Before reading a result, check whether you are looking at an **authored demo**,
**historical replay** or **development live shadow**. Then check connection,
clock qualification, data age and any loss or degradation notices.

A connected service does not by itself mean that a measurement is fresh, a clock
is accurate or a model is calibrated. The experimental/no-warning status remains
visible throughout the app.

## Find your workspace

| View | Use it to… | Keep in mind |
| --- | --- | --- |
| **Map** | Inspect original fields and select admitted station observations against offline geographic context. | A station marker, a direct-motion field and a source estimate have different meanings. |
| **Products** | Inspect published products, revisions and retained lifecycle/decision records. | Bookkeeping records and development previews are not delivered warnings. |
| **Stations** | Read station observations, candidate detections, phase picks and development conversions. | A candidate or pick is not an associated event; unavailable motion is not zero. |
| **Waveforms** | Inspect historical traces and their detection/pick markers. | Read the trace's own units and source identity; raw counts are not physical ground motion. |
| **Sites** | Manage local monitored locations and inspect their separate references. | A nominal point or containing grid cell is not a qualified site-impact estimate. |
| **Lineage** | Follow the original inputs and identities behind a result. | Revisions and different scientific tracks should stay distinguishable. |

In **Waveforms**, scroll the channel lanes while session provenance stays below
the plot. Tab moves focus through the original channels; Space selects the focused
channel. **Open waveform** from an observation reveals that exact channel when its
trace is available. You can then scroll elsewhere without losing the selection.

## Inspect the map without changing the science

The map inspector can select an original arrival, direct-motion, source
prediction, source-MMI or historical motion field. Row/column controls and map
clicks inspect that field's **native cell**, even when a different surface is
painted on the map. Selecting a cell does not resample or combine its values.

A missing product keeps its selection and displays an unavailable state. Live
arrivals remain conditional references without a countdown. Offline Natural
Earth context is a geographic display aid, not additional scientific coverage.

Station motion uses the original admitted metadata position. A position can be
available even when physical motion is unavailable; missing or conflicting
positions withhold the marker. The neutral marker grammar distinguishes
available motion, unavailable measures, clipping and selection.

Select an original motion observation in **Stations** or its admitted map marker
to open the observation inspector. The station identity and revision stay visible
while **Original window and inputs** scrolls separately. At ordinary heights,
PGA/PGV and their qualifications also stay visible; short windows let that value
block scroll so the original inputs remain reachable. Tab to the values block,
then use Up/Down or Page Up/Page Down to scroll its qualifications. At enlarged
text scales with very little vertical space, the whole observation scrolls.
The disclosure includes the full observation identity, original component peaks,
UTC windows and explicit waveform choices. The map's **Layers +** and **Legend +**
tabs expand supporting
controls while keeping the motion selection.

## Use replay controls

Play, pause, step, seek and reset act through the background service. Revisions
appear at their declared availability times, and expiry remains part of replay.
The controls are withheld in development live-shadow mode.

Forward and backward navigation do not yet establish complete historical policy
equivalence. See [replay behavior and limits](historical-replay.md#playback-and-seeking)
if you are comparing policy previews across navigation paths.

Press **F1** for the current shortcuts. Use the existing keyboard-accessible
selectors when a target is difficult to pick on the map.

## Keep sites private

The Sites workspace separates **Overview**, **Arrivals**, **Motion**, **Policy**,
**Review** and **Details**. Exact private coordinates are disclosed only through
the explicit **Details** choice. Selecting a different site returns that
disclosure to Overview.

- **Arrivals** contains separate conditional P/S references. Fast/nominal/slow
  values describe model sensitivity, not a guaranteed arrival window.
- **Motion** keeps source scenarios, source MMI and direct observed motion
  separate. Each retains its own units, inputs, age and expiry.
- **Policy** shows recorded development previews; **Review** contains separate
  later outcomes. Neither enables warning delivery or protective action.
- **Details** exposes original identities and the private location. Be careful
  when sharing a screenshot of this tab.

At a saved nominal location, the app can inspect a containing native grid cell
or a backend-produced point reference, depending on the product. These are
different bases: coordinate radius, elevation, measured site response and total
uncertainty are not generally propagated. Authoritative site impact remains
unavailable.

Use a private registry if you want persistent sites. The
[local-service guide](reference/local-service.md) explains persistence and replay
checkpoints. Use authored site fixtures for shareable screenshots.

## When the connection changes

The service survives a closed console. Reconnect restores the service's
revisioned state; it does not manufacture a new scientific observation. A
disconnected, expired or withheld product may retain its original record while
its current numeric display is unavailable.

For more on missing values and timing, see [reading the data](reading-the-data.md).
For native screenshot options, see [UI captures](reference/ui-capture.md).

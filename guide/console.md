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
| **Events** | Inspect published hypotheses, source revisions and retained lifecycle records. Open an original linked arrival or shaking field in the map inspector. | A reviewed catalogue source and a modelled estimate are separate records. |
| **Products** | Inspect published products, revisions and retained lifecycle/decision records. | Bookkeeping records and development previews are not delivered warnings. |
| **Stations** | Read station observations, candidate detections, phase picks and development conversions. | A candidate or pick is not an associated event; unavailable motion is not zero. |
| **Waveforms** | Inspect replay traces and pick markers or the selected live station's recent counts. | Read the trace's own units and source identity; raw counts are not physical ground motion. |
| **Sites** | Manage local monitored locations and inspect their separate references. | A nominal point or containing grid cell is not a qualified site-impact estimate. |
| **Lineage** | Follow the original inputs and identities behind a result. | Revisions and different scientific tracks should stay distinguishable. |

In **Waveforms**, scroll the channel lanes while session provenance stays below
the plot. Tab moves focus through the original channels; Space selects the focused
channel. **Open waveform** from an observation reveals that exact channel when its
trace is available. You can then scroll elsewhere without losing the selection.
The waveform cursor and station markers follow the backend's replay data time.
When that time is unavailable, the raw traces remain available for inspection.

For a regional station served by the local daemon, select an admitted channel in
**Waveforms**. The plot asks for the last 30 seconds on that channel's original
sample clock. It shows retained counts, leaves missing spans blank, and keeps
the last plotted trace with a stale label if new samples stop arriving.
**System status → Station processing** shows the separate host receipt time
and current delivery state. [Regional setup](live-development.md)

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

Select a station row in **Stations** or its admitted map marker
to open the observation inspector. The station identity and revision stay visible
while **Original window and inputs** scrolls separately. At ordinary heights,
PGA/PGV and their qualifications also stay visible; short windows let that value
block scroll so the original inputs remain reachable. Tab to the values block,
then use Up/Down or Page Up/Page Down to scroll its qualifications. At enlarged
text scales with very little vertical space, the whole observation scrolls.
The disclosure includes the full observation identity, original component peaks,
UTC windows and explicit waveform choices. The **Inspector** button opens or closes the right panel. **Inspect**, **Layers**, **Legend** and **Sites** share that space. Switching tabs preserves the selected observation.

## Work with the map

Choose **PGA** or **PGV** above the map to display a published field in its own measure. The key identifies the displayed track, units and scale. A field with an unknown unit or a different measure is withheld. Hold a cell or select a station marker to inspect it. The station strip below the map provides the same selection by keyboard, including native observations without a geographic position.

Every filled block has one colour from the published value for its native cell. Its face is opaque so background terrain cannot change the apparent measurement. Roads, labels and quality marks are drawn separately. **Layers → Show native cell edges** makes the product resolution visible. **Geographic coordinate lines** adds a separate latitude/longitude reference. When the backend has published stations and no field yet, the map fits the original station locations and draws points. For direct motion, an empty cell can mean no eligible station within the configured radius. A dot inside a native cell marks extrapolation. A short dash marks stale data. Both can appear in the same cell and have matching map keys. The inspector reports the native grid dimensions and how many cells have published values. PGA and PGV use physical units. MMI is an ordinal intensity scale.

A waveform replay with a reviewed catalogue origin can open a geographic map before any shaking field is available. Its marker names the external authority.

For conditional source forecasts, the backend can generate an event-centred grid at each earthquake revision. In the map inspector, **Displayed map** lets you follow one earthquake when several source tracks or a direct station field are available. **Automatic** returns to the overview. The fit, legend and cell inspector use the chosen field. [Source-model coverage](reference/source-models.md#inspect-conditional-ground-motion-scenarios)

The bundled regional demo computes PGA at the centres of a 58-row by 70-column grid at 0.1° spacing. It publishes an authored shaking footprint out to 300 km. Centres beyond 110 km are extrapolated, centres beyond 135 km carry a stale age, and a sector east-southeast of the source has missing coverage beyond 110 km. All four grid edges lie outside the footprint. The map shows the geographic context beyond it. The earlier 30-by-30 reference replay retains its original 165 km limit. A direct-motion field samples eligible station inputs at the centres of its configured grid. The radius, age, clipping and input-quality rules can leave adjacent centres without a value. A purple or cyan arrival band belongs to the separate S or P timing layer.

**System status** in the app bar opens the connection details, input health,
processing history and local decision review from any view. Desktop
notifications, sound and speech are unavailable in this build.

The map uses an offline Natural Earth basemap and adds shaded relief, major
roads and place names across the western US from 31–43°N and 125–112°W. These
layers provide geographic context for the native product grids. [Cartographic sources and coverage](../assets/map-context/western-us/README.md)

## Use replay controls

Play, pause, step, seek and reset act through the background service. Revisions
appear at their declared availability times, and expiry remains part of replay.
The controls are withheld in development live-shadow mode.

If a running replay stops receiving clock updates, the console labels the held
position **Last observed**. A confirmed pause keeps its recorded position while
the service stays connected.

Forward and backward navigation do not yet establish complete historical policy
equivalence. See [replay behavior and limits](historical-replay.md#playback-and-seeking)
if you are comparing policy previews across navigation paths.

Press **F1** for the current shortcuts. Press **F11** to enter fullscreen and
press it again to restore the window. Use the keyboard-accessible selectors when
a target is difficult to pick on the map.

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

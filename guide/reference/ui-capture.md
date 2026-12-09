# Native screenshots and frame reports

[Guides](../README.md) · [Development](../development.md)

Use these options to capture the actual native console or inspect a narrowly
defined frame-CPU measurement. They do not turn a screenshot into scientific,
device, accessibility or latency qualification.

## Capture a demo view

For a bounded screenshot of the completed authored demo, with the local backend
running, use a new output filename:

```sh
cargo run -p eew-console -- --frame-report 100000 --screenshot review.png --screenshot-size 1440,900 --screenshot-field arrival-P --screenshot-cell 14,14
```

The native wgpu viewport is saved as PNG and the console closes. Existing files
are refused; capture times out after 30 seconds. Omit the field/cell options for
the overview. These screenshots are inspection/demo evidence.

## Measure the reported frame boundary

For native frame CPU measurements, use `--frame-report 300`. Add
`--frame-report-running` to deliberately seek the bundled offline demo to T+1 s
and request backend-owned playback. The JSON includes the measured clock range,
sequence range and observed product-buffer changes; check these before treating
the run as active publication. Interrupted measurements carry an explicit error.
The default measures replay end; live and archive reports name their actual mode.
Reports use `eew.frame-report/2`, identify the report-driven repaint cadence,
and exclude GPU completion and display/input latency. Counts must be 1–100000;
invalid or repeated report flags fail before launch. A run that has not finished
within 45 seconds returns a partial error report on its next UI update.

## Choose a view, site or connection state

To review the Sites workspace, add `--screenshot-view sites` (or `map-sites`
for its map inspector), select an existing
backend-published site with `--screenshot-site SITE_ID`, and choose
`--screenshot-site-tab overview|arrivals|motion|policy|review|details`.
Default captures omit monitored sites, their map markers and derived site
products. Add `--screenshot-include-private-sites` to capture a selected site
or a site tab. The receipt's `monitored_site_data` field identifies the chosen
scope. Captures with this option may contain exact coordinates and private
labels. Capture selection leaves the site registry intact.
Use a watch, map, array, waveforms, stations, events, products, alerts, sites or lineage capture destination. The default is the watch map. To inspect a station preview, use `--screenshot-focus station` and optionally `--screenshot-station` with its network, station, location and instrument family, such as `CI.PDR.--.HH`. On the watch map, `--screenshot-focus details` opens the personal monitoring details when private-site presentation is enabled. Use `legend` or `layers` to open the corresponding map inspector, `trace-dock` or `side-dock` on Map for linked traces and night for the dark palette. Use `cursor` in Station array for the local inspection cursor, `station-record` in Stations for the selected instrument, or `alert-update` in Alerts for the isolated display preview. With an already loaded recording, `--screenshot-at-current` captures the current data time. Add `--screenshot-display-filter 2-5hz` to a waveforms or array capture to draw the traces through the optional 2–5 Hz display filter, or `ratio` for its short/long ratio; the capture waits for filtered traces. Add `--screenshot-focus navigation` to review that destination's
keyboard focus ring in the actual viewport. This requests UI focus, not a
physical keyboard or assistive-technology qualification.
Screenshot and frame-report runs use an isolated layout. On the watch map use `--screenshot-focus setup` for the first-launch sheet. The focus values `setup-personal`, `setup-explorer` and `setup-professional` capture its review step.

To inspect actual IPC loss or recovery, use `--screenshot-connection lost` or
`reconnected` without `--frame-report`, then stop/restart the local backend.
These wait for an observed disconnect; receipts retain the service/epoch at
the screenshot request. The same 30-second capture deadline applies.

### Capture one signed live Site arrival reference

Use an explicit local sender pin and private Sites capture to wait for the
selected site's current numeric P/S reference. This uses the Arrivals tab.

~~~sh
eew-console --trusted-backend-key PUBLIC_KEY_HEX --screenshot private-site.png --screenshot-view sites --screenshot-site SITE_ID --screenshot-focus site-arrivals --screenshot-include-private-sites
~~~

The receipt names the original site, reference, and source revisions. It
requires their visible identity and the authenticated service and stream to stay
current through renderer readback. A changed, expired, clipped or unavailable
reference withholds active PNG evidence. The 30-second screenshot deadline
still applies. This measures renderer readback on an unqualified host clock.

### Inspect recorded decisions in a renderer readback

Use `--screenshot-view decisions --screenshot-include-private-sites` to
capture the local decision section of **Products**, which can include
site-linked revision identifiers. This path uses the existing screenshot output and a
coherent local connection, so it can inspect a paused cut without waiting for
playback or map loading. For an authored decision fixture, see [local
ledgers](ledgers.md#try-a-synthetic-decision).

The `decision_observation` in the screenshot receipt reports the PNG hash and
the identities of the revision summaries that fit fully inside the UI clip.
It requires the same coherent service, stream, sequence and visible rows from
the screenshot request through the matching renderer readback. If the view
changes, the row is outside the viewport, or the image is unavailable, the
receipt gives the reason and withholds row evidence. It includes the latest
local transport validation and development sender identity when observed.

Request and readback observations retain unqualified host UTC and
capture-local monotonic readings. The renderer readback supports inspection
of a diagnostic view. Physical display timing, client warning action and
qualified warning lead remain unavailable.

> [!CAUTION]
> Private-site captures may contain location and decision details. Use authored
> sites and decisions when sharing these captures.


## Compare terrain filters

`SHAKEMON_TERRAIN_FILTER` accepts `cubic` (the default), `ewa`, `linear` or `nearest`. Set it in the process environment before starting the native console. For matched captures keep the recording, viewport, DPI and camera fixed. The EWA option uses a two-lobe Jinc-windowed radial kernel on the projected pixel footprint. Reduced relief levels are area-filtered. The setting affects the relief pass only. [Geographic coverage and sources](../../assets/map-context/operator/README.md)

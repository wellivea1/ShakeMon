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
Capture selection does not edit the site registry. Details screenshots include
exact private coordinates; use authored site fixtures for shareable UI reviews.
The capture destination also accepts `map`, `products`, `stations`, `waveforms`
and `lineage`. Add `--screenshot-focus navigation` to review that destination's
keyboard focus ring in the actual viewport. This requests UI focus, not a
physical keyboard or assistive-technology qualification.
To inspect actual IPC loss or recovery, use `--screenshot-connection lost` or
`reconnected` without `--frame-report`, then stop/restart the local backend.
These wait for an observed disconnect; receipts retain the service/epoch at
the screenshot request. The same 30-second capture deadline applies.

### Inspect recorded decisions in a renderer readback

Use `--screenshot-view decisions` to capture the local decision section of
**Products** directly. This path uses the existing screenshot output and a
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
> A Sites **Details** capture includes exact private coordinates. Use authored
> fixtures for images you intend to share.

# ShakeMon desktop design language

![ShakeMon vector wordmark](../assets/brand/wordmark.svg)

The reference client opens on **Map + alert**. Geography occupies the client area. A single card at the lower left identifies the operating mode, the connection or alert state, and the **Details** command. A disconnected service reads **Alert status unavailable**. A current service with no active decision reads **No active alert**. The card preserves the experimental scope in fullscreen.

## Workspace model

| Workspace | Primary task | Interaction |
| --- | --- | --- |
| Map + alert | Watch geography and local alert state | Details opens the workspace directory and optional map layers. Closing Details restores the map. |
| Map | Inspect geographic evidence | Pan the canvas, zoom at the pointer, or fit published geography. Inspect a native cell, a reported station, or an explicitly selected site. |
| Station array | Compare station components | Select an instrument in the resizable station list. Read up to three station columns against one time window. The component selector and time window apply to the visible columns together. |
| Waveforms | Inspect individual raw traces and phase evidence | Select a channel, inspect its returned range and units, and follow the shared replay cursor. Live input uses its retained sample window and separate receipt status. |
| Stations | Find an instrument or observation | Filter the register, locate a positioned instrument, compare its channels, or inspect an original motion observation. |
| Events and Products | Examine a source revision or published field | Select the record and open its original linked field. Keep source prediction, observed motion, and intensity conversion separately identifiable. |
| Alerts | Review local presentations and recorded decisions | Current state, revision, withdrawal and acknowledgement retain the producer’s identity. Presentation acknowledgement changes the local view. |
| Sites and Lineage | Inspect private site assessments and product origins | Coordinates require explicit disclosure. Show the producing source, model, parent and revision for each record. |

Every expanded workspace offers a direct return to **Map + alert**. The workspace selector, optional property pane, and edge-docked transport occupy consistent positions. A geographic selection survives switching to station analysis. A new recording clears the previous recording’s pin and inspection cursor.

## Cartography

Terrain and water establish orientation. Roads, labels and scientific marks use the same latitude/longitude transform as the terrain. Global context loads offline. Finer western US, South Bay and Japan context appears within its documented extent. The opening South Bay view is a navigation default in the absence of published locations.

Paint terrain first, then the scientific surface, then geographic linework, source and station marks, and labels. Reserve screen space for selected marks before placing town names. The night palette changes terrain and label contrast while preserving each mark’s meaning. The analysis toolbar owns zoom, fit and layer controls. The map edge holds the distance scale and a key for the displayed field.

A published regular grid draws **one value per native cell**. Missing or unsupported cells leave the base visible. Edges are optional and follow the actual rows and columns. The opacity control changes only compositing. Numerical inspection uses the original value and grid. Reported point intensities use their own ordinal scale. Preserve the distinction between an epicentre, an estimate at a cell, and an observation at a station.

## Symbols and station inspection

![Native station symbols with coverage, age and selection states](../assets/brand/station-symbols.svg)

| Mark | Geometry and meaning |
| --- | --- |
| Station | Upright 10-point triangle with a contrasting casing. An outline represents known location with unknown sample coverage. |
| Samples present | Solid triangle when the offered components all have samples at the selected time. |
| Partial or missing | A half fill identifies partial coverage. An interior horizontal bar identifies a known gap on every offered component. Missing viewport information remains unknown. |
| Stale receipt | Small clock beside the station. This uses acquisition freshness and remains independent of sample coverage. |
| Selection | Four open corner brackets. Preserve the mark and its data state inside them. |
| External origin | Hollow diamond with a centre dot and the catalog authority. |
| Local source and observed motion | Use a source target for the published origin and a station-anchored measurement mark for observed motion. Show quantity, units, time and source on inspection. |

Station marks retain their screen size as the map zooms. Hover opens a short, geographically anchored component preview. Clicking pins it and exposes **Station array**, **Waveforms**, and **Inspect**. Inspect opens the exact instrument record and its original channel identities. Published motion observations have their own links from that record. When coordinates are absent or inconsistent the instrument remains accessible through the register. When the backend has no raw samples the preview shows an explicit empty state.

## Waveforms, alerts and time

Order named vertical, north and east components consistently. Preserve numbered and nonstandard channel identities. Min/max envelopes keep the extremes of the returned raw counts. A reduced envelope fills its original, equal-time bins up to each reported gap. Earlier payloads without bin geometry retain their timestamped extrema. Use a continuous stroke only across observed coverage. A gap breaks the trace. The cursor is a thin warm line. Independent lane scales carry numerical bounds and units. Amplitude ranges sit in each channel header, outside its sample area. A station column has a geographic locator, common UTC limits, and its own gutter. Pagination appears when the next group of stations is available. Each view identifies its time basis. Sample UTC, replay elapsed time and host receipt time must remain distinguishable.

Alert severity, revisions, cancellation, expiry, and feed degradation carry text as well as color. Catalog origins use their own mark and authority label. The Alerts workspace offers an isolated display preview for issue, update, cancellation, expiry and disconnection. Live-shadow views identify unqualified clocks. Where delivery or a result is unavailable, the corresponding surface remains reachable and explains its state in one line.

## Controls and typography

Use Inter for commands, titles and place names, and JetBrains Mono for channel IDs, time, counts and model identifiers. Target 13 logical points for controls, 11–12 for instrument labels, and 18–20 for the watch headline. A desktop tool target is about 26 × 24 logical points. Dividers, rows and axes align to the same pane edges. A 1–1.5 point stroke describes a mark and a separate outline indicates keyboard focus.

Use native window chrome, compact command strips, resizable docks and property rows. Linked station traces open below the analysis map, or beside it on wider windows. The workspace chooser and Tools keep secondary commands off the canvas. Dense records get a selector or disclosure before detail. Names stay in their authored case. Commands say what they do. Place explanations beside the unavailable result or in the source details.

### Palette in the running client

| Role | Day | Night |
| --- | --- | --- |
| Workspace background | #F7F8F2 | #141F21 |
| Panel | #E7ECE6 | #1D2A2C |
| Primary text | #20352E | #E8EFE7 |
| Control accent | #1B5B59 | #9DD7C0 |
| Station triangle | #1A534C | #A2DDC7 |
| Vertical / north / east traces | #2D4F7F / #266B63 / #815133 | #92D6C5 / #E8B388 / #98B7E0 |

### Decisions from the sketches

The Watch study supplies the opening composition and the lower-left card. Traces on the Ground supplies the station-anchored preview. One selected instrument opens at a time, with space around its mark and a short leader to the trace panel. Station Array supplies the synchronized columns, geographic locators and instrument register. The survey and field-sheet studies contribute the two placements for linked map traces. Both arrangements use the same selection and original sample window.

The implementation gives zoom, fit and replay their own edge controls in the expanded view. Geographic coordinates, native cell boundaries and amplitude scales each have a separate purpose. Amplitude limits sit above their traces in Station Array and field keys sit below the analysis map. Public cartography stays visible beyond a product’s native support.

## Identity

The mark contains three aligned, independent traces with one shared onset. Reuse its paths at every size. The mark sits in the alert card and command strip. The full wordmark is for the application identity, documentation and exports. Use a single high-contrast ink, leave at least one stroke group of clear space, and keep intensity and alert colors available for data. The platform icon is rasterized from the vector at the operating-system boundary. The wordmark’s letters are outlined and require no installed font.

[Vector mark](../assets/brand/mark.svg) · [Outlined wordmark](../assets/brand/wordmark.svg) · [Application icon](../assets/brand/app-icon.svg) · [Vector instrument controls](../assets/brand/controls.svg) · [Cartographic sources](../assets/map-context/operator/README.md)

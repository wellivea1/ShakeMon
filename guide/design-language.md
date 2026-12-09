# ShakeMon desktop design language

![ShakeMon vector wordmark](../assets/brand/wordmark.svg)

The personal layout must work as a complete monitoring view. A person can remain on the map through a decision update, a loss of connection and recovery. Station explorer and Network monitor make the contributing station data and event history inspectable. [Parity acceptance criteria](operator-parity.md#how-to-test-the-milestone)

On first launch, geography fills the client area. One card at the lower left identifies the source, the connection or alert state, and the **Details** command. A disconnected service reads **Alert status unavailable**. In live mode the card distinguishes preparation, connection, delayed readings, usable shaking data and alert readiness. When monitoring is ready, it shows **No shaking alert** until a shaking alert takes over the window.
A recorded assessment can show **Shaking below alert level in replay** for the exact selected site,
profile and replay cut. A current site alert or an explicit preview replaces the quiet card with a single full-width top band. Ending the alert or its preview restores the card. The band gives the admitted timing range, shaking evidence and decision revision when available. A sample carries its own label. Keep urgency colors on the band and use the window palette for the quiet state.

## First launch and startup layout

The setup sheet opens over the real map, at the upper right. A personal user can choose **Use map + alert now** and finish in one click. For a different layout, select a row, choose **Continue**, review the arrangement and choose **Save and open**.

**Set up monitoring…** opens the regional feed, private location, display preview and status settings. The step name and position share one line. Keep the footer visible above the map card on compact windows. Use standard window controls, a single accent-filled primary action and aligned property rows. Provider terms, metadata, attribution and a copyable address belong beside the feed. The feed preference and the current receipt state are separate values.

![Native first launch at 640 × 420. The three starting layouts sit above the separate alert card.](images/first-launch.png)

| Starting layout | What opens | How to find more |
| --- | --- | --- |
| **Map + alert** · Personal | A full-window map with station markers, available events and shaking, and one alert card at the lower left. The command strip, trace dock and inspectors start closed. | **Details** shows the local service, data source, in-app output and any local presentations. The user can preview the card here. The **Map** tab controls the layers and opens Station coverage. **Workspaces** opens the full workspace directory. |
| **Station explorer** · Citizen scientist | **Station array** gives synchronized traces most of the width. The station list sits to the left on wide windows. Narrow windows give the available space to traces. | Change the time window or component in the array, choose a station, or follow a channel into **Waveforms**. A session without waveform channels offers **Open recording…** when the service accepts recordings. |
| **Network monitor** · Professional | The analysis **Map** opens with linked station traces. With at least 900 logical points of map-pane width the trace dock sits beside the map. It moves below on narrower maps and yields to the map when the pane is too short. | Inspect a station, open an original field from **Events**, or use the workspace chooser. When a source publishes observations alone, the dock lists those readings. Open the property inspector when its detail is needed. |

The two analytical layouts let the user choose any workspace as home, including **Map + alert**. Choosing **Map** also exposes the starting trace-dock placement. A layout diagram on the review step follows those choices. The service connection and data source shown below it come from the running client. A personal display test is explicitly labelled and ends in place.

At the 640 × 420 minimum, the sheet uses the available width and divides long content into pages. The title, current task and primary action stay in view. **Tab** and **Shift+Tab** stay within the setup controls until the sheet closes. An active local alert dismisses an untouched first-run sheet. **Close** and **Esc** discard the draft. On later launches the app opens the saved home directly. Visiting another workspace is temporary. In the map card use **Details → Startup layout…** to change the choice. Expanded workspaces provide the same command under **Tools**.

The startup preference belongs to the local OS user. It contains the selected layout, workspace and dock placement. Alert policy, delivery, provider connections and scientific configuration remain service responsibilities.

The [Windows GUI installer and personal test setup](windows-gui-installer.md) extends this composition to the region, local site and feed readiness steps. It reuses the first-run sheet over the map and the single Watch card.

## Coverage, providers and map selection

**Station coverage** opens from the map menu and the monitoring setup. It answers two questions together. Which stations does the user want, and which services can supply their data? Keep the offline recording command separate from the subscription choice. The existing starting layouts all use the same saved coverage.

### Window and tabs

Use a single native sheet on the map canvas. The heading shares a baseline with Close. Below it, **Presets**, **Custom** and **Map** occupy a single tab strip. The selected tab has a short two-point accent rule and stronger text. Hover changes the surface tone. Keyboard focus has an outline distinguishable from selection. The tabs use the paper and night surfaces, Inter labels and the same fine dividers as the station array. Arrow keys move between focused tabs. Tab continues into the active view.

Keep the tab origin fixed when switching views. The preset list uses up to 560 logical points of width, the station table up to 760 and the map up to 860. All three contract to the available width. Keep a twelve-point interior margin and one quiet rule above the footer. The footer shows the selected station and provider counts, **Cancel**, and one accent **Apply coverage** button. Changes remain a draft while switching tabs. Applying zero live stations is a deliberate way to pause a feed. Cancellation restores the last applied selection.

Use the space beside the lower-left map card on large windows. At compact sizes give the controls the full usable width and reflow the rows. An active alert retains its full-width band. If an alert leaves insufficient room to edit, keep the draft and return to it after the user dismisses the sheet or the alert ends. Every overlay control must be reachable by keyboard at 640 × 420. Paginate long station, provider, search and detail lists using the measured row capacity. Resizing or filtering keeps the page index valid and reveals the focused row.

### Lists and provider hierarchy

Each preset has a disclosure control, a region name and a station count. Expand it to reveal indented provider rows. A checkbox selects the provider's stations in that preset. Mixed selection uses a horizontal dash. An unchecked provider releases that provider's stations from the draft. The row label and checkbox share an activation target. Keep the disclosure target separate so inspecting the provider list preserves the selection. Give each row a 23-point minimum height, roughly 28 points including spacing, and indent the provider checkbox one additional disclosure gutter. Align selected and available counts under a named column.

The Custom tab places a search field above the station list. Each station row has a checkbox, a monospaced network and station code, and the provider name. Give the station identity a fixed column and let the descriptive label use remaining width. Distinguish a provider's inventory from a current waveform receipt. A catalog-only station is available to plan and inspect. Label its runtime capability explicitly before applying. Keep instrument metadata sources distinct from waveform providers.

![Metropolitan France expanded in the native selector. Epos-France is checked, EarthScope is unchecked, and the parent shows mixed selection.](images/station-coverage-providers.webp)

### Drawing on the selector map

Use the atlas coastline and water palette and the existing station triangle. Selected stations have a strong accent outline and an inner mark. Keep unselected stations visible in low contrast. At world scale group nearby symbols into small counted circles. A triangle represents one station source. Selecting a counted circle in Pan zooms to its stations. Selection always resolves to the underlying station coordinates and provider identities.

**Pan**, **Box** and **Polygon** share one tool row. Drag a box between two corners. In Polygon, click vertices and use **Finish** or Enter to close the ring. Backspace removes the last vertex. Escape cancels an unfinished shape before it can dismiss the window. Show the working boundary with a thin accent stroke and translucent fill. **Add** and **Remove** change the draft. Undo reverses the last station edit. A crossing of the date line follows the displayed map. The list offers a keyboard equivalent for every station a drawing can select.

![A polygon being drawn over the western United States. Numbered circles group station sources and single triangles mark individual sources.](images/station-coverage-map.webp)

## Workspace model

| Workspace | Primary task | Interaction |
| --- | --- | --- |
| Map + alert | Watch geography and local alert state | Details reveals local status, optional workspaces and map layers. Closing Details restores the map. |
| Map | Inspect geographic evidence | Pan the canvas, zoom at the pointer, or fit published geography. Inspect a native cell, a reported station, or an explicitly selected site. |
| Station array | Compare station components | Select an instrument in the resizable station list. Read up to three station columns against one time window. The component selector and time window apply to the visible columns together. |
| Waveforms | Inspect individual raw traces and phase evidence | Select a channel, inspect its returned range and units, and follow the shared replay cursor. Live input uses its retained sample window and separate receipt status. |
| Stations | Find an instrument or observation | Filter the register, locate a positioned instrument, compare its channels, or inspect an original motion observation. |
| Events and Products | Examine a source revision or published field | Select the record and open its original linked field. Keep source prediction, observed motion, and intensity conversion separately identifiable. |
| Alerts | Review local presentations and recorded decisions | Current state, revision, withdrawal and acknowledgement retain the producer’s identity. Presentation acknowledgement changes the local view. |
| Sites and Lineage | Inspect private site assessments and product origins | Coordinates require explicit disclosure. Show the producing source, model, parent and revision for each record. |

Every expanded workspace offers a direct return to **Map + alert**. The workspace selector, optional property pane, and edge-docked transport occupy consistent positions. A geographic selection survives switching to station analysis. A new recording clears the previous recording’s pin and inspection cursor.

## Cartography

Relief establishes orientation behind the scientific layers. The native map filters the geographic relief at the physical display resolution. At regional and closer zooms, shorelines, lakes and islands follow geographic polygons. Finer relief is packaged for the western US, Southern California and the South Bay, metropolitan and southeastern France, Japan and Ogasawara. Beyond useful source detail the relief contrast tapers. Roads, places, stations, native intensity cells and water stay registered to the same camera. The opening South Bay view is a navigation default in the absence of published locations. [Sources and resolution](../assets/map-context/operator/README.md)

Paint terrain first, then the scientific surface, then geographic linework, source and station marks, and labels. Reserve screen space for selected marks before placing town names. The night palette changes terrain and label contrast while preserving each mark’s meaning. The analysis toolbar owns zoom, fit and layer controls. The map edge holds the distance scale and a key for the displayed field.

A solid cyan P line and a dashed violet S line show where the published phase arrival time equals the replay clock. When the field and replay clock are available, the analysis map labels each enabled front separately from the shaded shaking field. A finite source can give strongly elongated near-fault shaking and almost circular first arrivals in a uniform velocity model.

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
| Saved location | Cased circular pin and a separate label on the active palette's map background color. The label shifts left near the right edge. |
| External origin | Hollow diamond with a centre dot and the catalog authority. |
| Local source and observed motion | Use a source target for the published origin and a station-anchored measurement mark for observed motion. Show quantity, units, time and source on inspection. |

Station marks retain their screen size as the map zooms. Hover opens a short, geographically anchored component preview. Clicking pins it and exposes **Station array**, **Waveforms**, and **Inspect**. Inspect opens the exact instrument record and its original channel identities. Published motion observations have their own links from that record. When coordinates are absent or inconsistent the instrument remains accessible through the register. When the backend has no raw samples the preview shows an explicit empty state.

## Waveforms, alerts and time

Order named vertical, north and east components consistently. Preserve numbered and nonstandard channel identities. Min/max envelopes keep the extremes of the returned raw counts. A reduced envelope fills its original, equal-time bins up to each reported gap. Earlier payloads without bin geometry retain their timestamped extrema. Use a continuous stroke only across observed coverage. A gap breaks the trace. The cursor is a thin warm line. Independent lane scales carry numerical bounds and units. Amplitude ranges sit in each channel header, outside its sample area. A station column has a geographic locator, common UTC limits, and its own gutter. Pagination appears when the next group of stations is available. Each view identifies its time basis. Sample UTC, replay elapsed time and host receipt time must remain distinguishable.

Alert severity, revisions, cancellation, expiry, and feed degradation carry text as well as color. Catalog origins use their own mark and authority label. The Alerts workspace offers an isolated display preview for issue, update, cancellation, expiry and disconnection. Live-shadow views identify unqualified clocks. Where delivery or a result is unavailable, the corresponding surface remains reachable and explains its state in one line.

![Native display test at 640 × 420. The top band identifies a simulated alert and its timing and intensity ranges.](images/watch-alert-preview.png)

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

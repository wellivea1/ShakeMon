# Reading the data

[Guides](README.md) · [Historical replay →](historical-replay.md)

ShakeMon exposes the basis of a result so you can decide what it actually tells
you. Start with the mode, then the value's units, inputs, time and qualifications.

## Three ways to explore

| Mode | Where the input comes from | What you can learn from it |
| --- | --- | --- |
| **Authored demo** | Project-created examples | How the app presents controls, products and changing state. It is not a real earthquake record. |
| **Historical replay** | Permitted local waveform files, metadata and any explicitly declared external references | How the selected development pipeline behaves on those inputs. Historical playback does not measure live transport latency. |
| **Development live shadow** | An explicitly configured station service. Depending on the run it can receive a finite provider capture or replay retained station traffic through a local transport. | Read the run provenance to identify the actual input and receipt clock. A live-shadow window alone establishes neither a live provider connection nor warning lead time. |

An external phase reference can be useful for development without being a pick
made by ShakeMon. Retrospective availability schedules are not captured arrival
times. A stored private dataset is not automatically an untouched evaluation set.

## A small vocabulary

| Term | Meaning here |
| --- | --- |
| **Waveform** | A time series from a specific channel. Its original units and metadata matter. |
| **Station observation** | A measurement from an admitted station/component group over a declared window. |
| **Candidate / pick** | A possible signal onset or phase assessment. It does not by itself establish an earthquake. |
| **Source estimate** | A development model's estimate of an event's origin and location from supported inputs. |
| **PGA / PGV** | Peak ground acceleration / velocity over the product's stated window and processing basis. |
| **MMI** | Modified Mercalli intensity. Development conversions from PGA and PGV are model-derived, separate estimates. |
| **Direct-motion field** | A development spatial envelope derived from station motion, independent of source association. |
| **Source prediction** | A conditional ground-motion scenario based on a source and model assumptions. |
| **Revision** | A later version of the same product identity. Distinct products can describe different hypotheses or tracks. |
| **Lease / expiry** | A declared limit on a product's current validity, not a promise about when shaking will arrive. |
| **Lineage** | The original data, configuration, model and product identities behind a result. |

## Missing is not zero

| What you see | How to read it |
| --- | --- |
| A numeric zero | The product reports an observed or computed zero under its declared basis. |
| Unavailable / missing input | A required measurement or supported input is absent. Do not substitute zero. |
| Conversion warm-up | A causal conversion has not accumulated enough valid history. |
| Withheld / expired | The retained product is not currently displayable under its validity or health rules. |
| Unknown uncertainty or clock accuracy | A required qualification has not been established; it is not a narrow error bar. |

Read the specific backend reason as well as the short label. Gaps, ambiguous
metadata, clipping, unsupported response paths and loss can have different
consequences.

## Keep the scientific tracks separate

Station processing comes first for both alerting and intensity estimation. Check channel identity, instrument response, original units, continuity and freshness before reading a physical value. A recorded trace may still be useful when motion at that station is unavailable. [Station inputs and direct motion](reference/station-motion.md) · [Desktop parity](operator-parity.md)

Direct station motion does not require an associated source. A source estimate
does not fill a missing station measurement. A point observation does not supply
spatial field support merely because it has a map position.

The current physical station observer uses finite **0.5–20 Hz** development
windows. Native and converted measures retain different methods and delays.
Development MMI from PGA and MMI from PGV remain separate; conversion scatter is
not total uncertainty. These are not finalized JMA intensity or damage products.

See the [station-motion](reference/station-motion.md) and
[source-model](reference/source-models.md) references for exact assumptions.

## Clocks answer different questions

| Clock or boundary | The question it describes |
| --- | --- |
| Sample UTC | When the instrument reports that samples were taken |
| Host receipt UTC | When the receiving host reports obtaining data |
| Process-monotonic time | Elapsed time on one process timeline |
| Backend publication | When a prepared state message enters the local writer boundary |
| Client validation / rendering | Later stages in receiving and presenting that message |

These are not interchangeable. Process-monotonic readings from different
processes cannot simply be subtracted. Cross-process one-way delivery stays
unavailable until endpoint clocks and their uncertainty are qualified.

An arrival band currently expresses declared model sensitivity conditional on
its source; it does not include every source, clock or site uncertainty. Treat it
as a conditional reference, not an exact or guaranteed countdown.

## What the project can claim today

Component tests, synthetic faults, historical replay and bounded development
captures support their named engineering or research checks. They do not by
themselves establish detection accuracy, reliable warning time, provider
availability or operational equivalence to an official warning system.

ShakeMon remains experimental. Automated protective action is disabled, and
official earthquake alerts remain the primary source where available.

# Station motion and derived development products

[Guides](../README.md) · [Historical replay](../historical-replay.md) ·
[Reading the data](../reading-the-data.md)

These opt-in historical-session features start with admitted physical waveform
frames. Original units, valid windows, input identities, delay and unavailable
states remain part of every result.

| Feature | Descriptor setting | Result |
| --- | --- | --- |
| Physical station motion | `station_motion_development: {}` | Finite-window PGA/PGV, independent of source association |
| Later station review | `post_event_review_development: true` inside motion settings | Review-only maxima after the session |
| Development intensity conversion | `mmi_development: true` inside motion settings | Separate MMI from PGA and PGV |
| Local spatial envelope | `direct_nowcast` inside motion settings | A source-independent development grid |
| Development local magnitude | `local_magnitude_development: true`, with a source configuration | Source-conditioned ML on its declared regional basis |

> [!NOTE]
> These settings require the declared session schema and processing profile.
> Snippets are fields to add to a complete descriptor, not standalone session
> files. Omitted options keep their documented default behavior.

## Enable finite-window station motion

Schema 6 also accepts `station_motion_development: {}` with explicit compensated
development station processing. It requires no picks or source configuration.
The Rust observer reports absolute Z/N/E peaks and peaks of simultaneous
horizontal/three-component vector norms over each finite valid window. These
are 0.5–20 Hz development measurements, with no broadband/strong-motion-grade,
intensity, interpolation or warning claim. Original units, metadata, health,
available UTC, valid computation-grid interval and unknown source-clock accuracy
remain visible. The released station-observation /1 reader remains unchanged;
/2 distinguishes observed zero, unavailable measurement and unknown uncertainty.
Station positions use the original admitted metadata even when physical motion
is unavailable. Missing or conflicting contributing positions withhold the map
marker; a position alone never supplies a physical measurement or field support.

### Native and converted measures

Native acceleration supplies PGA and native velocity supplies PGV. Fixed 50 Hz
FIR conversion supplies the other measure: 33-tap differentiation adds 0.32 s
of signal delay; 513-tap zero-DC integration adds 5.12 s. A converted value
requires its full valid history; no unknown integration constant or zero
prehistory is substituted for observations. Basis/phase changes, gaps, overlaps
and unavailable/ineligible amplitude windows reset only the affected group.
Original UTC is retained. Grid age and reported core/conversion/instrument delay
remain separate; this replay models zero motion handoff/compute and supplies no
measured latency. Maximum groups/products and lease expiry are bounded in the
optional configuration; exhaustion refuses the complete session before adoption.
Each station group has stable revisions and explicit renewal/expiry operations.

## Post-event station review

For a separate post-session station inspection, set
`station_motion_development.post_event_review_development: true`. The backend
publishes final review-only PGA/PGV maxima over retained causal windows after the
session and modeled processing finish. It preserves the complete winning original
payloads, times, hashes and missing-data counts, and leaves original science and
policy records unchanged. The [review contract](../../schemas/post-event-station-motion/v1/README.md)
defines this bounded development result and its limits; broader finalized DSP,
spatial impact and JMA processing remain separate work.

## Separate development MMI

For source-independent development MMI inspection, set
`station_motion_development.mmi_development: true` in the schema-6 descriptor.
Omission preserves existing motion behavior and configuration identities. The
Rust producer applies the existing Worden bilinear relation separately to PGA
and PGV, using the maximum absolute canonical horizontal component and explicit
SI-to-centimeter conversion. Original motion revisions, native/converted methods,
valid windows, delays, quality and coefficient identities remain inspectable.
Zero horizontal amplitude, unavailable history and known clipping have explicit
unavailable conversions. Range clamps are reported. Published conversion scatter
is relation scatter only; total uncertainty and applicability to these short
0.5–20 Hz windows remain unknown. This is causal conversion inspection, with no
fusion, spatial field, finalized JMA, damage, warning or measured-latency claim.
The derived products renew and expire alongside their motion inputs; complete-run
limits count both products before adoption. Released observation readers remain.

## Local direct-motion fields

For an independent spatial development envelope, add an explicit
`station_motion_development.direct_nowcast` object in schema 6. For example:

```json
{
  "grid": {
    "grid_id": "development-local-envelope",
    "crs": "EPSG:4326",
    "min_latitude_deg": 33.5,
    "max_latitude_deg": 36.5,
    "min_longitude_deg": -119,
    "max_longitude_deg": -114.5,
    "rows": 4,
    "columns": 4
  },
  "radius_km": 60,
  "decay_exponent": 1.2,
  "extrapolation_radius_km": 20,
  "maximum_data_age_nanos": 10000000000
}
```

These example parameters are authored development choices. At each cell, the
Rust producer takes the maximum eligible horizontal station amplitude times
`max(surface_distance_km, 1)^(-decay_exponent)` inside the declared radius.
PGA and PGV stay separate; source association is unnecessary. The /1 direct
motion product preserves missing support, supported zero, winning/contributing
inputs, original motion revisions and payload hashes, oldest contributing sample
age, clipping assessment and unknown spatial/total uncertainty. Multiple eligible
instrument groups at one station are withheld. Overlapping windows and nearby
stations remain correlated; no independent weighting is implied.

The backend coalesces simultaneous input changes, revises at sample-age deadlines,
renews while input leases remain and expires explicitly. The console renders the
actual field and exposes original inputs, parameters and cell diagnostics.
Optional MMI uses the existing relation on each attenuated envelope separately;
its scatter is conversion-only and total MMI uncertainty is unknown. The local
operator is not JMA PLUM, calibrated spatial prediction, site amplification,
source fusion, damage prediction or warning policy. Grid age is based on reported
sample UTC; source-clock accuracy and measured latency remain unknown.
Omission preserves existing behavior and configuration identities. Limits are
128 inputs, 1,024 cells, declared age 1–600 s, radius 1–200 km, exponent 0–4,
50 million preparation comparisons and a 120 s offline preparation deadline; the existing
complete-run product cap also applies. Exhaustion refuses adoption of the run.

## Development local magnitude

For waveform-based development local magnitude, set
`station_motion_development.local_magnitude_development: true` in schema 6,
with an existing external or system source configuration. The Rust consumer
uses causal simulated Wood–Anderson horizontal trace amplitudes from the actual
admitted physical waveform inputs. It applies the Hutton/Boore Southern California
relation without station corrections, at 10–700 hypocentral kilometres and
within the declared 32–36.5 N, 121–114 W, 0–20 km request box. This box does not
establish calibrated coverage. The original development ML scale stays visible;
no Mw conversion or known total uncertainty is supplied.

Each source revision exposes per-site/component support, source-conditioned
windows, original motion provenance, clipping and availability in the console.
Overlapping windows remain correlated evidence. Known clipping, stale input,
missing valid history, unknown timing alignment and ambiguous instruments are
withheld. Magnitude-only updates preserve the source lease. The finite causal
filter and admitted band are explicitly limited; magnitude accuracy, saturation,
credible lower bounds, calibration and warning qualification remain open.
Omitting the flag preserves existing configuration identities and behavior.

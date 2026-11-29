# Development source and prediction models

[Guides](../README.md) · [Historical replay](../historical-replay.md) ·
[Station motion](station-motion.md)

Use these optional paths to inspect development source hypotheses and conditional
model scenarios. Direct station motion remains independent of source association.

| Input / product | Meaning |
| --- | --- |
| External phase references | Retrospective provider observations, not system-made picks |
| System phase picks | Original unselected station products with their own publication clocks |
| Source estimate | A bounded development fit at declared depths |
| Arrival field | Declared velocity sensitivity conditional on that source |
| Source ground motion / MMI | A reference scenario with its own model, component basis and uncertainty limits |

> [!IMPORTANT]
> The configuration examples below are authored development choices. They do not
> select a regional model, calibrate uncertainty or enable warning delivery.
> JSON examples show fields to add to an existing permitted session/configuration;
> they are not complete historical-session descriptors.

## Choose a development search strategy

The default `coarse_consensus_v1` strategy refines only after a coarse grid point
passes consensus. A valid source between coarse points can therefore remain
undiscovered even when a finer search would satisfy the same acceptance rules.

To explore that case, set this field **inside the existing `fitting` object**:

```json
{
  "search_strategy": "refine_seed_beam_v1"
}
```

This opt-in strategy keeps at most four promising exploratory positions and
refines them within the existing round, evaluation and deadline limits. An
exploratory position is never a published hypothesis: the original distinct-
station, residual and distance tests still decide acceptance. Exhausted work
refuses the complete result rather than publishing a partially searched answer.

The option reaches the existing historical external-phase, historical system-pick
and finite live source consumers. Omitting it preserves the legacy algorithm,
serialized configuration and interpreted configuration hash. Selecting the new
strategy produces different configuration authority; older readers reject an
explicit strategy field they do not understand.

The bounded search is a heuristic, not exhaustive coverage. An authored off-grid
case demonstrates the repaired search behavior; it does not establish natural-
event accuracy, false-event rates, calibration or an operational model choice.

The `revalidate_previous_fits_v1` strategy also compares the locator's own
active fits with fresh search results. At each previous position it recomputes
origin and residuals from currently available observations and requires enough
originally assigned stations to fit again. It then checks for compatible new
arrivals at that position. Both candidates compete under the same support and
residual ranking and use the shared work budget. The event lifecycle and
geometry checks still apply to the winning result.

## Search declared depth candidates

The `fitting` object can specify `additional_depths_km` alongside
`fixed_depth_km`. Both the primary depth and each additional depth receive
the configured horizontal search and refinement. Use up to eight unique
depths in the inclusive 0–80 km range. The existing residual and station
requirements apply at every depth. The locator ranks completed fits by
station support, assigned observations and residual RMS. Equal fits favor
the primary depth and then the order in the configuration.

The evaluation limit and deadline cover the entire search across depths and
hypotheses. A budget refusal withholds the whole result. The configuration
pin identifies the declared depth list. A nominated depth is conditional on
that list and the velocity model. Calibrated depth uncertainty is unavailable.
Omit `additional_depths_km` to use the original single depth.

## Fit sources from external phases

Historical-session schema 4 adds an optional `source_development` configuration.
It fits available exact `P`/`S` onsets against StationXML receiver geometry, without
using provider event grouping, source coordinates, quality scores or catalogue
parameters as inferred answers. Availability is onset plus the declared delay;
this is a retrospective modeled schedule, not captured latency. The bounded
constant-velocity search maximizes distinct station support, then observation
support, then minimizes residual RMS. Depth comes from the declared candidates. Probabilities, calibrated
origin/location coverage and magnitude are unavailable. Poor station geometry or
a fit at the search boundary retains a tentative source without arrival fields.

Set the following object on a permitted schema-4 descriptor, then open that
descriptor with the existing historical session action. These values are an
authored development example, not a selected Southern California model:

```json
{
  "source_development": {
    "fitting": {
      "model": {
        "model_id": "uncalibrated-constant-development/1",
        "p_velocity_km_s": 6,
        "s_velocity_km_s": 3.5,
        "fractional_uncertainty": 0.1
      },
      "grid": {
        "grid_id": "development-scope",
        "crs": "EPSG:4326",
        "min_latitude_deg": 34.5,
        "max_latitude_deg": 35.5,
        "min_longitude_deg": -118.5,
        "max_longitude_deg": -117.5,
        "rows": 21,
        "columns": 21
      },
      "fixed_depth_km": 10,
      "residual_tolerance_s": 0.3,
      "minimum_stations": 4,
      "maximum_hypotheses": 4,
      "maximum_observations": 64,
      "maximum_distance_km": 200,
      "refinement_rounds": 3,
      "maximum_evaluations": 2000000
    },
    "availability_delay_nanos": 200000000,
    "observation_window_nanos": 30000000000,
    "event_lease_nanos": 10000000000,
    "maximum_updates": 64,
    "maximum_total_evaluations": 20000000
  }
}
```

Source schema 2 preserves unknown origin/location uncertainty as null; the schema-1
reader remains. Arrival bands show only declared velocity sensitivity conditional
on the point estimate, excluding source and clock uncertainty. They establish no
calibrated arrival coverage or warning countdown. The producer records original
phase, metadata snapshot/epoch and interpreted configuration identities. Work,
observation, event-owner or preparation-deadline exhaustion refuses the complete
session before adoption. No source is inferred with fewer than four distinct
supported stations. Regional calibration, natural multi-station accuracy,
global fallback and qualified system detection remain open.

## Fit sources from system picks

Historical-session schema 6 additionally accepts `system_source_development`.
Put the same fitting/retention/work configuration under its `source` field,
with `availability_delay_nanos` set to zero, and explicitly select compensated
development station processing. Its `indeterminate_phase` is `exclude` by default;
`assume_p` permits conditional P interpretation while retaining the original
indeterminate assessment. S assessments always remain S. Source availability
follows the original pick publication clock and requires the earlier candidate
and exact contributing metadata epochs. This consumer accepts the current
immutable unselected station products; it establishes no picking accuracy.

External and system source configurations can coexist as separate tracks with
distinct producer/identities and input provenance. The same bounded Rust fitter,
lifecycle and publisher serve both. The console shows the track basis and phase
assumptions; unknown calibrated coverage and conditional arrival limits remain.
Omitting the new configuration preserves schemas 1–5 behavior. Calibrated magnitude,
regional calibration and operational qualification remain open.

## Inspect conditional ground-motion scenarios

An optional `ground_motion` inside either historical source configuration enables
named original Boore–Atkinson (2008) reference scenarios for PGA, PGV and up to
three published SA periods. It requires an explicit WNA active-crust region, fault style, `point_surface_projection_scenario` distance basis and labelled uniform `reference_site` Vs30 scenario.

Omit `ground_motion.grid` to compute the full model footprint for each located, eligible source. On every revision the backend encloses the spherical footprint around the current epicentre, adds a margin where the regional coordinate system permits, and evaluates a 15 × 15 native grid. This includes the epicentre and fits the released 256-cell budget. A supplied `ground_motion.grid` requests the original fixed spatial scenario. The location-search grid remains independent. Example model request:

```json
{
  "model_id": "boore-atkinson-2008-original-usgs-reference/1",
  "region": "western_north_america_active_shallow_crust",
  "fault_style": "unspecified",
  "distance_basis": "point_surface_projection_scenario",
  "reference_site": { "vs30_mps": 760.0, "label": "uniform reference rock scenario" },
  "selected_sa_periods_s": []
}
```

For the admitted point scenario, the original model accepts Mw 5–8, a surface-projection distance below 200 km and Vs30 from 180 to below 1300 m/s. Earthquake magnitude changes the predicted amplitudes throughout that footprint. Local ML, lower bounds, unsupported geometry and withdrawn sources yield unavailable cells. The source estimates available from the current waveform pipeline do not provide Mw for this model. The regional grid profile cannot wrap the antimeridian or represent a pole-spanning footprint. The native regional camera supports latitudes through 85°.

Prediction children retain the original source revision,
payload hash, lease and cancellation; the console shows native-grid medians,
conditional model scatter and unknown total uncertainty. SA remains available
in textual inspection. These whole-event GMRotI50 scenarios are separate from
finite-window observed motion; the model and site response are unselected and
uncalibrated. The released grid/1 reader remains available. See the exact fields and serialized
parameter names in [FieldConfig](../../crates/eew-products/src/source_prediction.rs).

Each painted cell represents its centre. Near the model boundary, a painted
cell can cover coordinates outside the model's distance limit. For a saved
site, **Sites → Motion → Backend nominal-site motion references** evaluates the
saved coordinates and applies the model's pointwise support limits. Both
references use the declared site scenario.

## Inspect separate source MMI

For conditional source MMI inspection, add an optional `intensity` alongside
`ground_motion` in the same source configuration:

```json
{
  "intensity": {
    "component_model_id": "boore-kishida2017-gmroti50-to-larger-horizontal/1",
    "gmice_model_id": "worden2012-california-bilinear-no-residuals/1",
    "region": "california",
    "distance_basis": "point_hypocentral_rupture_scenario"
  }
}
```

Each original PGA/PGV prediction supplies a separate child. Boore–Kishida converts
GMRotI50 to the larger horizontal component before the existing Worden relation;
its point-hypocentral rupture-distance scenario is distinct from BA08 Rjb. The
0.01 km reference floor, component scatter, GMICE scatter and MMI clipping are
explicit. The console's conditional source-intensity section inspects native
cells, parent identities, revisions and expiry. Total MMI uncertainty remains
unknown; these conversions at model medians are unselected reference scenarios.
Native ML still cannot supply Mw, unavailable/withdrawn predictions have no MMI,
and neither SA conversion nor PGA/PGV fusion is enabled. See
[FieldConfig](../../crates/eew-products/src/source_intensity.rs).

For optional waveform-based local magnitude, see
[station motion](station-motion.md#development-local-magnitude).
The development ML value does not become Mw merely because a downstream model
requires Mw.

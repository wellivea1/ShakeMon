/**
 * Typed access to the frozen deterministic scenario.
 *
 * The client consumes the same contract the Rust core emits. It deliberately
 * holds no scientific model of its own: every value shown here is read from a
 * product, never recomputed, so the UI cannot invent a result.
 */
import raw from "./scenario.json";

export type ProductKind =
  | "source_prediction"
  | "direct_observed_nowcast"
  | "observation_updated"
  | "fused"
  | "finalized_reference";

export type Phase = "P" | "S";

export type Grid = {
  grid_id: string;
  crs: string;
  min_latitude_deg: number;
  max_latitude_deg: number;
  min_longitude_deg: number;
  max_longitude_deg: number;
  rows: number;
  columns: number;
  row_order: string;
  column_order: string;
};

export type ArrivalField = {
  product_id: string;
  source_revision_id: string;
  phase: Phase;
  source_representation: string;
  grid: Grid;
  earliest_s: number[];
  nominal_s: number[];
  latest_s: number[];
  controlling_patch_id: (string | null)[];
  extrapolated: boolean[];
};

export type GroundMotionGrid = {
  product_id: string;
  product_kind: ProductKind;
  measure: string;
  units: string;
  source_revision_id: string | null;
  grid: Grid;
  values: number[];
  sigma_ln: number[];
  support_count: number[];
  nearest_observation_km: (number | null)[];
  data_age_s: number[];
  extrapolated: boolean[];
  model_id: string;
  qualification: string;
};

export type SourceRevision = {
  product_id: string;
  revision: number;
  representation: string;
  effective_time_s: number;
  generated_time_s: number;
  hypocenter: { latitude_deg: number; longitude_deg: number; depth_km: number };
  magnitude: number | null;
  magnitude_state: string;
  magnitude_uncertainty: number | null;
  lifecycle: string;
  supersedes_revision: number | null;
  expiry_time_s: number | null;
  horizontal_uncertainty_km: number;
};

export type RupturePatch = {
  patch_id: string;
  latitude_deg: number;
  longitude_deg: number;
  rupture_onset_s: number;
  state: string;
};

export type StationObservation = {
  observation_id: string;
  station_id: string;
  latitude_deg: number;
  longitude_deg: number;
  measure: string;
  units: string;
  value: number;
  data_age_s: number;
  quality: string;
};

export type EventHypothesis = {
  hypothesis_id: string;
  created_time_s: number;
  lifecycle: string;
  revisions: number[];
  cancelled_reason: string | null;
};

export type Scenario = {
  scenario_id: string;
  canonical_sha256: string;
  frozen_elapsed_s: number;
  claim_boundary: {
    experimental: boolean;
    official_warning_source: boolean;
    calibrated_regional_model: boolean;
    attenuation_relation: string;
    statement: string;
  };
  providers: string[];
  stations: { station_id: string; provider: string; latitude_deg: number; longitude_deg: number }[];
  source_revisions: SourceRevision[];
  event_hypotheses: EventHypothesis[];
  rupture_progress: { elapsed_s: number; patches: RupturePatch[] };
  arrival_fields: ArrivalField[];
  station_observations: StationObservation[];
  ground_motion_grids: GroundMotionGrid[];
  intensity_grids: {
    product_id: string;
    derived_from_product_id: string;
    product_kind: ProductKind;
    scale: string;
    basis_measure: string;
    conversion_model: string;
    conversion_sigma: number;
    values: number[];
    grid: Grid;
  }[];
  fault_injection_ledger: { sequence: number; kind: string; packet_id: string }[];
  fault_injection_ledger_sha256: string;
};

export const scenario = raw as unknown as Scenario;

export function arrivalField(phase: Phase, representation: string): ArrivalField | undefined {
  return scenario.arrival_fields.find(
    (field) => field.phase === phase && field.source_representation === representation,
  );
}

export function groundMotionGrid(kind: ProductKind): GroundMotionGrid | undefined {
  return scenario.ground_motion_grids.find((grid) => grid.product_kind === kind);
}

/** Human-readable label for a product kind. Never collapses two kinds into one. */
export const PRODUCT_LABEL: Record<ProductKind, string> = {
  source_prediction: "Source prediction",
  direct_observed_nowcast: "Direct observed nowcast",
  observation_updated: "Observation updated",
  fused: "Conservative envelope",
  finalized_reference: "Finalized reference (review only)",
};

/**
 * The revision in effect at a replay time.
 *
 * A cancelled or expired revision is never returned, so a display cannot keep
 * animating from a source the system has withdrawn.
 */
export function activeRevision(timeSeconds: number): SourceRevision | undefined {
  let current: SourceRevision | undefined;
  for (const revision of scenario.source_revisions) {
    if (revision.effective_time_s > timeSeconds) continue;
    if (revision.lifecycle === "cancelled" || revision.lifecycle === "expired") continue;
    if (revision.expiry_time_s !== null && timeSeconds >= revision.expiry_time_s) continue;
    current = revision;
  }
  return current;
}

/** Replay bounds derived from the products themselves, not hard-coded. */
export function replayBounds(): { min: number; max: number } {
  const field = arrivalField("S", "rectangular_finite_fault");
  const latest = field ? Math.max(...field.latest_s) : scenario.frozen_elapsed_s;
  return { min: 0, max: Math.ceil(latest) };
}

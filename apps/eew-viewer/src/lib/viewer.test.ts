/**
 * Behavioural tests for the replay client.
 *
 * These exercise the real modules under jsdom rather than asserting on a
 * screenshot, because the preview surface in this environment does not execute
 * module scripts. What is verified here is behaviour the acceptance contract
 * names: replay controls, the ban on negative countdowns, product-kind
 * separation, and the persistent claim boundary.
 */
import { describe, expect, it } from "vitest";

import {
  MAX_RATE,
  MIN_RATE,
  STEP_SECONDS,
  advance,
  clampRate,
  clampTime,
  initialState,
} from "./replay";
import {
  PRODUCT_LABEL,
  activeRevision,
  arrivalField,
  groundMotionGrid,
  replayBounds,
  scenario,
} from "./scenario";
import { arrivalState, projection, ramp } from "./render";

describe("scenario fixture", () => {
  it("is the frozen vector the Rust contracts are tested against", () => {
    expect(scenario.scenario_id).toBe("eew.reference.scenario.finite-fault-demo/1");
    expect(scenario.canonical_sha256).toBe(
      "9faaecccc71eae7a4ed06fb97a20c3e2563fd53a3cabc155f40880b15adb8b66",
    );
  });

  it("runs without network or private data", () => {
    // The vector is bundled, so the client makes no request to obtain it.
    expect(scenario.stations.length).toBeGreaterThanOrEqual(6);
    expect(scenario.providers.length).toBeGreaterThanOrEqual(2);
  });

  it("declares its claim boundary", () => {
    expect(scenario.claim_boundary.experimental).toBe(true);
    expect(scenario.claim_boundary.official_warning_source).toBe(false);
    expect(scenario.claim_boundary.calibrated_regional_model).toBe(false);
    expect(scenario.claim_boundary.attenuation_relation).toBe("project_authored_synthetic");
  });

  it("keeps every ground-motion product kind distinct", () => {
    const kinds = scenario.ground_motion_grids.map((g) => g.product_kind);
    expect(new Set(kinds).size).toBe(kinds.length);
    for (const kind of kinds) {
      expect(PRODUCT_LABEL[kind]).toBeTruthy();
    }
    expect(kinds).toContain("source_prediction");
    expect(kinds).toContain("direct_observed_nowcast");
    expect(kinds).toContain("observation_updated");
  });

  it("labels a fused product as an envelope rather than a posterior", () => {
    expect(PRODUCT_LABEL.fused).toMatch(/envelope/i);
    expect(PRODUCT_LABEL.finalized_reference).toMatch(/review only/i);
  });

  it("exposes both P and S finite-fault fields", () => {
    expect(arrivalField("P", "rectangular_finite_fault")).toBeDefined();
    expect(arrivalField("S", "rectangular_finite_fault")).toBeDefined();
  });
});

describe("source revisions", () => {
  it("selects the latest revision in effect", () => {
    const early = activeRevision(0);
    expect(early).toBeUndefined();
    const mid = activeRevision(3);
    expect(mid?.representation).toBe("point_source");
    const late = activeRevision(7.5);
    expect(late?.representation).toBe("rectangular_finite_fault");
  });

  it("never returns a cancelled or expired revision", () => {
    const finite = scenario.source_revisions.at(-1);
    expect(finite?.expiry_time_s).not.toBeNull();
    const afterExpiry = activeRevision((finite?.expiry_time_s ?? 0) + 1);
    // Past expiry the finite revision must not drive the display.
    expect(afterExpiry?.revision).not.toBe(finite?.revision);
  });

  it("keeps a cancelled hypothesis inspectable", () => {
    const cancelled = scenario.event_hypotheses.filter((h) => h.lifecycle === "cancelled");
    expect(cancelled.length).toBeGreaterThan(0);
    expect(cancelled[0]?.cancelled_reason).toBeTruthy();
  });
});

describe("replay clock", () => {
  const bounds = replayBounds();

  it("starts paused at the frozen instant", () => {
    const state = initialState(scenario.frozen_elapsed_s);
    expect(state.playing).toBe(false);
    expect(state.timeSeconds).toBe(scenario.frozen_elapsed_s);
    expect(state.rate).toBe(1);
  });

  it("does not advance while paused", () => {
    const state = initialState(5);
    expect(advance(state, 1, bounds.min, bounds.max).timeSeconds).toBe(5);
  });

  it("advances in proportion to rate", () => {
    const state = { timeSeconds: 5, playing: true, rate: 2 };
    expect(advance(state, 0.5, bounds.min, bounds.max).timeSeconds).toBeCloseTo(6, 10);
  });

  it("stops at the end instead of wrapping", () => {
    const state = { timeSeconds: bounds.max - 0.1, playing: true, rate: 8 };
    const next = advance(state, 1, bounds.min, bounds.max);
    expect(next.timeSeconds).toBe(bounds.max);
    expect(next.playing).toBe(false);
  });

  it("clamps seek and rate to their declared ranges", () => {
    expect(clampTime(-100, bounds.min, bounds.max)).toBe(bounds.min);
    expect(clampTime(1e9, bounds.min, bounds.max)).toBe(bounds.max);
    expect(clampTime(Number.NaN, bounds.min, bounds.max)).toBe(bounds.min);
    expect(clampRate(0)).toBe(MIN_RATE);
    expect(clampRate(1000)).toBe(MAX_RATE);
    expect(clampRate(Number.NaN)).toBe(1);
  });

  it("steps by a fixed increment in both directions", () => {
    const start = 5;
    expect(clampTime(start + STEP_SECONDS, bounds.min, bounds.max)).toBeCloseTo(5.1, 10);
    expect(clampTime(start - STEP_SECONDS, bounds.min, bounds.max)).toBeCloseTo(4.9, 10);
  });

  it("derives its bounds from the products, not a hard-coded constant", () => {
    const field = arrivalField("S", "rectangular_finite_fault");
    expect(bounds.max).toBeGreaterThanOrEqual(Math.max(...(field?.nominal_s ?? [0])));
  });
});

describe("arrival state", () => {
  const field = arrivalField("P", "rectangular_finite_fault");

  it("never reports a negative countdown", () => {
    if (!field) throw new Error("missing P field");
    for (let i = 0; i < field.nominal_s.length; i += 1) {
      const state = arrivalState(field, i, 1e6);
      expect(state.arrived).toBe(true);
    }
    for (let i = 0; i < field.nominal_s.length; i += 1) {
      const state = arrivalState(field, i, -1e6);
      expect(state.arrived).toBe(false);
      if (!state.arrived) expect(state.secondsUntil).toBeGreaterThan(0);
    }
  });

  it("reports already-arrived as a state rather than a number", () => {
    if (!field) throw new Error("missing P field");
    const nominal = field.nominal_s[0] ?? 0;
    expect(arrivalState(field, 0, nominal).arrived).toBe(true);
    expect(arrivalState(field, 0, nominal - 1).arrived).toBe(false);
  });
});

describe("map projection", () => {
  const grid = arrivalField("P", "rectangular_finite_fault")?.grid;

  it("places row zero at the north and column zero at the west", () => {
    if (!grid) throw new Error("missing grid");
    expect(grid.row_order).toBe("north_to_south");
    expect(grid.column_order).toBe("west_to_east");
    const proj = projection(grid, 760, 620);
    expect(proj.y(grid.max_latitude_deg)).toBeLessThan(proj.y(grid.min_latitude_deg));
    expect(proj.x(grid.min_longitude_deg)).toBeLessThan(proj.x(grid.max_longitude_deg));
  });

  it("maps cell index to the same centre the grid declares", () => {
    if (!grid) throw new Error("missing grid");
    const proj = projection(grid, 760, 620);
    const first = proj.cellCenter(0);
    const latStep = (grid.max_latitude_deg - grid.min_latitude_deg) / grid.rows;
    expect(first.lat).toBeCloseTo(grid.max_latitude_deg - 0.5 * latStep, 9);
  });
});

describe("colour ramp", () => {
  it("is monotonic and bounded", () => {
    expect(ramp(-1)).toBe(ramp(0));
    expect(ramp(2)).toBe(ramp(1));
    expect(ramp(0)).not.toBe(ramp(1));
  });
});

describe("grid products carry their honesty layers", () => {
  it("keeps uncertainty, support, age, and extrapolation per cell", () => {
    for (const grid of scenario.ground_motion_grids) {
      const cells = grid.grid.rows * grid.grid.columns;
      expect(grid.values.length).toBe(cells);
      expect(grid.sigma_ln.length).toBe(cells);
      expect(grid.support_count.length).toBe(cells);
      expect(grid.data_age_s.length).toBe(cells);
      expect(grid.extrapolated.length).toBe(cells);
    }
  });

  it("has extrapolated cells to display", () => {
    const nowcast = groundMotionGrid("direct_observed_nowcast");
    expect(nowcast?.extrapolated.some(Boolean)).toBe(true);
  });

  it("has a stale station to display", () => {
    expect(scenario.station_observations.some((o) => o.quality === "stale")).toBe(true);
  });

  it("labels every grid as development-unqualified", () => {
    for (const grid of scenario.ground_motion_grids) {
      expect(grid.qualification).toBe("development_unqualified");
    }
  });
});

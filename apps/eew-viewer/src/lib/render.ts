/**
 * Map rendering.
 *
 * Everything here is presentation. Intersecting the replay clock with a fixed
 * arrival-time field is cosmetic rendering of an existing revision, never a new
 * one, and no scientific value is interpolated: a cell is drawn from the
 * product value or not drawn at all.
 */
import type { ArrivalField, GroundMotionGrid, Grid, RupturePatch, StationObservation } from "./scenario";

export type Layers = {
  rupture: boolean;
  pField: boolean;
  sField: boolean;
  uncertaintyBand: boolean;
  extrapolation: boolean;
  support: boolean;
  dataAge: boolean;
  stations: boolean;
};

const PAD = 38;
export const P_COLOR = "#4fc3f7";
export const S_COLOR = "#ff8a65";
export const RUPTURE_COLOR = "#e5484d";

/** Perceptually ordered ramp. Absent cells are never drawn as "low". */
const STOPS: [number, number, number][] = [
  [13, 27, 42],
  [23, 76, 110],
  [36, 138, 120],
  [196, 171, 58],
  [214, 110, 44],
  [190, 45, 45],
];

export function ramp(t: number): string {
  const x = Math.max(0, Math.min(1, t)) * (STOPS.length - 1);
  const i = Math.min(STOPS.length - 2, Math.floor(x));
  const f = x - i;
  const a = STOPS[i]!;
  const b = STOPS[i + 1]!;
  const c = a.map((v, k) => Math.round(v + (b[k]! - v) * f));
  return `rgb(${c[0]},${c[1]},${c[2]})`;
}

export type Projection = {
  x: (lon: number) => number;
  y: (lat: number) => number;
  cellWidth: number;
  cellHeight: number;
  cellOrigin: (row: number, col: number) => { x: number; y: number };
  cellCenter: (index: number) => { lat: number; lon: number };
};

export function projection(grid: Grid, width: number, height: number): Projection {
  const spanLon = grid.max_longitude_deg - grid.min_longitude_deg;
  const spanLat = grid.max_latitude_deg - grid.min_latitude_deg;
  const innerW = width - 2 * PAD;
  const innerH = height - 2 * PAD;
  return {
    x: (lon) => PAD + ((lon - grid.min_longitude_deg) / spanLon) * innerW,
    y: (lat) => PAD + ((grid.max_latitude_deg - lat) / spanLat) * innerH,
    cellWidth: innerW / grid.columns + 0.6,
    cellHeight: innerH / grid.rows + 0.6,
    cellOrigin: (row, col) => ({
      x: PAD + (col * innerW) / grid.columns,
      y: PAD + (row * innerH) / grid.rows,
    }),
    cellCenter: (index) => {
      const row = Math.floor(index / grid.columns);
      const col = index % grid.columns;
      return {
        lat: grid.max_latitude_deg - ((row + 0.5) * spanLat) / grid.rows,
        lon: grid.min_longitude_deg + ((col + 0.5) * spanLon) / grid.columns,
      };
    },
  };
}

export function drawField(
  cx: CanvasRenderingContext2D,
  product: GroundMotionGrid,
  proj: Projection,
  layers: Layers,
): void {
  const logs = product.values.map((v) => Math.log10(Math.max(v, 1e-3)));
  const lo = Math.min(...logs);
  const hi = Math.max(...logs);
  const grid = product.grid;

  for (let i = 0; i < product.values.length; i += 1) {
    const row = Math.floor(i / grid.columns);
    const col = i % grid.columns;
    const { x, y } = proj.cellOrigin(row, col);
    const norm = hi > lo ? (logs[i]! - lo) / (hi - lo) : 0;

    cx.globalAlpha = 0.85;
    cx.fillStyle = ramp(norm);
    cx.fillRect(x, y, proj.cellWidth, proj.cellHeight);

    if (layers.extrapolation && product.extrapolated[i]) {
      cx.globalAlpha = 0.55;
      cx.strokeStyle = "#0a0d12";
      cx.lineWidth = 1;
      cx.beginPath();
      cx.moveTo(x, y + proj.cellHeight);
      cx.lineTo(x + proj.cellWidth, y);
      cx.stroke();
    }
    if (layers.support && (product.support_count[i] ?? 0) === 0) {
      cx.globalAlpha = 0.45;
      cx.fillStyle = "#0a0d12";
      cx.fillRect(x, y, proj.cellWidth, proj.cellHeight);
    }
    if (layers.dataAge) {
      cx.globalAlpha = Math.min(0.6, (product.data_age_s[i] ?? 0) / 12);
      cx.fillStyle = "#0a0d12";
      cx.fillRect(x, y, proj.cellWidth, proj.cellHeight);
    }
  }
  cx.globalAlpha = 1;
}

/** Contours the clock against a fixed field revision. Cosmetic only. */
export function drawFront(
  cx: CanvasRenderingContext2D,
  field: ArrivalField,
  proj: Projection,
  now: number,
  color: string,
  dash: number[],
): void {
  const grid = field.grid;
  const n = field.nominal_s;
  cx.save();
  cx.setLineDash(dash);
  cx.strokeStyle = color;
  cx.lineWidth = 2;

  const edge = (i: number, j: number): void => {
    if ((n[i]! - now) * (n[j]! - now) >= 0) return;
    const a = proj.cellCenter(i);
    const b = proj.cellCenter(j);
    cx.beginPath();
    cx.moveTo(proj.x(a.lon), proj.y(a.lat));
    cx.lineTo(proj.x(b.lon), proj.y(b.lat));
    cx.stroke();
  };

  for (let r = 0; r < grid.rows; r += 1) {
    for (let c = 0; c < grid.columns - 1; c += 1) edge(r * grid.columns + c, r * grid.columns + c + 1);
  }
  for (let c = 0; c < grid.columns; c += 1) {
    for (let r = 0; r < grid.rows - 1; r += 1) edge(r * grid.columns + c, (r + 1) * grid.columns + c);
  }
  cx.restore();
}

/** The early/late interval, drawn as a band rather than a single line. */
export function drawUncertaintyBand(
  cx: CanvasRenderingContext2D,
  field: ArrivalField,
  proj: Projection,
  now: number,
  color: string,
): void {
  const grid = field.grid;
  cx.save();
  cx.globalAlpha = 0.16;
  cx.fillStyle = color;
  for (let i = 0; i < field.nominal_s.length; i += 1) {
    if (field.earliest_s[i]! <= now && field.latest_s[i]! >= now) {
      const row = Math.floor(i / grid.columns);
      const col = i % grid.columns;
      const { x, y } = proj.cellOrigin(row, col);
      cx.fillRect(x, y, proj.cellWidth, proj.cellHeight);
    }
  }
  cx.restore();
}

export function drawRupture(
  cx: CanvasRenderingContext2D,
  patches: RupturePatch[],
  proj: Projection,
  now: number,
): void {
  for (const patch of patches) {
    const ruptured = patch.rupture_onset_s <= now;
    cx.fillStyle = ruptured ? "rgba(229,72,77,.95)" : "rgba(229,72,77,.18)";
    cx.fillRect(proj.x(patch.longitude_deg) - 2.5, proj.y(patch.latitude_deg) - 2.5, 5, 5);
  }
}

/** Observed station values stay visible over any modelled field. */
export function drawStations(
  cx: CanvasRenderingContext2D,
  observations: StationObservation[],
  proj: Projection,
): void {
  for (const obs of observations) {
    const x = proj.x(obs.longitude_deg);
    const y = proj.y(obs.latitude_deg);
    const stale = obs.quality === "stale";
    cx.beginPath();
    cx.arc(x, y, 7, 0, Math.PI * 2);
    cx.fillStyle = stale ? "rgba(145,152,161,.55)" : "#e6edf3";
    cx.fill();
    cx.lineWidth = 2;
    cx.strokeStyle = stale ? "#f0a020" : "#0a0d12";
    cx.stroke();
    cx.fillStyle = "#e6edf3";
    cx.font = "10px ui-sans-serif, system-ui, sans-serif";
    cx.fillText(obs.station_id, x + 9, y + 3);
  }
}

/** Arrival state for a cell. Never a negative countdown. */
export function arrivalState(
  field: ArrivalField,
  index: number,
  now: number,
): { arrived: true } | { arrived: false; secondsUntil: number } {
  const nominal = field.nominal_s[index]!;
  return nominal <= now ? { arrived: true } : { arrived: false, secondsUntil: nominal - now };
}

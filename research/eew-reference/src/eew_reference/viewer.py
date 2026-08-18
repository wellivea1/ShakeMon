"""Generator for the self-contained, dependency-free scenario viewer.

The viewer is a single HTML file with the scenario JSON inlined, so it opens
directly from the filesystem with no server, no network access, and no external
libraries. It is a contract and UX prototype for the later Tauri client, not an
earthquake-warning product.
"""

from __future__ import annotations

import json
from typing import Any

from .scenario import build_scenario

_DISCLAIMER = (
    "EXPERIMENTAL REPLAY / RESEARCH SOFTWARE &middot; "
    "NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE &middot; "
    "DO NOT USE FOR PROTECTIVE ACTION"
)

_STYLE = """
:root{--bg:#0e1116;--panel:#161b22;--line:#30363d;--text:#e6edf3;
--muted:#9198a1;--warn:#f0a020;--p:#4fc3f7;--s:#ff8a65;--rup:#e5484d}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--text);
font:13px/1.5 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif}
#banner{background:var(--warn);color:#1a1200;font-weight:700;padding:6px 10px;
text-align:center;letter-spacing:.02em;font-size:12px}
#wrap{display:flex;gap:10px;padding:10px;align-items:flex-start;flex-wrap:wrap}
#panel{width:290px;flex:0 0 290px;background:var(--panel);
border:1px solid var(--line);border-radius:8px;padding:10px}
#stage{flex:1 1 520px;min-width:320px;background:var(--panel);
border:1px solid var(--line);border-radius:8px;padding:10px}
canvas{width:100%;height:auto;display:block;background:#0a0d12;border-radius:6px}
h2{font-size:12px;text-transform:uppercase;letter-spacing:.08em;
color:var(--muted);margin:14px 0 6px}
h2:first-child{margin-top:0}
label{display:flex;align-items:center;gap:7px;padding:2px 0;cursor:pointer}
input[type=range]{width:100%}
.sw{width:11px;height:11px;border-radius:2px;flex:0 0 11px}
.meta{color:var(--muted);font-size:12px}
table{width:100%;border-collapse:collapse;font-size:12px}
td{padding:2px 0;vertical-align:top}
td:first-child{color:var(--muted);padding-right:8px;white-space:nowrap}
#tip{font-size:12px;min-height:52px;border-top:1px solid var(--line);
margin-top:8px;padding-top:8px;color:var(--muted)}
.pill{display:inline-block;padding:1px 6px;border-radius:9px;font-size:11px;
border:1px solid var(--line);margin-right:4px}
"""

_SCRIPT = r"""
const S = window.__SCENARIO__;
const cv = document.getElementById('map'), cx = cv.getContext('2d');
const W = 760, H = 620;
cv.width = W; cv.height = H;

const grid = S.arrival_fields[0].grid;
const latMin = grid.min_latitude_deg, latMax = grid.max_latitude_deg;
const lonMin = grid.min_longitude_deg, lonMax = grid.max_longitude_deg;
const PAD = 34;
const px = lon => PAD + (lon - lonMin) / (lonMax - lonMin) * (W - 2 * PAD);
const py = lat => PAD + (latMax - lat) / (latMax - latMin) * (H - 2 * PAD);

const byKind = k => S.ground_motion_grids.find(g => g.product_kind === k);
const fieldFor = (ph, rep) => S.arrival_fields.find(
  f => f.phase === ph && f.source_representation === rep);

const state = {
  t: S.frozen_elapsed_s,
  layers: {rupture:1, p:1, s:1, band:1, gm:'observation_updated',
           support:0, age:0, extrap:1, stations:1}
};

function cell(i){ return {r: Math.floor(i / grid.columns), c: i % grid.columns}; }
function cellCenter(i){
  const {r, c} = cell(i);
  const dLat = (latMax - latMin) / grid.rows, dLon = (lonMax - lonMin) / grid.columns;
  return {lat: latMax - (r + 0.5) * dLat, lon: lonMin + (c + 0.5) * dLon};
}

// Perceptually ordered ramp; missing cells are drawn as absent, not as low.
function ramp(v){
  const stops = [[13,27,42],[23,76,110],[36,138,120],[196,171,58],
                 [214,110,44],[190,45,45]];
  const x = Math.max(0, Math.min(1, v)) * (stops.length - 1);
  const i = Math.min(stops.length - 2, Math.floor(x)), f = x - i;
  const a = stops[i], b = stops[i + 1];
  return `rgb(${a.map((v0, k) => Math.round(v0 + (b[k] - v0) * f)).join(',')})`;
}

function drawGrid(){
  const kind = state.layers.gm;
  if (kind === 'none') return;
  const g = byKind(kind);
  if (!g) return;
  const vals = g.values.map(v => Math.log10(Math.max(v, 1e-3)));
  const lo = Math.min(...vals), hi = Math.max(...vals);
  const cw = (W - 2 * PAD) / grid.columns + 0.6;
  const ch = (H - 2 * PAD) / grid.rows + 0.6;
  for (let i = 0; i < g.values.length; i++){
    const {r, c} = cell(i);
    const x = PAD + c * (W - 2 * PAD) / grid.columns;
    const y = PAD + r * (H - 2 * PAD) / grid.rows;
    const norm = hi > lo ? (vals[i] - lo) / (hi - lo) : 0;
    cx.globalAlpha = 0.82;
    cx.fillStyle = ramp(norm);
    cx.fillRect(x, y, cw, ch);
    if (state.layers.extrap && g.extrapolated[i]){
      cx.globalAlpha = 0.5; cx.strokeStyle = '#0a0d12'; cx.lineWidth = 1;
      cx.beginPath(); cx.moveTo(x, y + ch); cx.lineTo(x + cw, y); cx.stroke();
    }
    if (state.layers.support && g.support_count[i] === 0){
      cx.globalAlpha = 0.45; cx.fillStyle = '#0a0d12'; cx.fillRect(x, y, cw, ch);
    }
    if (state.layers.age){
      const age = g.data_age_s[i] || 0;
      cx.globalAlpha = Math.min(0.6, age / 12);
      cx.fillStyle = '#0a0d12'; cx.fillRect(x, y, cw, ch);
    }
  }
  cx.globalAlpha = 1;
}

// Contour the arrival-time field at the replay clock. This is cosmetic
// rendering of a fixed scientific field revision; it creates no new revision.
function drawFront(field, colour, dash){
  if (!field) return;
  const n = field.nominal_s;
  cx.save(); cx.setLineDash(dash || []); cx.strokeStyle = colour; cx.lineWidth = 2;
  for (let r = 0; r < grid.rows; r++){
    for (let c = 0; c < grid.columns - 1; c++){
      const i = r * grid.columns + c, j = i + 1;
      if ((n[i] - state.t) * (n[j] - state.t) < 0){
        const a = cellCenter(i), b = cellCenter(j);
        cx.beginPath(); cx.moveTo(px(a.lon), py(a.lat));
        cx.lineTo(px(b.lon), py(b.lat)); cx.stroke();
      }
    }
  }
  for (let c = 0; c < grid.columns; c++){
    for (let r = 0; r < grid.rows - 1; r++){
      const i = r * grid.columns + c, j = i + grid.columns;
      if ((n[i] - state.t) * (n[j] - state.t) < 0){
        const a = cellCenter(i), b = cellCenter(j);
        cx.beginPath(); cx.moveTo(px(a.lon), py(a.lat));
        cx.lineTo(px(b.lon), py(b.lat)); cx.stroke();
      }
    }
  }
  cx.restore();
}

function drawBand(field, colour){
  if (!field) return;
  cx.save(); cx.globalAlpha = 0.16; cx.fillStyle = colour;
  const cw = (W - 2 * PAD) / grid.columns + 0.6;
  const ch = (H - 2 * PAD) / grid.rows + 0.6;
  for (let i = 0; i < field.nominal_s.length; i++){
    if (field.earliest_s[i] <= state.t && field.latest_s[i] >= state.t){
      const {r, c} = cell(i);
      cx.fillRect(PAD + c * (W - 2 * PAD) / grid.columns,
                  PAD + r * (H - 2 * PAD) / grid.rows, cw, ch);
    }
  }
  cx.restore();
}

function drawRupture(){
  const rp = S.rupture_progress;
  for (const p of rp.patches){
    const ruptured = p.rupture_onset_s <= state.t;
    cx.fillStyle = ruptured ? 'rgba(229,72,77,.95)' : 'rgba(229,72,77,.18)';
    cx.fillRect(px(p.longitude_deg) - 2.5, py(p.latitude_deg) - 2.5, 5, 5);
  }
}

function drawStations(){
  for (const o of S.station_observations){
    const x = px(o.longitude_deg), y = py(o.latitude_deg);
    const stale = o.quality === 'stale';
    cx.beginPath(); cx.arc(x, y, 7, 0, Math.PI * 2);
    cx.fillStyle = stale ? 'rgba(145,152,161,.55)' : '#e6edf3';
    cx.fill();
    cx.lineWidth = 2; cx.strokeStyle = stale ? '#f0a020' : '#0a0d12'; cx.stroke();
    cx.fillStyle = '#e6edf3'; cx.font = '10px ui-sans-serif';
    cx.fillText(o.station_id, x + 9, y + 3);
  }
}

function render(){
  cx.clearRect(0, 0, W, H);
  cx.fillStyle = '#0a0d12'; cx.fillRect(0, 0, W, H);
  drawGrid();
  if (state.layers.band){
    drawBand(fieldFor('S', 'rectangular_finite_fault'), '#ff8a65');
    drawBand(fieldFor('P', 'rectangular_finite_fault'), '#4fc3f7');
  }
  if (state.layers.rupture) drawRupture();
  if (state.layers.p) drawFront(fieldFor('P', 'rectangular_finite_fault'), '#4fc3f7');
  if (state.layers.s) drawFront(fieldFor('S', 'rectangular_finite_fault'), '#ff8a65', [6, 4]);
  if (state.layers.stations) drawStations();

  cx.strokeStyle = '#30363d'; cx.lineWidth = 1;
  cx.strokeRect(PAD, PAD, W - 2 * PAD, H - 2 * PAD);
  cx.fillStyle = '#9198a1'; cx.font = '11px ui-sans-serif';
  cx.fillText(`${latMax.toFixed(2)}°`, 4, PAD + 4);
  cx.fillText(`${latMin.toFixed(2)}°`, 4, H - PAD + 4);
  cx.fillText(`${lonMin.toFixed(2)}°`, PAD - 12, H - PAD + 18);
  cx.fillText(`${lonMax.toFixed(2)}°`, W - PAD - 24, H - PAD + 18);

  const active = S.source_revisions.filter(r => r.effective_time_s <= state.t);
  const cur = active.length ? active[active.length - 1] : null;
  document.getElementById('clock').textContent = state.t.toFixed(2) + ' s';
  document.getElementById('rev').innerHTML = cur
    ? `<span class="pill">rev ${cur.revision}</span>
       <span class="pill">${cur.representation}</span>
       <span class="pill">${cur.lifecycle}</span>
       <span class="pill">M ${cur.magnitude ?? 'n/a'} (${cur.magnitude_state})</span>`
    : '<span class="pill">no source revision yet</span>';
}

function bind(id, key){
  const el = document.getElementById(id);
  el.checked = !!state.layers[key];
  el.addEventListener('change', () => { state.layers[key] = el.checked ? 1 : 0; render(); });
}
['rupture','p','s','band','support','age','extrap','stations']
  .forEach(k => bind('cb-' + k, k));
document.getElementById('gm').addEventListener('change', e => {
  state.layers.gm = e.target.value; render();
});
const slider = document.getElementById('t');
slider.addEventListener('input', () => { state.t = parseFloat(slider.value); render(); });

cv.addEventListener('mousemove', ev => {
  const rect = cv.getBoundingClientRect();
  const sx = (ev.clientX - rect.left) * (W / rect.width);
  const sy = (ev.clientY - rect.top) * (H / rect.height);
  const c = Math.floor((sx - PAD) / ((W - 2 * PAD) / grid.columns));
  const r = Math.floor((sy - PAD) / ((H - 2 * PAD) / grid.rows));
  const tip = document.getElementById('tip');
  if (r < 0 || c < 0 || r >= grid.rows || c >= grid.columns){
    tip.textContent = 'Hover the map to inspect a cell.'; return;
  }
  const i = r * grid.columns + c;
  const g = byKind(state.layers.gm === 'none' ? 'source_prediction' : state.layers.gm);
  const p = fieldFor('P', 'rectangular_finite_fault');
  const s = fieldFor('S', 'rectangular_finite_fault');
  const arrived = t0 => t0 <= state.t
    ? 'already arrived'
    : `in ${(t0 - state.t).toFixed(2)} s`;
  tip.innerHTML =
    `<b>cell r${r} c${c}</b> &middot; ${g.product_kind}<br>` +
    `${g.measure} ${g.values[i].toFixed(2)} ${g.units} ` +
    `(&sigma;<sub>ln</sub> ${g.sigma_ln[i].toFixed(2)}) &middot; ` +
    `support ${g.support_count[i]} &middot; age ${g.data_age_s[i].toFixed(1)} s` +
    (g.extrapolated[i] ? ' &middot; <b>extrapolated</b>' : '') + '<br>' +
    `P ${arrived(p.nominal_s[i])} [${p.earliest_s[i].toFixed(2)}–` +
    `${p.latest_s[i].toFixed(2)}] &middot; patch ${p.controlling_patch_id[i]}<br>` +
    `S ${arrived(s.nominal_s[i])} [${s.earliest_s[i].toFixed(2)}–` +
    `${s.latest_s[i].toFixed(2)}]`;
});

document.getElementById('meta').innerHTML =
  `<table>
    <tr><td>scenario</td><td>${S.scenario_id}</td></tr>
    <tr><td>canonical</td><td style="word-break:break-all">${S.canonical_sha256}</td></tr>
    <tr><td>ledger</td><td style="word-break:break-all">${S.fault_injection_ledger_sha256}</td></tr>
    <tr><td>stations</td><td>${S.stations.length} across ${S.providers.length} providers</td></tr>
    <tr><td>faults</td><td>${S.fault_injection_ledger.length} injected mutations</td></tr>
    <tr><td>attenuation</td><td>${S.claim_boundary.attenuation_relation}</td></tr>
  </table>`;
render();
"""


def _controls() -> str:
    boxes = [
        ("rupture", "Rupture progress"),
        ("p", "P arrival front"),
        ("s", "S arrival front"),
        ("band", "Arrival uncertainty band"),
        ("extrap", "Extrapolation hatching"),
        ("support", "Mask zero-support cells"),
        ("age", "Fade by data age"),
        ("stations", "Stations and health"),
    ]
    rows = "\n".join(
        f'<label><input type="checkbox" id="cb-{key}"> {label}</label>'
        for key, label in boxes
    )
    return rows


def render_viewer_html(scenario: dict[str, Any] | None = None) -> str:
    """Return the complete self-contained viewer document."""
    body = scenario if scenario is not None else build_scenario().describe()
    payload = json.dumps(body, separators=(",", ":"), ensure_ascii=False)
    # Prevent an embedded closing tag from terminating the script element.
    payload = payload.replace("</", "<\\/")
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>EEW reference scenario viewer</title>
<style>{_STYLE}</style>
</head>
<body>
<div id="banner">{_DISCLAIMER}</div>
<div id="wrap">
  <div id="panel">
    <h2>Replay clock</h2>
    <div class="meta">t = <b id="clock"></b> (frozen field revision)</div>
    <input type="range" id="t" min="0" max="40" step="0.1"
           value="{body["frozen_elapsed_s"]}">
    <div id="rev" style="margin-top:6px"></div>

    <h2>Ground motion surface</h2>
    <select id="gm" style="width:100%">
      <option value="source_prediction">Source prediction</option>
      <option value="observation_updated" selected>Observation updated</option>
      <option value="direct_observed_nowcast">Direct observed nowcast</option>
      <option value="fused">Named conservative envelope</option>
      <option value="none">None</option>
    </select>
    <div class="meta" style="margin-top:5px">
      One surface is dominant at a time. These are distinct products, not
      styles of one field.
    </div>

    <h2>Layers</h2>
    {_controls()}

    <h2>Scenario</h2>
    <div id="meta"></div>
    <div id="tip">Hover the map to inspect a cell.</div>
  </div>
  <div id="stage">
    <canvas id="map"></canvas>
  </div>
</div>
<script>window.__SCENARIO__ = {payload};</script>
<script>{_SCRIPT}</script>
</body>
</html>
"""

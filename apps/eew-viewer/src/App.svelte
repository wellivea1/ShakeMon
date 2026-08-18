<script lang="ts">
  import { onMount } from "svelte";
  import {
    PRODUCT_LABEL,
    activeRevision,
    arrivalField,
    groundMotionGrid,
    replayBounds,
    scenario,
    type ProductKind,
  } from "./lib/scenario";
  import {
    P_COLOR,
    S_COLOR,
    arrivalState,
    drawField,
    drawFront,
    drawRupture,
    drawStations,
    drawUncertaintyBand,
    projection,
    type Layers,
  } from "./lib/render";
  import { STEP_SECONDS, advance, clampRate, clampTime, initialState } from "./lib/replay";

  const WIDTH = 760;
  const HEIGHT = 620;
  const bounds = replayBounds();

  let canvas: HTMLCanvasElement | undefined = $state();
  let replay = $state(initialState(scenario.frozen_elapsed_s));
  let surface = $state<ProductKind | "none">("observation_updated");
  let layers = $state<Layers>({
    rupture: true,
    pField: true,
    sField: true,
    uncertaintyBand: true,
    extrapolation: true,
    support: false,
    dataAge: false,
    stations: true,
  });
  let inspected = $state<string>("Hover the map to inspect a cell.");

  const revision = $derived(activeRevision(replay.timeSeconds));
  const pField = arrivalField("P", "rectangular_finite_fault");
  const sField = arrivalField("S", "rectangular_finite_fault");
  const grid = pField?.grid;

  function render(): void {
    if (!canvas || !grid) return;
    const cx = canvas.getContext("2d");
    if (!cx) return;
    const proj = projection(grid, WIDTH, HEIGHT);

    cx.fillStyle = "#0a0d12";
    cx.fillRect(0, 0, WIDTH, HEIGHT);

    if (surface !== "none") {
      const product = groundMotionGrid(surface);
      if (product) drawField(cx, product, proj, layers);
    }
    if (layers.uncertaintyBand) {
      if (sField) drawUncertaintyBand(cx, sField, proj, replay.timeSeconds, S_COLOR);
      if (pField) drawUncertaintyBand(cx, pField, proj, replay.timeSeconds, P_COLOR);
    }
    if (layers.rupture) drawRupture(cx, scenario.rupture_progress.patches, proj, replay.timeSeconds);
    if (layers.pField && pField) drawFront(cx, pField, proj, replay.timeSeconds, P_COLOR, []);
    if (layers.sField && sField) drawFront(cx, sField, proj, replay.timeSeconds, S_COLOR, [6, 4]);
    if (layers.stations) drawStations(cx, scenario.station_observations, proj);

    cx.strokeStyle = "#30363d";
    cx.lineWidth = 1;
    cx.strokeRect(38, 38, WIDTH - 76, HEIGHT - 76);
  }

  $effect(() => {
    void replay.timeSeconds;
    void surface;
    void layers;
    render();
  });

  onMount(() => {
    let last = performance.now();
    let frame = 0;
    const tick = (now: number): void => {
      const elapsed = (now - last) / 1000;
      last = now;
      replay = advance(replay, elapsed, bounds.min, bounds.max);
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  });

  function inspect(event: MouseEvent): void {
    if (!canvas || !grid || !pField || !sField) return;
    const rect = canvas.getBoundingClientRect();
    const sx = ((event.clientX - rect.left) * WIDTH) / rect.width;
    const sy = ((event.clientY - rect.top) * HEIGHT) / rect.height;
    const col = Math.floor(((sx - 38) / (WIDTH - 76)) * grid.columns);
    const row = Math.floor(((sy - 38) / (HEIGHT - 76)) * grid.rows);
    if (row < 0 || col < 0 || row >= grid.rows || col >= grid.columns) {
      inspected = "Hover the map to inspect a cell.";
      return;
    }
    const i = row * grid.columns + col;
    const product = groundMotionGrid(surface === "none" ? "source_prediction" : surface);
    const describe = (label: string, s: ReturnType<typeof arrivalState>): string =>
      s.arrived ? `${label} already arrived` : `${label} in ${s.secondsUntil.toFixed(2)} s`;
    const parts = [
      `cell r${row} c${col}`,
      product
        ? `${PRODUCT_LABEL[product.product_kind]}: ${product.values[i]?.toFixed(2)} ${product.units} ` +
          `(σln ${product.sigma_ln[i]?.toFixed(2)}), support ${product.support_count[i]}, ` +
          `age ${product.data_age_s[i]?.toFixed(1)} s${product.extrapolated[i] ? ", extrapolated" : ""}`
        : "",
      describe("P", arrivalState(pField, i, replay.timeSeconds)) +
        ` [${pField.earliest_s[i]?.toFixed(2)}–${pField.latest_s[i]?.toFixed(2)}]` +
        `, patch ${pField.controlling_patch_id[i] ?? "n/a"}`,
      describe("S", arrivalState(sField, i, replay.timeSeconds)),
    ];
    inspected = parts.filter(Boolean).join(" · ");
  }

  const layerRows: { key: keyof Layers; label: string }[] = [
    { key: "rupture", label: "Rupture progress" },
    { key: "pField", label: "P arrival front" },
    { key: "sField", label: "S arrival front" },
    { key: "uncertaintyBand", label: "Arrival uncertainty band" },
    { key: "extrapolation", label: "Extrapolation hatching" },
    { key: "support", label: "Mask zero-support cells" },
    { key: "dataAge", label: "Fade by data age" },
    { key: "stations", label: "Stations and health" },
  ];
</script>

<div class="banner" role="alert">
  EXPERIMENTAL REPLAY / RESEARCH SOFTWARE · NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE · DO NOT USE
  FOR PROTECTIVE ACTION
</div>

<main>
  <section class="panel" aria-label="Replay and layer controls">
    <h2>Replay</h2>
    <div class="clock" aria-live="polite">t = {replay.timeSeconds.toFixed(2)} s</div>
    <div class="controls">
      <button onclick={() => (replay = { ...replay, playing: !replay.playing })}>
        {replay.playing ? "Pause" : "Play"}
      </button>
      <button
        onclick={() =>
          (replay = {
            ...replay,
            playing: false,
            timeSeconds: clampTime(replay.timeSeconds - STEP_SECONDS, bounds.min, bounds.max),
          })}
        aria-label="Step backward">◀</button
      >
      <button
        onclick={() =>
          (replay = {
            ...replay,
            playing: false,
            timeSeconds: clampTime(replay.timeSeconds + STEP_SECONDS, bounds.min, bounds.max),
          })}
        aria-label="Step forward">▶</button
      >
      <button onclick={() => (replay = initialState(scenario.frozen_elapsed_s))}>Reset</button>
    </div>
    <label class="field">
      Seek
      <input
        type="range"
        min={bounds.min}
        max={bounds.max}
        step="0.05"
        value={replay.timeSeconds}
        oninput={(e) =>
          (replay = {
            ...replay,
            timeSeconds: clampTime(Number(e.currentTarget.value), bounds.min, bounds.max),
          })}
      />
    </label>
    <label class="field">
      Speed ×{replay.rate.toFixed(1)}
      <input
        type="range"
        min="0.1"
        max="8"
        step="0.1"
        value={replay.rate}
        oninput={(e) => (replay = { ...replay, rate: clampRate(Number(e.currentTarget.value)) })}
      />
    </label>

    <h2>Source revision</h2>
    {#if revision}
      <div class="pills">
        <span class="pill">rev {revision.revision}</span>
        <span class="pill">{revision.representation}</span>
        <span class="pill">{revision.lifecycle}</span>
        <span class="pill">
          M {revision.magnitude ?? "n/a"} ({revision.magnitude_state})
        </span>
      </div>
    {:else}
      <div class="pills"><span class="pill">no revision in effect</span></div>
    {/if}
    <ul class="revisions">
      {#each scenario.source_revisions as r (r.revision)}
        <li class:active={revision?.revision === r.revision}>
          rev {r.revision} · {r.representation} · effective {r.effective_time_s.toFixed(1)} s
          {#if r.supersedes_revision !== null}· supersedes {r.supersedes_revision}{/if}
        </li>
      {/each}
      {#each scenario.event_hypotheses.filter((h) => h.lifecycle === "cancelled") as h (h.hypothesis_id)}
        <li class="cancelled">{h.hypothesis_id} cancelled — {h.cancelled_reason}</li>
      {/each}
    </ul>

    <h2>Ground-motion surface</h2>
    <select bind:value={surface} aria-label="Ground motion surface">
      {#each scenario.ground_motion_grids as g (g.product_id)}
        <option value={g.product_kind}>{PRODUCT_LABEL[g.product_kind]}</option>
      {/each}
      <option value="none">None</option>
    </select>
    <p class="note">
      These are distinct products, not styles of one field. Only one is dominant at a time.
    </p>

    <h2>Layers</h2>
    {#each layerRows as row (row.key)}
      <label class="check">
        <input type="checkbox" bind:checked={layers[row.key]} />
        {row.label}
      </label>
    {/each}

    <h2>Scenario</h2>
    <dl class="meta">
      <dt>id</dt>
      <dd>{scenario.scenario_id}</dd>
      <dt>canonical</dt>
      <dd class="hash">{scenario.canonical_sha256}</dd>
      <dt>attenuation</dt>
      <dd>{scenario.claim_boundary.attenuation_relation}</dd>
      <dt>faults</dt>
      <dd>{scenario.fault_injection_ledger.length} injected mutations</dd>
    </dl>
    <p class="tip" aria-live="polite">{inspected}</p>
  </section>

  <section class="stage" aria-label="Map">
    <canvas
      bind:this={canvas}
      width={WIDTH}
      height={HEIGHT}
      onmousemove={inspect}
      aria-label="Deterministic replay map"
    ></canvas>
    <div class="legend">
      <span><i style="background:{P_COLOR}"></i>P arrival</span>
      <span><i class="dashed" style="background:{S_COLOR}"></i>S arrival</span>
      <span><i style="background:#e5484d"></i>rupture</span>
      <span><i class="hatch"></i>extrapolated</span>
      <span><i class="station"></i>observed station</span>
    </div>
  </section>
</main>

<style>
  :global(body) {
    margin: 0;
    background: #0e1116;
    color: #e6edf3;
    font: 13px/1.5 ui-sans-serif, system-ui, "Segoe UI", sans-serif;
  }
  .banner {
    background: #f0a020;
    color: #1a1200;
    font-weight: 700;
    font-size: 12px;
    padding: 6px 10px;
    text-align: center;
    letter-spacing: 0.02em;
  }
  main {
    display: flex;
    gap: 10px;
    padding: 10px;
    align-items: flex-start;
    flex-wrap: wrap;
  }
  .panel {
    width: 300px;
    flex: 0 0 300px;
    background: #161b22;
    border: 1px solid #30363d;
    border-radius: 8px;
    padding: 10px;
  }
  .stage {
    flex: 1 1 520px;
    min-width: 320px;
    background: #161b22;
    border: 1px solid #30363d;
    border-radius: 8px;
    padding: 10px;
  }
  canvas {
    width: 100%;
    height: auto;
    display: block;
    background: #0a0d12;
    border-radius: 6px;
  }
  h2 {
    font-size: 12px;
    text-transform: uppercase;
    letter-spacing: 0.08em;
    color: #9198a1;
    margin: 14px 0 6px;
  }
  h2:first-child {
    margin-top: 0;
  }
  .clock {
    font-variant-numeric: tabular-nums;
    font-weight: 600;
  }
  .controls {
    display: flex;
    gap: 6px;
    margin: 6px 0;
  }
  button {
    background: #21262d;
    color: #e6edf3;
    border: 1px solid #30363d;
    border-radius: 5px;
    padding: 4px 10px;
    cursor: pointer;
  }
  button:hover {
    background: #2d333b;
  }
  button:focus-visible,
  input:focus-visible,
  select:focus-visible {
    outline: 2px solid #4fc3f7;
    outline-offset: 2px;
  }
  .field,
  .check {
    display: block;
    margin: 4px 0;
    font-size: 12px;
  }
  .check {
    display: flex;
    align-items: center;
    gap: 7px;
    cursor: pointer;
  }
  input[type="range"] {
    width: 100%;
  }
  select {
    width: 100%;
    background: #21262d;
    color: #e6edf3;
    border: 1px solid #30363d;
    border-radius: 5px;
    padding: 4px;
  }
  .pill {
    display: inline-block;
    padding: 1px 6px;
    border-radius: 9px;
    font-size: 11px;
    border: 1px solid #30363d;
    margin: 0 4px 4px 0;
  }
  .note,
  .tip {
    color: #9198a1;
    font-size: 12px;
  }
  .tip {
    border-top: 1px solid #30363d;
    margin-top: 8px;
    padding-top: 8px;
    min-height: 48px;
  }
  .revisions {
    list-style: none;
    padding: 0;
    margin: 6px 0;
    font-size: 12px;
    color: #9198a1;
  }
  .revisions li.active {
    color: #e6edf3;
    font-weight: 600;
  }
  .revisions li.cancelled {
    color: #f0a020;
  }
  .meta {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 2px 8px;
    font-size: 12px;
    margin: 0;
  }
  .meta dt {
    color: #9198a1;
  }
  .meta dd {
    margin: 0;
  }
  .hash {
    word-break: break-all;
    font-size: 11px;
  }
  .legend {
    display: flex;
    gap: 14px;
    flex-wrap: wrap;
    margin-top: 8px;
    font-size: 12px;
    color: #9198a1;
  }
  .legend i {
    display: inline-block;
    width: 14px;
    height: 3px;
    margin-right: 5px;
    vertical-align: middle;
  }
  .legend i.dashed {
    background-image: repeating-linear-gradient(90deg, currentColor 0 4px, transparent 4px 7px);
  }
  .legend i.hatch {
    height: 10px;
    background: linear-gradient(45deg, transparent 45%, #9198a1 45% 55%, transparent 55%);
  }
  .legend i.station {
    height: 10px;
    width: 10px;
    border-radius: 50%;
    background: #e6edf3;
  }
</style>

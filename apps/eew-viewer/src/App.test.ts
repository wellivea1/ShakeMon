/**
 * Component mount test.
 *
 * The preview surface in this environment does not execute module scripts, so
 * "does it render" is verified here instead of from a screenshot. This asserts
 * the surfaces the acceptance contract requires to be present and persistent.
 */
// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { mount, unmount } from "svelte";

import App from "./App.svelte";

function render(): { host: HTMLElement; app: Record<string, unknown> } {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const app = mount(App, { target: host }) as Record<string, unknown>;
  return { host, app };
}

describe("replay client", () => {
  it("mounts and renders the map and controls", () => {
    const { host, app } = render();
    expect(host.querySelector("canvas")).not.toBeNull();
    expect(host.querySelectorAll("button").length).toBeGreaterThanOrEqual(4);
    expect(host.querySelectorAll('input[type="range"]').length).toBe(2);
    unmount(app);
    host.remove();
  });

  it("shows the experimental disclaimer persistently", () => {
    const { host, app } = render();
    const banner = host.querySelector(".banner");
    // Source wrapping inserts newlines, so compare on collapsed whitespace.
    const text = (banner?.textContent ?? "").replace(/\s+/g, " ").trim();
    expect(text).toMatch(/EXPERIMENTAL REPLAY \/ RESEARCH SOFTWARE/);
    expect(text).toMatch(/NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE/);
    expect(text).toMatch(/DO NOT USE FOR PROTECTIVE ACTION/);
    expect(banner?.getAttribute("role")).toBe("alert");
    unmount(app);
    host.remove();
  });

  it("offers every distinct ground-motion product as its own surface", () => {
    const { host, app } = render();
    const options = [...host.querySelectorAll("option")].map((o) => o.textContent?.trim());
    expect(options).toContain("Source prediction");
    expect(options).toContain("Direct observed nowcast");
    expect(options).toContain("Observation updated");
    expect(options).toContain("None");
    unmount(app);
    host.remove();
  });

  it("exposes independent layer toggles with labels", () => {
    const { host, app } = render();
    const checks = [...host.querySelectorAll('input[type="checkbox"]')];
    expect(checks.length).toBeGreaterThanOrEqual(8);
    const text = host.textContent ?? "";
    for (const label of ["Rupture progress", "P arrival front", "S arrival front"]) {
      expect(text).toContain(label);
    }
    unmount(app);
    host.remove();
  });

  it("lists source revisions and a cancellation", () => {
    const { host, app } = render();
    const text = host.textContent ?? "";
    expect(text).toContain("point_source");
    expect(text).toContain("rectangular_finite_fault");
    expect(text).toMatch(/cancelled/i);
    unmount(app);
    host.remove();
  });

  it("names the attenuation relation as synthetic", () => {
    const { host, app } = render();
    expect(host.textContent).toContain("project_authored_synthetic");
    unmount(app);
    host.remove();
  });
});

import fs from "node:fs";
import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { createCodexLimitsView } from "../src/codex_limits.ts";
import { createBrandMarkSvg, createToastController } from "../src/dom.ts";
import { createFooterController } from "../src/footer.ts";
import { loadActiveSnapshot, loadOfflineSnapshot, makeState } from "./helpers/fixtures.ts";
import { FakeElement, FakeEvent, installFakeDom, type FakeDomEnv } from "./fake_dom.ts";

let env: FakeDomEnv;

const noopFooterDeps = { onOpenExternalUrl: () => {} };

beforeEach(() => {
  env = installFakeDom();
});

afterEach(() => {
  env.teardown();
});

describe("createFooterController health-only popover, RAM indicator & interactions", () => {
  it("renders Live pill, right-side RAM, and strictly 4 health-only rows when healthy", () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const ctrl = createFooterController(container as unknown as HTMLElement, noopFooterDeps);
    ctrl.update(makeState());

    const footer = ctrl.footer as unknown as FakeElement;
    const popover = ctrl.popover as unknown as FakeElement;

    const trigger = footer.querySelector(".status-trigger")!;
    assert.equal(trigger.textContent, "Live");
    assert.ok(trigger.querySelector(".sdot.ok"));

    const ram = footer.querySelector(".footer-ram")!;
    assert.equal(ram.hidden, false);
    assert.equal(ram.textContent, "24 MB RAM");

    const popTitle = popover.querySelector(".pop-hdr")?.children[0];
    const popTag = popover.querySelector(".pop-hdr .tag");
    assert.equal(popTitle?.textContent, "Companion");
    assert.equal(popTag?.textContent, "Live");

    const rows = popover.querySelectorAll(".kv-row");
    const visibleKeys = rows
      .filter((r) => !r.hidden)
      .map((r) => r.querySelector(".kv-k")?.textContent);
    assert.deepEqual(visibleKeys, ["Address", "Plan", "Version", "Memory"]);

    const visibleValues = rows
      .filter((r) => !r.hidden)
      .map((r) => r.querySelector(".kv-v")?.textContent);
    assert.equal(visibleValues[1], "Organization (Auto)");
    assert.equal(visibleValues[2], "v0.1.0");
    assert.equal(visibleValues[3], "24 MB");

    // Strictly health-only: never leaks settings/session/platform clutter into popover
    for (const forbidden of ["Enabled models", "Session", "Platform"]) {
      assert.equal(popover.textContent.includes(forbidden), false);
    }

    ctrl.destroy();
  });

  it("renders a GitHub repo link right of RAM that opens the repository on click", () => {
    const opened: Array<{ url: string; displayUrl: string }> = [];
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const ctrl = createFooterController(container as unknown as HTMLElement, {
      onOpenExternalUrl: (url, displayUrl) => {
        opened.push({ url, displayUrl });
      },
    });
    ctrl.update(makeState());

    const footer = ctrl.footer as unknown as FakeElement;
    const repo = footer.querySelector(".footer-repo")!;
    assert.ok(repo, "repo link button should exist");
    assert.equal(
      repo.getAttribute("aria-label"),
      "Open the Antigravity Companion repository on GitHub",
    );
    // Icon-only: inline SVG (S5-safe, no text label eating footer width)
    assert.ok(repo.querySelector("svg"));
    assert.equal(repo.textContent, "");
    // Sits after the RAM readout so `.footer-ram { margin-left: auto }` keeps it right-aligned
    const children = footer.children;
    assert.ok(
      children.indexOf(repo as unknown as typeof children[number]) >
        children.indexOf(footer.querySelector(".footer-ram")! as unknown as typeof children[number]),
    );

    repo.click();
    assert.deepEqual(opened, [
      {
        url: "https://github.com/Jacksunwei/agy-companion",
        displayUrl: "github.com/Jacksunwei/agy-companion",
      },
    ]);
  });

  it("hides RAM when unreachable, null, or 0, and surfaces connecting/preview/offline/disabled/version_skew states", () => {
    const container = env.document.createElement("div");
    env.document.body.append(container);
    const ctrl = createFooterController(container as unknown as HTMLElement, noopFooterDeps);
    const footer = ctrl.footer as unknown as FakeElement;
    const popover = ctrl.popover as unknown as FakeElement;
    const base = loadActiveSnapshot();
    const popTitle = () => popover.querySelector(".pop-hdr")?.children[0]?.textContent;
    const popTag = () => popover.querySelector(".pop-hdr .tag")?.textContent;
    const kvVal = (idx: number) => popover.querySelectorAll(".kv-row")[idx]?.querySelector(".kv-v")?.textContent;

    // Connecting (!snap, !standalone) -> Connecting… pill, Companion | Connecting, Auto-detect, —
    ctrl.update(makeState({ snapshot: null, standalone: false }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Connecting\u2026");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Connecting");
    assert.equal(kvVal(1), "Auto-detect");
    assert.equal(kvVal(2), "\u2014");

    // Preview (!snap, standalone) -> Preview pill, Companion | Preview
    ctrl.update(makeState({ snapshot: null, standalone: true }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Preview");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Preview");

    // proxy_rss_bytes: null -> RAM hidden, Memory shows em-dash
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          proxy_rss_bytes: null,
          stats: base.stats ? { ...base.stats, proxy_rss_bytes: null } : null,
        },
      }),
    );
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.ok(popover.textContent.includes("Memory\u2014"));

    // proxy_rss_bytes: 0 -> RAM hidden
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          proxy_rss_bytes: 0,
          stats: base.stats ? { ...base.stats, proxy_rss_bytes: 0 } : null,
        },
      }),
    );
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);

    // Offline -> Proxy offline · Retrying…, Companion | Offline, Version shows CLI version only, Issue visible
    ctrl.update(makeState({ snapshot: loadOfflineSnapshot() }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Proxy offline \u00b7 Retrying\u2026");
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Offline");
    assert.equal(kvVal(2), `v${loadOfflineSnapshot().binary_version}`);
    const issueRow = popover.querySelectorAll(".kv-row")[4];
    assert.equal(issueRow.hidden, false);
    assert.ok(issueRow.textContent.includes("connection refused"));

    // Offline without explicit error -> friendly fallback issue copy
    const offlineNoErr = loadOfflineSnapshot();
    ctrl.update(
      makeState({
        snapshot: {
          ...offlineNoErr,
          binary_version: "",
          proxy: { ...offlineNoErr.proxy, error: null },
        },
      }),
    );
    assert.equal(kvVal(2), "\u2014");
    assert.equal(issueRow.hidden, false);
    assert.equal(
      kvVal(4),
      `Not responding on ${offlineNoErr.config.proxy.host}:${offlineNoErr.config.proxy.port}. Retrying automatically.`,
    );

    // Unix disabled -> Proxy disabled, Companion | Disabled
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          launcher_integration: base.launcher_integration
            ? { ...base.launcher_integration, state: "disabled", enabled: false }
            : null,
        },
      }),
    );
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Proxy disabled");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Disabled");

    // Version skew -> Reopen needed pill & badge, Version shows both, Issue row uses platform reopen copy
    ctrl.update(
      makeState({
        snapshot: {
          ...base,
          platform: "macos",
          binary_version: "0.2.0",
          version_skew: true,
          proxy: { ...base.proxy, version: "0.1.0" },
        },
      }),
    );
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Reopen needed");
    assert.equal(popTitle(), "Companion");
    assert.equal(popTag(), "Reopen needed");
    assert.equal(kvVal(2), "v0.1.0 (CLI v0.2.0)");
    assert.equal(issueRow.hidden, false);
    assert.equal(
      kvVal(4),
      "Running v0.1.0 \u2014 quit (\u2318Q) and reopen Antigravity to use v0.2.0.",
    );

    // Sidecar 401 session_expired drops ● Live, hides RAM, and shows Session expired
    ctrl.update(makeState({ snapshot: base, sidecarStatus: "session_expired" }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Session expired");
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.equal(popTag(), "Session expired");
    assert.equal(issueRow.hidden, false);
    assert.ok(kvVal(4)?.includes("Close and reopen"));

    // Sidecar disconnected drops ● Live, hides RAM, and shows Disconnected
    ctrl.update(makeState({ snapshot: base, sidecarStatus: "disconnected" }));
    assert.equal(footer.querySelector(".status-trigger")?.textContent, "Disconnected");
    assert.equal(footer.querySelector(".footer-ram")?.hidden, true);
    assert.equal(popTag(), "Disconnected");
    assert.equal(issueRow.hidden, false);
    assert.ok(kvVal(4)?.includes("unreachable"));

    ctrl.destroy();
  });

  it("supports trigger click toggle, outside-click dismissal, inside-click retention, hover & closePopover/destroy", () => {
    assert.equal("popover" in HTMLElement.prototype, false);
    const container = env.document.createElement("div");
    const outside = env.document.createElement("div");
    env.document.body.append(container, outside);

    const ctrl = createFooterController(container as unknown as HTMLElement, noopFooterDeps);
    ctrl.update(makeState());
    const trigger = (ctrl.footer as unknown as FakeElement).querySelector(".status-trigger")!;
    const popover = ctrl.popover as unknown as FakeElement;

    assert.equal(popover.getAttribute("popover"), "auto");
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(popover.hidden, true);

    // Click trigger opens
    trigger.click();
    assert.equal(ctrl.isPopoverOpen(), true);
    assert.equal(popover.hidden, false);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");

    // Click inside popover keeps it open
    popover.click();
    assert.equal(ctrl.isPopoverOpen(), true);

    // Click outside closes it via document click listener
    outside.click();
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Hover opens and mouseleave schedules close
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    assert.equal(ctrl.isPopoverOpen(), true);
    trigger.dispatchEvent(new FakeEvent("mouseleave", { bubbles: false }));
    assert.equal(env.pendingTimerCount(), 1);
    env.flushTimers();
    assert.equal(ctrl.isPopoverOpen(), false);

    // Trigger toggle open then closePopover() (Escape hook)
    trigger.click();
    assert.equal(ctrl.isPopoverOpen(), true);
    ctrl.closePopover();
    assert.equal(ctrl.isPopoverOpen(), false);

    ctrl.destroy();
    assert.equal(container.children.length, 0);
  });

  it("uses native Popover API (popover=auto, popovertarget, toggle sync) when supported without setting hidden=true", () => {
    env.enableNativePopover();
    assert.equal("popover" in HTMLElement.prototype, true);

    const container = env.document.createElement("div");
    env.document.body.append(container);

    const ctrl = createFooterController(container as unknown as HTMLElement, noopFooterDeps);
    ctrl.update(makeState());
    const trigger = (ctrl.footer as unknown as FakeElement).querySelector(".status-trigger")!;
    const popover = ctrl.popover as unknown as FakeElement;

    assert.equal(popover.getAttribute("popover"), "auto");
    assert.equal(trigger.getAttribute("popovertarget"), "status-popover");
    assert.equal(popover.hidden, false, "Native popover must NOT set hidden=true");
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(popover.matches(":popover-open"), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Simulated pointer sequence (mouseenter -> mousedown -> focus -> click) opens cleanly without double-toggling
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    trigger.dispatchEvent(new FakeEvent("mousedown", { bubbles: true }));
    trigger.focus();
    trigger.click();
    assert.equal(popover.matches(":popover-open"), true);
    assert.equal(ctrl.isPopoverOpen(), true);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");

    // Second click on trigger immediately toggles closed via popovertarget
    trigger.dispatchEvent(new FakeEvent("mousedown", { bubbles: true }));
    trigger.click();
    assert.equal(popover.matches(":popover-open"), false);
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Third click on trigger while hovered re-opens via popovertarget
    trigger.dispatchEvent(new FakeEvent("mousedown", { bubbles: true }));
    trigger.click();
    assert.equal(popover.matches(":popover-open"), true);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");
    ctrl.closePopover();

    // Hover opens via showPopover(), native light-dismiss (hidePopover) syncs aria-expanded via toggle event
    trigger.dispatchEvent(new FakeEvent("mouseleave", { bubbles: false }));
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    assert.equal(popover.matches(":popover-open"), true);
    assert.equal(trigger.getAttribute("aria-expanded"), "true");

    (popover as unknown as { hidePopover: () => void }).hidePopover();
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(popover.matches(":popover-open"), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // Hover open -> mouseleave timer closes via hidePopover()
    trigger.dispatchEvent(new FakeEvent("mouseenter", { bubbles: false }));
    assert.equal(ctrl.isPopoverOpen(), true);
    trigger.dispatchEvent(new FakeEvent("mouseleave", { bubbles: false }));
    env.flushTimers();
    assert.equal(ctrl.isPopoverOpen(), false);
    assert.equal(trigger.getAttribute("aria-expanded"), "false");

    // closePopover() and destroy() clean up without throwing
    trigger.click();
    assert.equal(ctrl.isPopoverOpen(), true);
    ctrl.closePopover();
    assert.equal(ctrl.isPopoverOpen(), false);

    ctrl.destroy();
    assert.equal(container.children.length, 0);
  });
});

describe("createToastController fallback & native popover=manual paths", () => {
  it("toggles hidden on fallback path, resets timer on rapid re-show, and cleans up on destroy", () => {
    assert.equal("popover" in HTMLElement.prototype, false);
    const container = env.document.createElement("div");
    env.document.body.append(container);

    const toast = createToastController(container as unknown as HTMLElement);
    const el = toast.element as unknown as FakeElement;
    assert.equal(el.getAttribute("popover"), "manual");
    assert.equal(el.getAttribute("role"), "status");
    assert.equal(el.hidden, true);
    assert.equal(toast.isOpen(), false);

    let hiddenCount = 0;
    toast.show("Copied", 1000, () => {
      hiddenCount += 1;
    });
    assert.equal(el.textContent, "Copied");
    assert.equal(el.hidden, false);
    assert.equal(toast.isOpen(), true);
    assert.equal(env.pendingTimerCount(), 1);

    toast.show("Updated", 1000, () => {
      hiddenCount += 1;
    });
    assert.equal(el.textContent, "Updated");
    assert.equal(env.pendingTimerCount(), 1);

    env.flushTimers();
    assert.equal(el.hidden, true);
    assert.equal(toast.isOpen(), false);
    assert.equal(hiddenCount, 1);

    toast.show("Closing");
    toast.destroy();
    assert.equal(env.pendingTimerCount(), 0);
    assert.equal(container.children.length, 0);
  });

  it("uses native showPopover()/hidePopover() with popover=manual and hidden=false when supported", () => {
    env.enableNativePopover();
    const container = env.document.createElement("div");
    env.document.body.append(container);

    const toast = createToastController(container as unknown as HTMLElement);
    const el = toast.element as unknown as FakeElement;
    assert.equal(el.getAttribute("popover"), "manual");
    assert.equal(el.getAttribute("role"), "status");
    assert.equal(el.hidden, false, "Native popover=manual toast must NOT set hidden=true");
    assert.equal(toast.isOpen(), false);
    assert.equal(el.matches(":popover-open"), false);

    toast.show("Saved", 2000);
    assert.equal(el.textContent, "Saved");
    assert.equal(el.matches(":popover-open"), true);
    assert.equal(toast.isOpen(), true);

    env.flushTimers();
    assert.equal(el.matches(":popover-open"), false);
    assert.equal(toast.isOpen(), false);

    toast.show("Still open");
    assert.equal(el.matches(":popover-open"), true);
    toast.destroy();
    assert.equal(el.matches(":popover-open"), false);
    assert.equal(container.children.length, 0);
  });
});


interface ParsedSvgNode {
  tag: string;
  attrs: Record<string, string>;
  children: ParsedSvgNode[];
}

function parseSvgXml(xml: string): ParsedSvgNode {
  const stack: ParsedSvgNode[] = [];
  let root: ParsedSvgNode | null = null;
  const tokenRe = /<\s*(\/?)([A-Za-z][A-Za-z0-9:-]*)([^>]*?)(\/?)\s*>/g;
  const attrRe = /([A-Za-z_:][A-Za-z0-9_.:-]*)\s*=\s*"([^"]*)"/g;

  for (const match of xml.matchAll(tokenRe)) {
    const [, closing, tag, rawAttrs, selfClosing] = match;
    if (closing) {
      stack.pop();
      continue;
    }
    const attrs: Record<string, string> = {};
    for (const am of rawAttrs.matchAll(attrRe)) {
      attrs[am[1]] = am[2];
    }
    const node: ParsedSvgNode = { tag, attrs, children: [] };
    if (stack.length > 0) {
      stack[stack.length - 1].children.push(node);
    } else {
      root = node;
    }
    if (!selfClosing) {
      stack.push(node);
    }
  }
  assert.ok(root !== null, "expected root <svg> element in plugin/assets/logo.svg");
  return root;
}

function fakeSvgToTree(node: FakeElement): ParsedSvgNode {
  const attrs: Record<string, string> = {};
  for (const name of node.getAttributeNames()) {
    const val = node.getAttribute(name);
    if (val !== null) attrs[name] = val;
  }
  const children = node.children.map((child) => fakeSvgToTree(child));
  return { tag: node.tagName, attrs, children };
}

describe("createBrandMarkSvg parity with plugin/assets/logo.svg", () => {
  it("renders the exact twin-arch aurora SVG structure and attributes as plugin/assets/logo.svg", () => {
    const logoUrl = new URL("../../plugin/assets/logo.svg", import.meta.url);
    const expected = parseSvgXml(fs.readFileSync(logoUrl, "utf8"));
    // Root <svg> in the UI is sized by CSS (.brand-mark svg) and decorative.
    delete expected.attrs.xmlns;
    delete expected.attrs.width;
    delete expected.attrs.height;
    expected.attrs["aria-hidden"] = "true";
    expected.attrs.focusable = "false";

    const actualEl = createBrandMarkSvg() as unknown as FakeElement;
    assert.equal(actualEl.namespaceURI, "http://www.w3.org/2000/svg");
    const actual = fakeSvgToTree(actualEl);

    assert.deepEqual(actual, expected);
  });
});

describe("FakeDom hardening (capture scroll, :popover-open selectors, attribute sync, focus guard)", () => {
  it("dispatches capture listeners top-down on non-bubbling scroll events, dismissing #quota-popover", (t) => {
    const scroller = env.document.createElement("main");
    scroller.className = "pane-scroll";
    env.document.body.append(scroller);

    const view = createCodexLimitsView();
    t.after(() => view.destroy());
    const root = view.root as unknown as FakeElement;
    scroller.append(root);

    const nowMs = Date.UTC(2026, 4, 15, 12, 0, 0);
    view.update(true, {
      five_hour: { used_percent: 20, observed_at_ms: nowMs },
      weekly: { used_percent: 10, observed_at_ms: nowMs },
    });

    const tile = root.querySelector(".codex-limit")!;
    tile.dispatchEvent(new FakeEvent("mouseenter"));
    const pop = env.document.getElementById("quota-popover")!;
    assert.equal(pop.classList.contains("visible"), true);

    // Non-bubbling scroll on descendant .pane-scroll still hits document capture-phase scroll listener
    scroller.dispatchEvent(new FakeEvent("scroll"));
    assert.equal(
      pop.classList.contains("visible"),
      false,
      "capture-phase document scroll listener must dismiss #quota-popover",
    );

    // Phase ordering & removeEventListener capture matching
    const order: string[] = [];
    const onCapture = () => order.push("doc-capture");
    const onBubble = () => order.push("doc-bubble");
    const onTargetBubble = () => order.push("target-bubble");
    env.document.addEventListener("custom-evt", onCapture, { capture: true });
    env.document.addEventListener("custom-evt", onBubble);
    scroller.addEventListener("custom-evt", onTargetBubble);

    scroller.dispatchEvent(new FakeEvent("custom-evt", { bubbles: true }));
    assert.deepEqual(order, ["doc-capture", "target-bubble", "doc-bubble"]);

    // Removing bubble listener leaves capture listener intact, and vice versa
    env.document.removeEventListener("custom-evt", onCapture, false);
    order.length = 0;
    scroller.dispatchEvent(new FakeEvent("custom-evt", { bubbles: false }));
    assert.deepEqual(order, ["doc-capture", "target-bubble"]);

    env.document.removeEventListener("custom-evt", onCapture, true);
    env.document.removeEventListener("custom-evt", onBubble);
    scroller.removeEventListener("custom-evt", onTargetBubble);
  });

  it("matches :popover-open inside complex selectors, syncs hidden/disabled/open attributes, and guards disabled/hidden focus()", () => {
    env.enableNativePopover();
    const pop = env.document.createElement("div") as FakeElement & {
      showPopover?: () => void;
      hidePopover?: () => void;
    };
    pop.setAttribute("popover", "auto");
    pop.className = "hdr-popover";
    env.document.body.append(pop);

    assert.equal(pop.matches("[popover]:popover-open"), false);
    assert.deepEqual(env.document.querySelectorAll("[popover]:popover-open"), []);

    pop.showPopover?.();
    assert.equal(pop.matches("[popover]:popover-open"), true);
    assert.equal(pop.matches("div.hdr-popover:popover-open"), true);
    assert.deepEqual(env.document.querySelectorAll("[popover]:popover-open"), [pop]);

    pop.hidePopover?.();
    assert.equal(pop.matches("[popover]:popover-open"), false);
    assert.deepEqual(env.document.querySelectorAll("[popover]:popover-open"), []);

    const btn = env.document.createElement("button");
    const details = env.document.createElement("details");
    const box = env.document.createElement("div");
    env.document.body.append(btn, details, box);

    btn.disabled = true;
    details.open = true;
    box.hidden = true;
    assert.deepEqual(env.document.querySelectorAll("[disabled]"), [btn]);
    assert.deepEqual(env.document.querySelectorAll("details[open]"), [details]);
    assert.deepEqual(env.document.querySelectorAll("[hidden]"), [box]);

    btn.removeAttribute("disabled");
    details.removeAttribute("open");
    box.removeAttribute("hidden");
    assert.equal(btn.disabled, false);
    assert.equal(details.open, false);
    assert.equal(box.hidden, false);

    // focus() no-ops when disabled or hidden, and dispatches focus + bubbling focusin when focusable
    const seen: string[] = [];
    env.document.body.addEventListener("focusin", (e) => seen.push(`body:${e.type}`));
    btn.addEventListener("focus", (e) => seen.push(`btn:${e.type}:${e.bubbles}`));

    btn.disabled = true;
    btn.focus();
    assert.equal(env.document.activeElement, null);
    assert.deepEqual(seen, []);

    btn.disabled = false;
    btn.hidden = true;
    btn.focus();
    assert.equal(env.document.activeElement, null);
    assert.deepEqual(seen, []);

    btn.hidden = false;
    btn.focus();
    assert.equal(env.document.activeElement, btn);
    assert.deepEqual(seen, ["btn:focus:false", "body:focusin"]);
  });
});

import { el, type TooltipContent, type TooltipController } from "../dom.ts";
import type { SidecarApiOutcome } from "../transport.ts";
import { parseDebugConfigStatus } from "./decoders.ts";
import type { DebugConfigStatus, SetDebugConfigArgs } from "./types.ts";

export interface DevDebugFooterControlDeps {
  footer: HTMLElement;
  insertBefore?: HTMLElement | null;
  tooltip?: TooltipController;
  callTool: (toolName: string, args: unknown) => Promise<SidecarApiOutcome<unknown>>;
  isSidecarInteractive: () => boolean;
  onToast: (message: string) => void;
}

export interface DevDebugFooterControl {
  button: HTMLButtonElement;
  refresh: () => Promise<void>;
  syncInteractive: () => void;
  destroy: () => void;
}

function formatTtlLabel(ttlSecs: number): string {
  if (ttlSecs % 3600 === 0) {
    return `${ttlSecs / 3600}h`;
  }
  if (ttlSecs % 60 === 0) {
    return `${ttlSecs / 60}m`;
  }
  return `${ttlSecs}s`;
}

function buildDebugTooltip(status: DebugConfigStatus | null): TooltipContent {
  if (!status) {
    return {
      title: "LLM Debug Cache",
      desc: "Save redacted LLM requests & responses locally.",
    };
  }
  const ttl = formatTtlLabel(status.ttl_secs);
  if (status.enabled) {
    return {
      title: "LLM Debug Cache",
      badge: "ON",
      desc: `Saving redacted LLM requests & responses locally (auto-deleted after ${ttl}).`,
    };
  }
  return {
    title: "LLM Debug Cache",
    badge: "OFF",
    desc: `Save redacted LLM requests & responses locally (auto-deleted after ${ttl}).`,
  };
}

export function mountDevDebugFooterControl(
  deps: DevDebugFooterControlDeps,
): DevDebugFooterControl {
  const button = el("button", "dev-debug-toggle");
  button.type = "button";
  button.setAttribute("role", "switch");
  button.setAttribute("aria-checked", "false");
  button.setAttribute("aria-label", "Local LLM debug cache");

  const dot = el("span", "dev-debug-dot");
  dot.setAttribute("aria-hidden", "true");
  const label = el("span", "dev-debug-lbl", "Debug");
  button.append(dot, label);

  const anchor = deps.insertBefore;
  if (anchor && anchor.parentNode === deps.footer) {
    if (typeof deps.footer.insertBefore === "function") {
      deps.footer.insertBefore(button, anchor);
    } else {
      const children = [...deps.footer.childNodes];
      const idx = children.indexOf(anchor);
      if (idx === -1) {
        deps.footer.append(button);
      } else {
        deps.footer.append(button, ...children.slice(idx));
      }
    }
  } else {
    deps.footer.append(button);
  }

  let status: DebugConfigStatus | null = null;
  let busy = false;
  let destroyed = false;
  let mutationEpoch = 0;
  let refreshPromise: Promise<void> | null = null;

  const render = (): void => {
    const interactive = !destroyed && deps.isSidecarInteractive();
    const isOn = status?.enabled === true;
    button.classList.toggle("is-on", isOn);
    button.classList.toggle("is-busy", busy);
    button.setAttribute("aria-checked", String(isOn));
    button.disabled = !interactive || busy;
    if (deps.tooltip) {
      button.title = "";
      if (deps.tooltip.isOpenInside(button)) {
        deps.tooltip.showInfo(button, buildDebugTooltip(status));
      }
    } else {
      button.title = buildDebugTooltip(status).desc;
    }
  };

  const refresh = async (): Promise<void> => {
    if (destroyed || !deps.isSidecarInteractive()) {
      render();
      return;
    }
    if (busy) return;
    if (refreshPromise) return refreshPromise;

    const epoch = mutationEpoch;
    const run = (async () => {
      try {
        const outcome = await deps.callTool("get_debug_config", {});
        if (destroyed || epoch !== mutationEpoch) return;
        if (outcome.ok) {
          const parsed = parseDebugConfigStatus(outcome.data);
          if (parsed) {
            status = parsed;
          }
        }
        render();
      } finally {
        refreshPromise = null;
      }
    })();
    refreshPromise = run;
    return run;
  };

  const onClick = (): void => {
    if (destroyed || busy || !deps.isSidecarInteractive()) return;
    const nextEnabled = !(status?.enabled ?? false);
    const args: SetDebugConfigArgs = { enabled: nextEnabled };
    busy = true;
    mutationEpoch += 1;
    render();

    void (async () => {
      try {
        const outcome = await deps.callTool("set_debug_config", args);
        if (destroyed) return;
        if (outcome.ok) {
          const parsed = parseDebugConfigStatus(outcome.data);
          if (parsed) {
            status = parsed;
          } else {
            deps.onToast("Unexpected response from set_debug_config.");
          }
        } else {
          deps.onToast(outcome.error);
        }
      } finally {
        busy = false;
        if (!destroyed) {
          render();
        }
      }
    })();
  };

  const onShowTooltip = (): void => {
    if (destroyed || !deps.tooltip) return;
    deps.tooltip.showInfo(button, buildDebugTooltip(status));
  };

  const onScheduleHideTooltip = (): void => {
    deps.tooltip?.scheduleHide();
  };

  const onHideTooltipNow = (): void => {
    deps.tooltip?.hideNow();
  };

  button.addEventListener("click", onClick);
  if (deps.tooltip) {
    button.addEventListener("mouseenter", onShowTooltip);
    button.addEventListener("mouseleave", onScheduleHideTooltip);
    button.addEventListener("focus", onShowTooltip);
    button.addEventListener("blur", onHideTooltipNow);
  }
  render();
  if (deps.isSidecarInteractive()) {
    void refresh();
  }

  return {
    button,
    refresh,
    syncInteractive: () => {
      if (!destroyed) render();
    },
    destroy: () => {
      if (destroyed) return;
      destroyed = true;
      button.removeEventListener("click", onClick);
      if (deps.tooltip) {
        button.removeEventListener("mouseenter", onShowTooltip);
        button.removeEventListener("mouseleave", onScheduleHideTooltip);
        button.removeEventListener("focus", onShowTooltip);
        button.removeEventListener("blur", onHideTooltipNow);
        deps.tooltip.hideIfInside(button);
      }
      button.remove();
    },
  };
}

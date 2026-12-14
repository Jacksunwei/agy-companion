import type { TooltipController } from "../dom.ts";
import type { SidecarApiOutcome } from "../transport.ts";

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

export const DEV_DEBUG_TOOLS: readonly string[] = [];

export function mountDevDebugFooterControl(
  _deps: DevDebugFooterControlDeps,
): DevDebugFooterControl | null {
  return null;
}

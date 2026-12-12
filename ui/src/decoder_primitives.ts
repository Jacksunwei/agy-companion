export function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

export function asString(v: unknown): string | null {
  return typeof v === "string" ? v : null;
}

export function asNonEmptyString(v: unknown): string | null {
  const trimmed = typeof v === "string" ? v.trim() : "";
  return trimmed.length > 0 ? trimmed : null;
}

export function asFiniteNumber(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

export function asBoolean(v: unknown): boolean | null {
  return typeof v === "boolean" ? v : null;
}

export function asNullableString(v: unknown): string | null | undefined {
  if (v === null) return null;
  return typeof v === "string" ? v : undefined;
}

export function asNullableNumber(v: unknown): number | null | undefined {
  if (v === null) return null;
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

export function asOptionalNonNegativeNumber(v: unknown): number | null {
  const n = asFiniteNumber(v);
  return n !== null && n >= 0 ? n : null;
}

export function lenientOptionalString(v: unknown): string | null {
  return typeof v === "string" ? v : null;
}

export function lenientOptionalNumber(v: unknown): number | null {
  return asFiniteNumber(v);
}

export function lenientOptionalBoolean(v: unknown): boolean | null {
  return typeof v === "boolean" ? v : null;
}

export function clampPercent(n: number): number {
  return Math.max(0, Math.min(100, n));
}

export function formatCaughtError(err: unknown): string {
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message;
  }
  return "Request failed. Check the companion sidecar connection.";
}

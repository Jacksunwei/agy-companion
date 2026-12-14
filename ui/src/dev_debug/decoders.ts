import {
  asBoolean,
  asFiniteNumber,
  asNonEmptyString,
  isRecord,
} from "../decoder_primitives.ts";
import type { DebugConfigStatus } from "./types.ts";

export function parseDebugConfigStatus(raw: unknown): DebugConfigStatus | null {
  if (!isRecord(raw)) return null;
  const enabled = asBoolean(raw.enabled);
  const ttlSecs = asFiniteNumber(raw.ttl_secs);
  const configPath = asNonEmptyString(raw.config_path);
  const cacheDir = asNonEmptyString(raw.cache_dir);
  if (
    enabled === null ||
    ttlSecs === null ||
    !Number.isInteger(ttlSecs) ||
    ttlSecs <= 0 ||
    configPath === null ||
    cacheDir === null
  ) {
    return null;
  }
  return {
    enabled,
    ttl_secs: ttlSecs,
    config_path: configPath,
    cache_dir: cacheDir,
  };
}

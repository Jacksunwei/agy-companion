import rawEntries from "./whats_new.json" with { type: "json" };

export interface ParsedSemVer {
  major: number;
  minor: number;
  patch: number;
  prerelease: Array<number | string>;
}

export function parseSemVerStrict(raw: string): ParsedSemVer | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const dashIdx = trimmed.indexOf("-");
  const core = dashIdx === -1 ? trimmed : trimmed.slice(0, dashIdx);
  const preRaw = dashIdx === -1 ? null : trimmed.slice(dashIdx + 1);
  const parts = core.split(".");
  if (parts.length !== 3) return null;
  const nums: number[] = [];
  for (const part of parts) {
    if (!/^(0|[1-9][0-9]*)$/.test(part)) return null;
    const n = Number(part);
    if (!Number.isSafeInteger(n)) return null;
    nums.push(n);
  }
  const prerelease: Array<number | string> = [];
  if (preRaw !== null) {
    if (!preRaw) return null;
    for (const ident of preRaw.split(".")) {
      if (!ident || !/^[0-9A-Za-z-]+$/.test(ident)) return null;
      if (/^[0-9]+$/.test(ident)) {
        if (ident.length > 1 && ident.startsWith("0")) return null;
        const n = Number(ident);
        if (!Number.isSafeInteger(n)) return null;
        prerelease.push(n);
      } else {
        prerelease.push(ident);
      }
    }
  }
  return { major: nums[0], minor: nums[1], patch: nums[2], prerelease };
}

export function compareSemVer(a: string, b: string): number | null {
  const pa = parseSemVerStrict(a);
  const pb = parseSemVerStrict(b);
  if (!pa || !pb) return null;
  if (pa.major !== pb.major) return pa.major < pb.major ? -1 : 1;
  if (pa.minor !== pb.minor) return pa.minor < pb.minor ? -1 : 1;
  if (pa.patch !== pb.patch) return pa.patch < pb.patch ? -1 : 1;

  const aPre = pa.prerelease;
  const bPre = pb.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  if (aPre.length === 0) return 1;
  if (bPre.length === 0) return -1;

  const len = Math.min(aPre.length, bPre.length);
  for (let i = 0; i < len; i += 1) {
    const ai = aPre[i];
    const bi = bPre[i];
    if (ai === bi) continue;
    if (typeof ai === "number" && typeof bi === "number") {
      return ai < bi ? -1 : 1;
    }
    if (typeof ai === "number") return -1;
    if (typeof bi === "number") return 1;
    return ai < bi ? -1 : 1;
  }
  if (aPre.length === bPre.length) return 0;
  return aPre.length < bPre.length ? -1 : 1;
}

export function versionReachedOrExceeded(current: string, target: string | null): boolean {
  if (!target) return false;
  const cmp = compareSemVer(current, target);
  if (cmp !== null) return cmp >= 0;
  return current.trim() === target.trim();
}

export type WhatsNewKind = "new" | "improved";

export interface WhatsNewHighlight {
  kind: WhatsNewKind;
  title: string;
  detail: string;
}

export interface WhatsNewEntry {
  minor: string;
  prevLabel: string;
  compareUrl: string;
  highlights: ReadonlyArray<WhatsNewHighlight>;
}

export interface ResolvedWhatsNew {
  minor: string;
  isDev: boolean;
  heading: string;
  diffLabel: string;
  emptyNote: string | null;
  compareUrl: string;
  compareDisplayUrl: string;
  highlights: ReadonlyArray<WhatsNewHighlight>;
}

export const WHATS_NEW_RELEASES_URL =
  "https://github.com/Jacksunwei/agy-companion/blob/main/CHANGELOG.md";
export const WHATS_NEW_ENTRIES: ReadonlyArray<WhatsNewEntry> =
  rawEntries as ReadonlyArray<WhatsNewEntry>;

function formatDisplayUrl(url: string): string {
  return url.replace(/^https?:\/\//i, "");
}

function findPreviousKnownMinor(
  minor: string,
  entries: ReadonlyArray<WhatsNewEntry>,
): string | null {
  let bestMinor: string | null = null;
  const targetVer = `${minor}.0`;
  for (const entry of entries) {
    const candidateVer = `${entry.minor}.0`;
    const cmpTarget = compareSemVer(candidateVer, targetVer);
    if (cmpTarget === null || cmpTarget >= 0) continue;
    if (bestMinor === null) {
      bestMinor = entry.minor;
      continue;
    }
    const cmpBest = compareSemVer(candidateVer, `${bestMinor}.0`);
    if (cmpBest !== null && cmpBest > 0) {
      bestMinor = entry.minor;
    }
  }
  return bestMinor;
}

export function resolveWhatsNew(
  version: string,
  entries: ReadonlyArray<WhatsNewEntry> = WHATS_NEW_ENTRIES,
): ResolvedWhatsNew | null {
  const parsed = parseSemVerStrict(version);
  if (!parsed) return null;

  const minor = `${parsed.major}.${parsed.minor}`;
  const isDev = parsed.prerelease.length > 0;
  const core = `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  const entry = entries.find((e) => e.minor === minor);

  if (entry) {
    const isInauguralBaseline = entry.prevLabel.startsWith(`${minor}.`);
    const heading = isInauguralBaseline
      ? isDev
        ? `Highlights in ${minor} (dev)`
        : `Highlights in ${minor}`
      : isDev
        ? `What's new in ${minor} (dev)`
        : `What's new in ${minor}`;
    const diffLabel = isInauguralBaseline
      ? core === entry.prevLabel
        ? "Launch"
        : `${entry.prevLabel} \u2192 ${core}`
      : `${entry.prevLabel} \u2192 ${minor}`;

    return {
      minor,
      isDev,
      heading,
      diffLabel,
      emptyNote: null,
      compareUrl: entry.compareUrl,
      compareDisplayUrl: formatDisplayUrl(entry.compareUrl),
      highlights: entry.highlights,
    };
  }

  if (isDev) {
    const prevMinor = findPreviousKnownMinor(minor, entries);
    return {
      minor,
      isDev: true,
      heading: `What's new in ${minor} (dev)`,
      diffLabel: prevMinor ? `${prevMinor} \u2192 ${minor}` : `${minor} (dev)`,
      emptyNote: `In-progress ${minor} development build. Release highlights will be added before ${minor}.0.`,
      compareUrl: WHATS_NEW_RELEASES_URL,
      compareDisplayUrl: formatDisplayUrl(WHATS_NEW_RELEASES_URL),
      highlights: [],
    };
  }

  return null;
}

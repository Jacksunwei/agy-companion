import { compareSemVer, parseSemVerStrict } from "./types.ts";
import rawEntries from "./whats_new.json" with { type: "json" };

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

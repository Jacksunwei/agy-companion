import { DEFAULT_ENABLED_OPENROUTER_MODELS } from "./catalogs.ts";
import {
  attachFloatingPopoverEvents,
  hideQuotaPopover,
  hideQuotaPopoverIfInside,
} from "./codex_limits.ts";
import { el, svgEl } from "./dom.ts";
import {
  buildPopoverNodes,
  filterOpenRouterCatalog,
  findCatalogModel,
  formatCtx,
  formatModelPriceSummary,
  formatOpenRouterCodingReason,
  getZdrStarPopoverLines,
  hasCacheReadDiscount,
  hasColonModifier,
  isFreeOpenRouterModel,
  isValidOpenRouterSlug,
  toOpenRouterConfigModelId,
  type OpenRouterCatalogScopeUi,
} from "./openrouter_catalog.ts";
import type { OpenRouterModelInfo } from "./types.ts";

const MAX_TRAY_RESULTS = 40;

export interface OpenRouterSearchTrayDeps {
  scrollRoot: HTMLElement;
  onToggleModel: (modelId: string) => void;
  onEnableZdr: () => void;
  onRefreshCatalog: () => void;
}

export interface OpenRouterSearchTrayUpdateInput {
  canCall: boolean;
  writeBusy: boolean;
  zdrOnly: boolean;
  zdrFetched: boolean;
  zdrError: string | null;
  catalog: ReadonlyArray<OpenRouterModelInfo> | null;
  catalogLoading: boolean;
  catalogError: string | null;
  totalCount: number;
  codingReadyCount: number;
  enabledIds: ReadonlySet<string>;
  enabledList: ReadonlyArray<string>;
  catalogSig: string;
}

export interface OpenRouterSearchTrayController {
  root: HTMLElement;
  update: (input: OpenRouterSearchTrayUpdateInput) => void;
  close: () => void;
  isOpen: () => boolean;
  resetFreeFilter: () => void;
  destroy: () => void;
}

function createSearchSvg(): SVGElement {
  const s = svgEl("svg", { viewBox: "0 0 16 16", "aria-hidden": "true", focusable: "false" });
  s.append(
    svgEl("circle", { cx: 7, cy: 7, r: 4.5 }),
    svgEl("line", { x1: 10.6, y1: 10.6, x2: 14, y2: 14 }),
  );
  return s;
}

export function createOpenRouterSearchTray(
  deps: OpenRouterSearchTrayDeps,
): OpenRouterSearchTrayController {
  const searchWrap = el("div", "or-search-wrap");
  const searchBox = el("div", "or-search-box");
  const searchIc = el("span", "or-search-ic");
  searchIc.append(createSearchSvg());

  const searchInp = el("input", "inp or-search-inp");
  searchInp.id = "or-inline-search";
  searchInp.type = "text";
  searchInp.autocomplete = "off";
  searchInp.spellcheck = false;
  searchInp.setAttribute("role", "combobox");
  searchInp.setAttribute("aria-label", "Search OpenRouter models");
  searchInp.setAttribute("aria-autocomplete", "list");
  searchInp.setAttribute("aria-controls", "or-search-listbox");
  searchInp.setAttribute("aria-expanded", "false");

  const clearQueryBtn = el("button", "or-clear-q", "\u00d7");
  clearQueryBtn.type = "button";
  clearQueryBtn.title = "Clear search & filters";
  clearQueryBtn.setAttribute("aria-label", "Clear search and filters");
  clearQueryBtn.hidden = true;

  searchBox.append(searchIc, searchInp, clearQueryBtn);

  const tray = el("div", "or-tray is-below");
  tray.hidden = true;

  searchWrap.append(searchBox, tray);

  let currentZdrOnly = false;
  let currentZdrFetched = false;
  let currentCanCall = false;
  let currentWriteBusy = false;
  let currentCatalog: ReadonlyArray<OpenRouterModelInfo> | null = null;
  let currentCatalogLoading = false;
  let currentCatalogError: string | null = null;
  let currentZdrError: string | null = null;
  let currentTotalCount = 0;
  let currentCodingReadyCount = 0;
  let currentCatalogSig = "";
  let currentEnabledIds: ReadonlySet<string> = new Set(DEFAULT_ENABLED_OPENROUTER_MODELS);
  let currentEnabledList: ReadonlyArray<string> = DEFAULT_ENABLED_OPENROUTER_MODELS;

  let prevZdrOnly = false;
  let prevZdrFetched = false;
  let scope: OpenRouterCatalogScopeUi = "coding";
  let query = "";
  let visionOnly = false;
  let zdrFilter = false;
  let freeOnly = false;
  let trayOpen = false;
  let lastTrayAbove = false;
  let activeIdx = 0;
  let currentSlice: OpenRouterModelInfo[] = [];
  let lastTraySig = "";

  const hasActiveLocalFilters = (): boolean =>
    query.length > 0 || visionOnly || zdrFilter || freeOnly;

  const updateSearchPlaceholder = (): void => {
    const codingCount =
      currentCodingReadyCount > 0
        ? currentCodingReadyCount
        : currentCatalog !== null
          ? currentCatalog.filter((m) => m.coding_ready).length
          : 0;
    const totalCount =
      currentTotalCount > 0
        ? currentTotalCount
        : currentCatalog !== null
          ? currentCatalog.length
          : 0;
    if (scope === "coding") {
      searchInp.placeholder =
        codingCount > 0
          ? `Search ${codingCount} coding models or paste org/model\u2026`
          : "Search coding models or paste org/model\u2026";
    } else {
      searchInp.placeholder =
        totalCount > 0
          ? `Search all ${totalCount} OpenRouter models or paste org/model\u2026`
          : "Search OpenRouter models or paste org/model\u2026";
    }
  };

  const currentTraySig = (): string =>
    JSON.stringify([
      currentEnabledList,
      currentZdrOnly,
      currentZdrFetched,
      !currentCanCall || currentWriteBusy,
      currentCatalogSig,
      currentCatalogLoading,
      currentCatalogError,
      currentTotalCount,
      currentCodingReadyCount,
      currentZdrError,
      freeOnly,
    ]);

  const repositionTray = (): void => {
    if (!trayOpen || tray.hidden) return;
    const scrollContainer = deps.scrollRoot.closest(".pane-scroll");
    const winH =
      typeof window !== "undefined" && Number.isFinite(window.innerHeight) && window.innerHeight > 0
        ? window.innerHeight
        : 768;
    const scrollRect = scrollContainer
      ? scrollContainer.getBoundingClientRect()
      : { top: 0, bottom: winH };
    const boxRect = searchBox.getBoundingClientRect();
    const spaceBelow = Math.max(0, scrollRect.bottom - boxRect.bottom);
    const spaceAbove = Math.max(0, boxRect.top - scrollRect.top);

    const placeAbove = lastTrayAbove
      ? !(spaceBelow >= 264 || spaceAbove < spaceBelow - 16)
      : spaceBelow < 240 && spaceAbove > spaceBelow;

    lastTrayAbove = placeAbove;
    tray.classList.toggle("is-above", placeAbove);
    tray.classList.toggle("is-below", !placeAbove);

    const availSpace = placeAbove ? spaceAbove : spaceBelow;
    const cappedMax = Math.min(310, Math.max(140, Math.floor(availSpace - 12)));
    tray.style.maxHeight = `${cappedMax}px`;
  };

  const setTrayVisibility = (open: boolean): void => {
    const wasOpen = trayOpen;
    trayOpen = open;
    if (!open) {
      lastTrayAbove = false;
      hideQuotaPopoverIfInside(tray);
      lastTraySig = "";
    }
    tray.hidden = !open;
    searchInp.setAttribute("aria-expanded", String(open));
    if (open) {
      if (!wasOpen) {
        lastTraySig = currentTraySig();
      }
      repositionTray();
    }
  };

  const focusSearchEnd = (): void => {
    searchInp.focus();
    if (typeof searchInp.setSelectionRange === "function") {
      const len = searchInp.value.length;
      searchInp.setSelectionRange(len, len);
    }
  };

  const buildResultRow = (
    m: OpenRouterModelInfo,
    isActive: boolean,
  ): HTMLElement => {
    const canonicalId = toOpenRouterConfigModelId(m.id);
    const enabled = currentEnabledIds.has(canonicalId);
    const row = el("div", isActive ? "or-row is-active" : "or-row");
    row.setAttribute("role", "option");
    row.setAttribute("aria-selected", String(isActive));
    row.dataset.modelId = m.id;

    const main = el("div", "or-row-main");
    const top = el("div", "or-row-top");
    const idSpan = el("span", "or-row-id", m.id);
    attachFloatingPopoverEvents(idSpan, () => {
      const zdrLine = !currentZdrFetched
        ? "ZDR status: unknown (/endpoints/zdr unavailable)"
        : m.zdr_strict
          ? "ZDR: Strict Zero Data Retention endpoints available"
          : m.zdr_supported
            ? "ZDR*: Safety-retention ZDR endpoints only (0 strict)"
            : "ZDR: 0 ZDR endpoints";
      const lines = [
        `${formatCtx(m.context_length)} context${m.max_output_tokens ? ` \u00b7 ${formatCtx(m.max_output_tokens)} max out` : ""}`,
        `Input: ${m.supports_vision ? "Text + Image (Vision)" : "Text-only (no image paste)"}${m.supports_reasoning ? " \u00b7 Reasoning" : ""}`,
        hasCacheReadDiscount(m)
          ? "Prompt cache read discount supported"
          : "No prompt cache read discount",
        zdrLine,
      ];
      return buildPopoverNodes(
        m.name,
        formatModelPriceSummary(m),
        !m.coding_ready ? "is-warn" : "",
        lines,
      );
    });
    top.append(idSpan);
    main.append(top);

    const meta = el("div", "or-row-meta");
    meta.append(
      el("span", null, formatCtx(m.context_length)),
      el("span", null, "\u00b7"),
      el("span", null, formatModelPriceSummary(m)),
    );

    const badges = el("span", "or-row-badges");
    if (isFreeOpenRouterModel(m)) {
      badges.append(el("span", "or-mini-badge is-free", "Free"));
    }
    if (currentZdrFetched) {
      if (m.zdr_strict) {
        const zb = el("span", "or-mini-badge is-zdr", "ZDR");
        zb.title = "Strict Zero Data Retention endpoints available";
        badges.append(zb);
      } else if (m.zdr_supported) {
        const zsb = el("span", "or-mini-badge is-zdr-star", "ZDR*");
        zsb.setAttribute("tabindex", "0");
        attachFloatingPopoverEvents(zsb, () =>
          buildPopoverNodes(`${m.name} \u2014 ZDR*`, "Safety Retention", "", getZdrStarPopoverLines()),
        );
        badges.append(zsb);
      }
    }
    if (hasColonModifier(m.id, "tee")) {
      badges.append(el("span", "or-mini-badge is-tee", "TEE"));
    }
    if (m.supports_vision) {
      badges.append(el("span", "or-mini-badge", "Vision"));
    } else if (m.coding_ready) {
      const tb = el("span", "or-mini-badge is-muted", "Text-only");
      tb.title = "Does not accept image input (screenshots / mockups)";
      badges.append(tb);
    }
    if (m.supports_reasoning) {
      badges.append(el("span", "or-mini-badge", "Think"));
    }
    if (!m.coding_ready) {
      for (const reason of m.coding_filter_reasons) {
        badges.append(
          el("span", "or-mini-badge is-warn", `\u26a0 ${formatOpenRouterCodingReason(reason)}`),
        );
      }
    }
    meta.append(badges);
    main.append(meta);

    const btn = el(
      "button",
      enabled ? "btn btn-sm" : "btn btn-primary btn-sm",
      enabled ? "\u2713 Added" : "+ Add",
    );
    btn.type = "button";
    btn.disabled = !currentCanCall || currentWriteBusy;
    btn.addEventListener("mousedown", (e) => e.preventDefault());
    btn.addEventListener("click", () => {
      if (!currentCanCall || currentWriteBusy) return;
      hideQuotaPopover();
      deps.onToggleModel(canonicalId);
    });

    row.append(main, btn);
    return row;
  };

  const buildCustomSlugFallbackRow = (
    rawQuery: string,
    effectiveZdr: boolean,
    effectiveFree: boolean,
  ): HTMLElement | null => {
    const trimmed = rawQuery.trim();
    if (!isValidOpenRouterSlug(trimmed)) return null;

    const known = findCatalogModel(currentCatalog, trimmed);
    const displayId = known ? known.id : trimmed;
    const canonicalId = toOpenRouterConfigModelId(displayId);
    const enabled = currentEnabledIds.has(canonicalId);

    if (known) {
      const hiddenByCoding = scope === "coding" && !known.coding_ready;
      const hiddenByZdr = effectiveZdr && currentZdrFetched && !known.zdr_supported;
      const hiddenByVision = visionOnly && !known.supports_vision;
      const hiddenByFree = effectiveFree && !isFreeOpenRouterModel(known);
      if (!hiddenByCoding && !hiddenByZdr && !hiddenByVision && !hiddenByFree) {
        return null;
      }

      const row = el("div", "or-row");
      const main = el("div", "or-row-main");
      const top = el("div", "or-row-top");
      top.append(el("span", "or-row-id", displayId));
      main.append(top);

      const hiddenReasons: string[] = [];
      if (hiddenByCoding) hiddenReasons.push("Coding-ready");
      if (hiddenByZdr) hiddenReasons.push("ZDR");
      if (hiddenByVision) hiddenReasons.push("Vision (Text-only)");
      if (hiddenByFree) hiddenReasons.push(":free");

      const meta = el("div", "or-row-meta");
      meta.append(
        el(
          "span",
          null,
          `${formatCtx(known.context_length)} \u00b7 ${formatModelPriceSummary(known)} \u00b7 Hidden by ${hiddenReasons.join(" & ")} filter`,
        ),
      );

      const badges = el("span", "or-row-badges");
      if (isFreeOpenRouterModel(known)) {
        badges.append(el("span", "or-mini-badge is-free", "Free"));
      }
      if (currentZdrFetched) {
        if (known.zdr_strict) {
          badges.append(el("span", "or-mini-badge is-zdr", "ZDR"));
        } else if (known.zdr_supported) {
          badges.append(el("span", "or-mini-badge is-zdr-star", "ZDR*"));
        }
      }
      if (!known.coding_ready) {
        for (const r of known.coding_filter_reasons) {
          badges.append(
            el("span", "or-mini-badge is-warn", `\u26a0 ${formatOpenRouterCodingReason(r)}`),
          );
        }
      }
      if (effectiveZdr && currentZdrFetched && !known.zdr_supported) {
        badges.append(el("span", "or-mini-badge is-warn", "\u26a0 No ZDR"));
      }
      if (badges.childNodes.length > 0) meta.append(badges);
      main.append(meta);

      const btn = el(
        "button",
        enabled ? "btn btn-sm" : "btn btn-primary btn-sm",
        enabled ? "\u2713 Added" : "+ Add anyway",
      );
      btn.type = "button";
      btn.disabled = !currentCanCall || currentWriteBusy;
      btn.addEventListener("mousedown", (e) => e.preventDefault());
      btn.addEventListener("click", () => {
        if (!currentCanCall || currentWriteBusy) return;
        hideQuotaPopover();
        deps.onToggleModel(canonicalId);
      });

      row.append(main, btn);
      return row;
    }

    // Uncached custom slug
    const isFreeSlug = hasColonModifier(canonicalId, "free");
    const row = el("div", "or-row");
    const main = el("div", "or-row-main");
    const top = el("div", "or-row-top");
    top.append(el("span", "or-row-id", canonicalId));
    main.append(top);

    const meta = el("div", "or-row-meta");
    const badges = el("span", "or-row-badges");
    if (effectiveZdr) {
      if (isFreeSlug) {
        meta.append(
          el(
            "span",
            null,
            "Not in cached catalog \u00b7 :free models have no ZDR endpoints and will return HTTP 404 while ZDR is on",
          ),
        );
        badges.append(el("span", "or-mini-badge is-warn", "\u26a0 No ZDR (:free)"));
      } else {
        meta.append(
          el(
            "span",
            null,
            "Not in cached catalog \u00b7 outbound requests enforce ZDR and will return HTTP 404 if no ZDR endpoint exists",
          ),
        );
        badges.append(el("span", "or-mini-badge is-warn", "\u26a0 ZDR unverified"));
      }
    } else {
      meta.append(el("span", null, "Custom model ID \u00b7 not in cached catalog"));
    }

    if (canonicalId.toLowerCase().startsWith("openrouter/")) {
      badges.append(el("span", "or-mini-badge is-warn", "\u26a0 Meta-router"));
    }
    if (hasColonModifier(canonicalId, "online")) {
      badges.append(el("span", "or-mini-badge is-warn", "\u26a0 Web search $"));
    }
    if (hasColonModifier(canonicalId, "batch")) {
      badges.append(el("span", "or-mini-badge is-warn", "\u26a0 Batch queue"));
    }
    if (badges.childNodes.length > 0) meta.append(badges);
    main.append(meta);

    const btn = el(
      "button",
      enabled ? "btn btn-sm" : "btn btn-primary btn-sm",
      enabled ? "\u2713 Added" : "+ Add custom",
    );
    btn.type = "button";
    btn.disabled = !currentCanCall || currentWriteBusy;
    btn.addEventListener("mousedown", (e) => e.preventDefault());
    btn.addEventListener("click", () => {
      if (!currentCanCall || currentWriteBusy) return;
      hideQuotaPopover();
      deps.onToggleModel(canonicalId);
    });

    row.append(main, btn);
    return row;
  };

  const renderTrayBody = (scrollMode: "reset" | "keep" | "scroll-active"): void => {
    hideQuotaPopoverIfInside(tray);
    const prevList = tray.querySelector(".or-results") as HTMLElement | null;
    const prevListScrollTop = prevList ? prevList.scrollTop : 0;

    tray.replaceChildren();
    clearQueryBtn.hidden = !hasActiveLocalFilters();
    updateSearchPlaceholder();

    const zdrOutage = currentCatalog !== null && !currentZdrFetched;
    const zdrLocked = currentZdrOnly && currentZdrFetched;
    const effectiveZdr = currentZdrFetched && (currentZdrOnly || zdrFilter);
    const freeDisabled = effectiveZdr;
    const effectiveFree = !freeDisabled && freeOnly;

    // Non-overlapping flex-column header bar (.or-tray-bar { flex: none })
    const bar = el("div", "or-tray-bar");

    const seg = el("div", "or-scope-seg");
    seg.setAttribute("role", "group");
    seg.setAttribute("aria-label", "Catalog filter scope");

    const codingCount =
      currentCodingReadyCount > 0
        ? currentCodingReadyCount
        : currentCatalog !== null
          ? currentCatalog.filter((m) => m.coding_ready).length
          : 0;
    const totalCount =
      currentTotalCount > 0
        ? currentTotalCount
        : currentCatalog !== null
          ? currentCatalog.length
          : 0;

    const codingBtn = el(
      "button",
      null,
      codingCount > 0 ? `Coding-ready ${codingCount}` : "Coding-ready",
    );
    codingBtn.type = "button";
    codingBtn.dataset.scope = "coding";
    codingBtn.setAttribute("aria-pressed", String(scope === "coding"));
    codingBtn.addEventListener("mousedown", (e) => e.preventDefault());
    codingBtn.addEventListener("click", () => {
      scope = "coding";
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    const allBtn = el("button", null, totalCount > 0 ? `All ${totalCount}` : "All");
    allBtn.type = "button";
    allBtn.dataset.scope = "all";
    allBtn.setAttribute("aria-pressed", String(scope === "all"));
    allBtn.addEventListener("mousedown", (e) => e.preventDefault());
    allBtn.addEventListener("click", () => {
      scope = "all";
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    seg.append(codingBtn, allBtn);

    const pills = el("div", "or-tray-pills");

    const visionBtn = el("button", "or-pill", "Vision");
    visionBtn.type = "button";
    visionBtn.dataset.pill = "vision";
    visionBtn.title = "Filter models accepting image input";
    visionBtn.setAttribute("aria-pressed", String(visionOnly));
    visionBtn.addEventListener("mousedown", (e) => e.preventDefault());
    visionBtn.addEventListener("click", () => {
      visionOnly = !visionOnly;
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    const zdrBtn = el(
      "button",
      zdrLocked ? "or-pill is-zdr-locked" : "or-pill",
      zdrLocked ? "\ud83d\udd12 ZDR" : "ZDR",
    );
    zdrBtn.type = "button";
    zdrBtn.dataset.pill = "zdr";
    zdrBtn.setAttribute("aria-pressed", String(effectiveZdr));
    if (!currentZdrFetched) {
      zdrBtn.disabled = true;
      zdrBtn.title = "ZDR endpoint list unavailable";
    } else if (zdrLocked) {
      zdrBtn.setAttribute("aria-disabled", "true");
      zdrBtn.title = "Enforced by Zero Data Retention setting above \u2014 turn off ZDR above to unlock";
    } else {
      zdrBtn.title = "Filter models with active ZDR endpoints";
    }
    zdrBtn.addEventListener("mousedown", (e) => e.preventDefault());
    zdrBtn.addEventListener("click", () => {
      if (!currentZdrFetched || zdrLocked) return;
      zdrFilter = !zdrFilter;
      if (zdrFilter) {
        freeOnly = false;
      }
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    const freeBtn = el("button", "or-pill", ":free");
    freeBtn.type = "button";
    freeBtn.dataset.pill = "free";
    freeBtn.disabled = freeDisabled;
    freeBtn.setAttribute("aria-pressed", String(effectiveFree));
    freeBtn.title = freeDisabled
      ? "No :free coding models support ZDR"
      : "Filter free coding models ($0/$0)";
    freeBtn.addEventListener("mousedown", (e) => e.preventDefault());
    freeBtn.addEventListener("click", () => {
      if (freeDisabled) return;
      freeOnly = !freeOnly;
      activeIdx = 0;
      renderTrayBody("reset");
      focusSearchEnd();
    });

    pills.append(visionBtn, zdrBtn, freeBtn);
    bar.append(seg, pills);
    tray.append(bar);

    // Optional ZDR tip / cold-start outage notice inside tray (flex: none)
    if (zdrOutage) {
      const tip = el("div", "or-zdr-tip is-warn");
      tip.append(
        el(
          "span",
          null,
          currentZdrOnly
            ? "ZDR endpoint list unavailable \u2014 outbound requests still enforce ZDR"
            : "ZDR endpoint list unavailable \u2014 ZDR badges & filter paused",
        ),
      );
      const retryBtn = el("button", "lnk", "Retry");
      retryBtn.type = "button";
      retryBtn.disabled = !currentCanCall || currentCatalogLoading;
      retryBtn.addEventListener("mousedown", (e) => e.preventDefault());
      retryBtn.addEventListener("click", () => deps.onRefreshCatalog());
      tip.append(retryBtn);
      tray.append(tip);
    } else if (!currentZdrOnly && zdrFilter && currentZdrFetched) {
      const tip = el("div", "or-zdr-tip");
      tip.append(
        el(
          "span",
          null,
          "Filter only \u2014 turn on Zero Data Retention above to enforce ZDR on requests.",
        ),
      );
      const enableZdrBtn = el("button", "lnk", "Enable ZDR");
      enableZdrBtn.type = "button";
      enableZdrBtn.disabled = !currentCanCall || currentWriteBusy;
      enableZdrBtn.addEventListener("mousedown", (e) => e.preventDefault());
      enableZdrBtn.addEventListener("click", () => {
        freeOnly = false;
        deps.onEnableZdr();
      });
      tip.append(enableZdrBtn);
      tray.append(tip);
    }

    const list = el("div", "or-results");
    list.id = "or-search-listbox";
    list.setAttribute("role", "listbox");

    let activeRowEl: HTMLElement | null = null;
    let hiddenCount = 0;

    if (currentCatalog === null) {
      currentSlice = [];
      if (currentCatalogLoading) {
        list.append(el("div", "or-empty-msg", "Loading OpenRouter catalog\u2026"));
      } else if (currentCatalogError) {
        const errMsg = el("div", "or-empty-msg", currentCatalogError);
        list.append(errMsg);
      } else {
        list.append(el("div", "or-empty-msg", "Catalog not loaded yet."));
      }
      const fallbackRow = buildCustomSlugFallbackRow(query, effectiveZdr, effectiveFree);
      if (fallbackRow) list.append(fallbackRow);
    } else {
      const filtered = filterOpenRouterCatalog(currentCatalog, query, scope, {
        vision: visionOnly,
        zdr: effectiveZdr,
        free: effectiveFree,
        zdrFetched: currentZdrFetched,
      });
      hiddenCount = filtered.hiddenCount;
      currentSlice = filtered.visible.slice(0, MAX_TRAY_RESULTS);
      if (activeIdx >= currentSlice.length) {
        activeIdx = 0;
      }

      if (currentSlice.length > 0) {
        currentSlice.forEach((m, idx) => {
          const rowEl = buildResultRow(m, idx === activeIdx);
          if (idx === activeIdx) activeRowEl = rowEl;
          list.append(rowEl);
        });
      } else {
        const fallbackRow = buildCustomSlugFallbackRow(query, effectiveZdr, effectiveFree);
        if (fallbackRow) {
          list.append(fallbackRow);
        } else {
          const trimmedQ = query.trim();
          list.append(
            el(
              "div",
              "or-empty-msg",
              trimmedQ
                ? `No ${scope === "coding" ? "coding-ready " : ""}${effectiveZdr ? "ZDR " : ""}${visionOnly ? "vision " : ""}${effectiveFree ? "free " : ""}models match "${trimmedQ}".`
                : "No matching models for current filters.",
            ),
          );
        }
      }

      if (currentSlice.length > 0) {
        const fallbackRow = buildCustomSlugFallbackRow(query, effectiveZdr, effectiveFree);
        if (fallbackRow) list.append(fallbackRow);
      }
    }

    tray.append(list);

    // Optional hidden-match footer (flex: none)
    if (scope === "coding" && hiddenCount > 0) {
      const hintBar = el("div", "or-hint-banner");
      hintBar.append(
        el(
          "span",
          null,
          `${hiddenCount} match${hiddenCount === 1 ? "" : "es"} hidden by Coding-ready filter`,
        ),
      );
      const showAllBtn = el("button", "lnk", "Show all");
      showAllBtn.type = "button";
      showAllBtn.addEventListener("mousedown", (e) => e.preventDefault());
      showAllBtn.addEventListener("click", () => {
        scope = "all";
        activeIdx = 0;
        renderTrayBody("reset");
        focusSearchEnd();
      });
      hintBar.append(showAllBtn);
      tray.append(hintBar);
    }

    // Strict inner-list scroll math (NEVER scrollIntoView!)
    if (scrollMode === "scroll-active" && activeRowEl) {
      list.scrollTop = prevListScrollTop;
      const rowTop = (activeRowEl as HTMLElement).offsetTop;
      const rowBottom = rowTop + (activeRowEl as HTMLElement).offsetHeight;
      if (rowTop < list.scrollTop) {
        list.scrollTop = rowTop;
      } else if (list.clientHeight > 0 && rowBottom > list.scrollTop + list.clientHeight) {
        list.scrollTop = rowBottom - list.clientHeight;
      }
    } else if (scrollMode === "keep") {
      list.scrollTop = prevListScrollTop;
    } else {
      list.scrollTop = 0;
    }

    if (trayOpen) {
      lastTraySig = currentTraySig();
      repositionTray();
    }
  };

  // Search box events (registered once)
  const openTray = (): void => {
    if (!trayOpen) {
      setTrayVisibility(true);
      lastTraySig = currentTraySig();
      renderTrayBody("reset");
    } else {
      repositionTray();
    }
  };

  searchInp.addEventListener("focus", openTray);
  searchInp.addEventListener("click", openTray);
  searchInp.addEventListener("input", () => {
    query = searchInp.value;
    activeIdx = 0;
    setTrayVisibility(true);
    renderTrayBody("reset");
  });
  searchInp.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (!trayOpen) {
        setTrayVisibility(true);
        renderTrayBody("scroll-active");
        return;
      }
      if (currentSlice.length > 0) {
        activeIdx = (activeIdx + 1) % currentSlice.length;
        renderTrayBody("scroll-active");
      }
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      if (!trayOpen) {
        setTrayVisibility(true);
        renderTrayBody("scroll-active");
        return;
      }
      if (currentSlice.length > 0) {
        activeIdx = (activeIdx - 1 + currentSlice.length) % currentSlice.length;
        renderTrayBody("scroll-active");
      }
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (!trayOpen) {
        setTrayVisibility(true);
        renderTrayBody("scroll-active");
        return;
      }
      if (!currentCanCall || currentWriteBusy) return;
      if (currentSlice[activeIdx]) {
        deps.onToggleModel(toOpenRouterConfigModelId(currentSlice[activeIdx].id));
      } else if (isValidOpenRouterSlug(query)) {
        const known = findCatalogModel(currentCatalog, query);
        deps.onToggleModel(toOpenRouterConfigModelId(known ? known.id : query.trim()));
      }
    } else if (event.key === "Escape") {
      if (trayOpen) {
        event.preventDefault();
        event.stopPropagation();
        setTrayVisibility(false);
      }
    }
  });

  clearQueryBtn.addEventListener("mousedown", (e) => e.preventDefault());
  clearQueryBtn.addEventListener("click", () => {
    query = "";
    searchInp.value = "";
    visionOnly = false;
    zdrFilter = false;
    freeOnly = false;
    activeIdx = 0;
    setTrayVisibility(true);
    renderTrayBody("reset");
    focusSearchEnd();
  });

  // Single controller-owned global listeners (never duplicated on re-render)
  const onDocumentMouseDown = (event: Event): void => {
    if (!trayOpen) return;
    const target = event.target as Node | null;
    if (target && !searchWrap.contains(target)) {
      setTrayVisibility(false);
    }
  };
  const onDocumentScroll = (event: Event): void => {
    if (!trayOpen) return;
    const target = event.target as Node | null;
    if (target && tray.contains(target)) return;
    repositionTray();
  };
  const onWindowResize = (): void => {
    if (!trayOpen) return;
    repositionTray();
  };

  if (typeof document !== "undefined") {
    document.addEventListener("mousedown", onDocumentMouseDown);
    document.addEventListener("scroll", onDocumentScroll, { capture: true, passive: true });
  }
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("resize", onWindowResize);
  }

  const update = (input: OpenRouterSearchTrayUpdateInput): void => {
    if ((input.zdrOnly && !prevZdrOnly) || (input.zdrOnly && input.zdrFetched && !prevZdrFetched)) {
      freeOnly = false;
    }
    prevZdrOnly = input.zdrOnly;
    prevZdrFetched = input.zdrFetched;

    currentZdrOnly = input.zdrOnly;
    currentZdrFetched = input.zdrFetched;
    currentCanCall = input.canCall;
    currentWriteBusy = input.writeBusy;
    currentCatalog = input.catalog;
    currentCatalogLoading = input.catalogLoading;
    currentCatalogError = input.catalogError;
    currentZdrError = input.zdrError;
    currentTotalCount = input.totalCount;
    currentCodingReadyCount = input.codingReadyCount;
    currentCatalogSig = input.catalogSig;
    currentEnabledIds = input.enabledIds;
    currentEnabledList = input.enabledList;

    updateSearchPlaceholder();
    const traySig = currentTraySig();
    if (trayOpen && traySig !== lastTraySig) {
      lastTraySig = traySig;
      renderTrayBody("keep");
    } else if (!trayOpen) {
      lastTraySig = "";
    }
  };

  const destroy = (): void => {
    hideQuotaPopoverIfInside(searchWrap);
    if (typeof document !== "undefined") {
      document.removeEventListener("mousedown", onDocumentMouseDown);
      document.removeEventListener("scroll", onDocumentScroll, true);
    }
    if (typeof window !== "undefined" && typeof window.removeEventListener === "function") {
      window.removeEventListener("resize", onWindowResize);
    }
  };

  return {
    root: searchWrap,
    update,
    close: () => setTrayVisibility(false),
    isOpen: () => trayOpen,
    resetFreeFilter: () => {
      freeOnly = false;
    },
    destroy,
  };
}

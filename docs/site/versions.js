(() => {
  const CACHE_KEY = "agyc_pkg_versions_v1";
  const CACHE_TTL_MS = 15 * 60 * 1000;
  const SEMVER_RE = /^v?[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$/;
  const LABELS = { github: "GitHub", npm: "npm", pypi: "PyPI" };

  const els = {
    github: document.querySelector('[data-pkg-ver="github"]'),
    npm: document.querySelector('[data-pkg-ver="npm"]'),
    pypi: document.querySelector('[data-pkg-ver="pypi"]')
  };

  if (!els.github && !els.npm && !els.pypi) return;

  const normalizeVersion = (raw) => {
    if (typeof raw !== "string") return null;
    const trimmed = raw.trim();
    if (!SEMVER_RE.test(trimmed)) return null;
    return trimmed.startsWith("v") ? trimmed : "v" + trimmed;
  };

  const applyVersion = (key, rawVersion) => {
    const el = els[key];
    const version = normalizeVersion(rawVersion);
    if (!el || !version) return;
    el.textContent = version;
    const link = el.closest("a");
    if (link) {
      const label = LABELS[key] + " \u00b7 " + version;
      link.setAttribute("title", label);
      link.setAttribute("aria-label", label);
    }
  };

  const readCache = () => {
    try {
      const raw = sessionStorage.getItem(CACHE_KEY);
      if (!raw) return null;
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object" || typeof parsed.ts !== "number") return null;
      if (Date.now() - parsed.ts > CACHE_TTL_MS) return null;
      return parsed.versions && typeof parsed.versions === "object" ? parsed.versions : null;
    } catch {
      return null;
    }
  };

  const writeCache = (versions) => {
    try {
      sessionStorage.setItem(CACHE_KEY, JSON.stringify({ ts: Date.now(), versions }));
    } catch {
      // Ignore storage failures in restricted browsing modes.
    }
  };

  const cached = readCache();
  if (cached) {
    Object.keys(LABELS).forEach((key) => applyVersion(key, cached[key]));
    return;
  }

  const fetchJson = async (url) => {
    const controller = typeof AbortController === "function" ? new AbortController() : null;
    const timer = controller ? setTimeout(() => controller.abort(), 5000) : null;
    try {
      const res = await fetch(url, {
        headers: { Accept: "application/json" },
        signal: controller ? controller.signal : undefined
      });
      if (!res.ok) return null;
      return await res.json();
    } catch {
      return null;
    } finally {
      if (timer) clearTimeout(timer);
    }
  };

  const sources = [
    ["github", "https://api.github.com/repos/Jacksunwei/agy-companion/releases/latest", (d) => d && d.tag_name],
    ["npm", "https://registry.npmjs.org/agy-companion/latest", (d) => d && d.version],
    ["pypi", "https://pypi.org/pypi/agy-companion/json", (d) => d && d.info && d.info.version]
  ];

  Promise.all(
    sources.map(async ([key, url, pick]) => {
      if (!els[key]) return [key, null];
      const data = await fetchJson(url);
      const ver = normalizeVersion(pick(data));
      if (ver) applyVersion(key, ver);
      return [key, ver];
    })
  ).then((entries) => {
    const resolved = {};
    let count = 0;
    entries.forEach(([key, ver]) => {
      if (ver) {
        resolved[key] = ver;
        count += 1;
      }
    });
    if (count > 0) writeCache(resolved);
  }).catch(() => {});
})();

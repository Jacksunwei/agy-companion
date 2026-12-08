"""Lean headless Chrome CDP UI smoke suite (`--suite ui-smoke`).

Renders the compiled `ui/dist/index.html` inside a pure-stdlib loopback mock
Sidecar Web UI host and verifies:
1. Multi-viewport (`360px`/`460px`/`760px`) × Dark/Light × 3-tab rendering,
   full-width single-column `.content-wrap` layout, zero horizontal overflow, zero
   legacy copy tokens, WCAG AA `>= 4.5:1` contrast (incl. Light `--brand`
   `#1558b0` on `.lnk` and enabled `button.btn-primary`), and zero console errors.
2. Health-only `Live` footer popover (required vs forbidden rows), `Escape`
   dismissal, right-side `XX MB RAM` telemetry, and offline RAM hiding + `Issue`.
"""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
import os
import re
import time
from typing import Any

from cdp_smoke import (
    ChromeBrowser,
    UiCdpSession,
    parse_css_rgb,
    require_chrome_or_skip,
    wcag_contrast_ratio,
)
from harness import E2ETestCase, find_free_port, http_raw_request
from mock_gemini import JsonAction


_MOCK_PROXY_PORT = 24999
_FORBIDDEN_COPY_TOKENS: tuple[str, ...] = (
    "CloudCode",
    "Jetski",
    "Auto \u2192 Workspace",
    "Restart required",
    "Coming Soon",
)
_SUPPORTED_MODELS: list[dict[str, str]] = [
    {"id": "gemini-4-carbon", "display_name": "Gemini 4 Carbon", "short_label": "4 Carbon"},
    {"id": "gemini-4-neon", "display_name": "Gemini 4 Neon", "short_label": "4 Neon"},
    {"id": "gemini-4-hydrogen", "display_name": "Gemini 4 Hydrogen", "short_label": "4 Hydrogen"},
    {"id": "gemini-4-argon", "display_name": "Gemini 4 Argon", "short_label": "4 Argon"},
    {"id": "gemini-3.8-flash", "display_name": "Gemini 3.8 Flash", "short_label": "3.8 Flash"},
]
_SUPPORTED_CODEX_MODELS: list[dict[str, str]] = [
    {"id": "gpt-6.2-astra", "display_name": "GPT-6.2 Astra", "short_label": "6.2 Astra"},
    {"id": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "short_label": "6.2 Sol"},
    {"id": "gpt-6.1-terra", "display_name": "GPT-6.1 Terra", "short_label": "6.1 Terra"},
    {"id": "gpt-6-luna", "display_name": "GPT-6 Luna", "short_label": "6 Luna"},
]


def _make_snapshot(
    *,
    reachable: bool = True,
    rss_bytes: int | None = 25_165_824,
    error: str | None = None,
    codex_authenticated: bool = False,
    codex_plan_type: str | None = None,
    codex_account_hint: str | None = None,
) -> dict[str, Any]:
    stats: dict[str, Any] | None = None
    if reachable:
        stats = {
            "usage": {
                "requests": 2,
                "prompt_tokens": 4_000,
                "cached_tokens": 2_500,
                "output_tokens": 800,
                "reasoning_tokens": 160,
                "cache_hit_ratio": 0.625,
            },
            "cloudcode": {
                "mode": "auto",
                "resolved_upstream": "https://cloudcode-pa.googleapis.com",
                "last_catalog_refresh_at_ms": 1_747_299_990_000,
                "last_catalog_included_proxy_models": True,
            },
            "proxy_rss_bytes": rss_bytes,
            "recent_calls": [
                {
                    "timestamp_ms": 1_747_300_000_000,
                    "provider": "antigravity",
                    "source": "builtin",
                    "model": "gemini-3.8-pro",
                    "input_tokens": 1_000,
                    "cached_tokens": 0,
                    "output_tokens": 200,
                    "reasoning_tokens": 40,
                    "latency_ms": 320,
                    "cold_start": True,
                    "cache_break": False,
                },
                {
                    "timestamp_ms": 1_747_300_060_000,
                    "provider": "gemini",
                    "source": "proxy",
                    "model": "gemini-4-carbon",
                    "input_tokens": 3_000,
                    "cached_tokens": 2_500,
                    "output_tokens": 600,
                    "reasoning_tokens": 120,
                    "latency_ms": 480,
                    "cold_start": False,
                    "cache_break": False,
                },
            ],
            "by_model": [
                {
                    "provider": "gemini",
                    "source": "proxy",
                    "model": "gemini-4-carbon",
                    "requests": 1,
                    "input_tokens": 3_000,
                    "cached_tokens": 2_500,
                    "output_tokens": 600,
                    "reasoning_tokens": 120,
                    "total_latency_ms": 480,
                },
                {
                    "provider": "antigravity",
                    "source": "builtin",
                    "model": "gemini-3.8-pro",
                    "requests": 1,
                    "input_tokens": 1_000,
                    "cached_tokens": 0,
                    "output_tokens": 200,
                    "reasoning_tokens": 40,
                    "total_latency_ms": 320,
                },
            ],
        }
    return {
        "config": {
            "schema_version": 1,
            "proxy": {"host": "127.0.0.1", "port": _MOCK_PROXY_PORT},
            "cloudcode": {"upstream": "auto"},
            "providers": {
                "gemini": {
                    "base_url": "https://generativelanguage.googleapis.com",
                    "default_model": "gemini-4-hydrogen",
                    "enabled_models": ["gemini-4-carbon", "gemini-4-neon", "gemini-4-hydrogen"],
                    "timeout_secs": 900,
                    "api_key_configured": True,
                    "api_key_hint": "test...1234",
                },
                "codex": {
                    "base_url": "https://chatgpt.com/backend-api/codex",
                    "default_model": "gpt-6.2-sol",
                    "enabled_models": ["gpt-6.2-astra", "gpt-6.2-sol"],
                    "timeout_secs": 900,
                    "authenticated": codex_authenticated,
                    "account_hint": codex_account_hint,
                    "plan_type": codex_plan_type,
                    "expires_at_ms": None,
                },
            },
            "launcher_auto_start": True,
        },
        "binary_version": "0.1.0",
        "proxy": {
            "reachable": reachable,
            "status": "ok" if reachable else "offline",
            "version": "0.1.0" if reachable else None,
            "protocol_version": 1 if reachable else None,
            "error": error,
        },
        "version_skew": False,
        "stats": stats,
        "launcher_integration": {
            "state": "active",
            "enabled": True,
            "hybrid_active": reachable,
            "shell": "zsh",
            "rc_path": "/Users/dev/.zlogin",
            "env_script_path": "/Users/dev/.local/share/agy-companion/env.sh",
            "binary_path": "/Users/dev/.local/share/agy-companion/bin/agy-companion",
            "symlink_target": None,
            "manual_snippet": None,
            "message": None,
        },
        "cloudcode": {
            "mode": "auto",
            "configured_upstream": "auto",
            "resolved_upstream": "https://cloudcode-pa.googleapis.com",
        },
        "supported_models": _SUPPORTED_MODELS,
        "supported_codex_models": _SUPPORTED_CODEX_MODELS,
        "codex_login_pending": False,
        "platform": "macos",
        "account_plan": {"mode": "auto", "resolved": "organization"},
        "proxy_rss_bytes": rss_bytes,
        "last_catalog_refresh_at_ms": 1_747_299_990_000 if reachable else None,
    }


def _make_usage_7d() -> dict[str, Any]:
    return {
        "range": "7d",
        "since_utc": "2026-05-09T00:00:00Z",
        "totals": {
            "label": "",
            "requests": 3,
            "input_tokens": 3_500,
            "cached_tokens": 2_000,
            "output_tokens": 850,
            "reasoning_tokens": 170,
        },
        "buckets": [
            {"label": "2026-05-12", "requests": 1, "input_tokens": 500, "cached_tokens": 100, "output_tokens": 150, "reasoning_tokens": 20},
            {"label": "2026-05-15", "requests": 2, "input_tokens": 3_000, "cached_tokens": 1_900, "output_tokens": 700, "reasoning_tokens": 150},
        ],
        "by_model": [
            {"key": "gemini-4-carbon", "provider": "gemini", "source": "proxy", "model_count": None, "requests": 1, "input_tokens": 2_000, "cached_tokens": 1_500, "output_tokens": 500, "reasoning_tokens": 100, "avg_latency_ms": 500},
            {"key": "gemini-3.8-pro", "provider": "antigravity", "source": "builtin", "model_count": None, "requests": 1, "input_tokens": 1_000, "cached_tokens": 400, "output_tokens": 200, "reasoning_tokens": 50, "avg_latency_ms": 300},
        ],
        "by_provider": [
            {"key": "gemini", "provider": "gemini", "source": None, "model_count": 1, "requests": 2, "input_tokens": 2_500, "cached_tokens": 1_600, "output_tokens": 650, "reasoning_tokens": 120, "avg_latency_ms": 300},
            {"key": "antigravity", "provider": "antigravity", "source": None, "model_count": 1, "requests": 1, "input_tokens": 1_000, "cached_tokens": 400, "output_tokens": 200, "reasoning_tokens": 50, "avg_latency_ms": 300},
        ],
        "by_project": [
            {"key": "agy:proj-acme-web", "provider": "", "source": None, "project_display_name": "acme-web", "model_count": 1, "requests": 1, "input_tokens": 2_000, "cached_tokens": 1_500, "output_tokens": 500, "reasoning_tokens": 100, "avg_latency_ms": 500},
            {"key": "agy:proj-acme-cloud", "provider": "", "source": None, "project_display_name": "acme-org/cloud-app", "model_count": 1, "requests": 1, "input_tokens": 1_000, "cached_tokens": 400, "output_tokens": 200, "reasoning_tokens": 50, "avg_latency_ms": 300},
            {"key": "", "provider": "", "source": None, "model_count": 1, "requests": 1, "input_tokens": 500, "cached_tokens": 100, "output_tokens": 150, "reasoning_tokens": 20, "avg_latency_ms": 100},
        ],
        "by_project_models": [
            {"project": "agy:proj-acme-web", "provider": "gemini", "source": "proxy", "model": "gemini-4-carbon", "input_tokens": 2_000, "cached_tokens": 1_500, "output_tokens": 500, "reasoning_tokens": 100},
            {"project": "agy:proj-acme-cloud", "provider": "antigravity", "source": "builtin", "model": "gemini-3.8-pro", "input_tokens": 1_000, "cached_tokens": 400, "output_tokens": 200, "reasoning_tokens": 50},
            {"project": "", "provider": "gemini", "source": "proxy", "model": "gemini-4-neon", "input_tokens": 500, "cached_tokens": 100, "output_tokens": 150, "reasoning_tokens": 20},
        ],
    }


_OPAQUE_BG_HELPER_JS = """
const opaqueBg = (el) => {
  let cur = el;
  while (cur && cur.nodeType === 1) {
    const bg = getComputedStyle(cur).backgroundColor;
    const m = bg && bg.match(/rgba?\\(\\s*([\\d.]+)\\s*,\\s*([\\d.]+)\\s*,\\s*([\\d.]+)(?:\\s*,\\s*([\\d.]+))?\\s*\\)/);
    if (m && (m[4] === undefined || parseFloat(m[4]) > 0.99)) return bg;
    cur = cur.parentElement;
  }
  return getComputedStyle(document.documentElement).backgroundColor;
};
"""


class TestUiSmoke(E2ETestCase):
    SUITE = "ui-smoke"
    FEATURE = "UI_SMOKE"

    def _load_dist_html(self) -> bytes:
        dist_path = self.repo_root / "ui" / "dist" / "index.html"
        self.assertTrue(dist_path.is_file(), f"Compiled UI bundle missing at {dist_path}")
        return dist_path.read_bytes()

    def test_ui_smoke_multi_viewport_dark_light_overflow_and_wcag(self) -> None:
        """360/460/760px × Dark/Light × 3 tabs: zero overflow, full-width single column, WCAG AA >=4.5:1, zero legacy copy or console errors."""
        chrome_bin = require_chrome_or_skip(self)
        env = self.make_env()
        html = self._load_dist_html()
        boot = {
            "theme": "dark",
            "initialSnapshot": _make_snapshot(reachable=True, rss_bytes=25_165_824),
            "initialUsage": {"7d": _make_usage_7d()},
        }

        with UiCdpSession(
            html,
            chrome_bin=chrome_bin,
            boot_config=boot,
            viewport=(360, 720),
            user_data_dir=env.root / "chrome-profile",
        ) as session:
            # Verify top-level landmarks, <nav> vs div[role="tablist"] wiring, 3 tabs, and zero Refresh button.
            header = session.eval_app(
                """(() => {
                  const app = document.getElementById('app');
                  const hdr = document.querySelector('header.hdr');
                  const main = document.querySelector('main.pane-scroll');
                  const footer = document.querySelector('footer.status-bar');
                  const nav = document.querySelector('header.hdr nav');
                  const tablist = nav ? nav.querySelector('div[role="tablist"]') : null;
                  const tabEls = [...document.querySelectorAll('[role="tablist"] [role="tab"]')];
                  const tabs = tabEls.map((el) => el.getAttribute('aria-label') || '');
                  const tabWiring = tabEls.map((el) => {
                    const controls = el.getAttribute('aria-controls');
                    const panel = controls ? document.getElementById(controls) : null;
                    return {
                      id: el.id,
                      controls,
                      panelRole: panel ? panel.getAttribute('role') : null,
                      panelLabelledBy: panel ? panel.getAttribute('aria-labelledby') : null,
                    };
                  });
                  const refreshBtns = [...document.querySelectorAll('button')].filter(
                    (b) => !b.hidden && /refresh/i.test((b.textContent || '') + ' ' + (b.getAttribute('aria-label') || ''))
                  ).length;
                  return {
                    appTag: app ? app.tagName : null,
                    hdrParentId: hdr && hdr.parentElement ? hdr.parentElement.id : null,
                    mainParentId: main && main.parentElement ? main.parentElement.id : null,
                    footerParentId: footer && footer.parentElement ? footer.parentElement.id : null,
                    nestedInMain: Boolean(main && (main.querySelector('header') || main.querySelector('footer'))),
                    navRole: nav ? nav.getAttribute('role') : null,
                    hasDivTablist: Boolean(tablist),
                    tabs,
                    tabWiring,
                    refreshBtns,
                    rootFontSize: getComputedStyle(document.documentElement).fontSize,
                    bodyFontSize: getComputedStyle(document.body).fontSize,
                    toastPopoverAttr: document.querySelector('.host-toast')?.getAttribute('popover') ?? null,
                    toastRole: document.querySelector('.host-toast')?.getAttribute('role') ?? null,
                  };
                })()"""
            )
            self.assertEqual(header["appTag"], "DIV")
            self.assertEqual(header["hdrParentId"], "app")
            self.assertEqual(header["mainParentId"], "app")
            self.assertEqual(header["footerParentId"], "app")
            self.assertFalse(header["nestedInMain"])
            self.assertIsNone(header["navRole"])
            self.assertTrue(header["hasDivTablist"])
            self.assertEqual(header["tabs"], ["Monitor", "Usage & Costs", "Settings"])
            self.assertEqual(
                header["tabWiring"],
                [
                    {"id": "tab-monitor", "controls": "panel-monitor", "panelRole": "tabpanel", "panelLabelledBy": "tab-monitor"},
                    {"id": "tab-usage", "controls": "panel-usage", "panelRole": "tabpanel", "panelLabelledBy": "tab-usage"},
                    {"id": "tab-settings", "controls": "panel-settings", "panelRole": "tabpanel", "panelLabelledBy": "tab-settings"},
                ],
            )
            self.assertEqual(header["refreshBtns"], 0)
            self.assertEqual(header["rootFontSize"], "16px")
            self.assertEqual(header["bodyFontSize"], "13px")
            self.assertEqual(header["toastPopoverAttr"], "manual")
            self.assertEqual(header["toastRole"], "status")

            # Verify WAI-ARIA tablist keyboard navigation (ArrowRight/ArrowLeft/End/Home) + roving tabindex.
            read_tab_state_js = """(() => {
              const tabs = [...document.querySelectorAll('[role="tablist"] [role="tab"]')];
              const panels = ['panel-monitor', 'panel-usage', 'panel-settings'].map((id) => ({
                id,
                hidden: Boolean(document.getElementById(id)?.hidden),
              }));
              return {
                activeId: document.activeElement ? document.activeElement.id : null,
                tabs: tabs.map((t) => ({
                  id: t.id,
                  selected: t.getAttribute('aria-selected'),
                  tabindex: t.getAttribute('tabindex'),
                })),
                panels,
              };
            })()"""
            session.eval_app("document.getElementById('tab-monitor').click(); document.getElementById('tab-monitor').focus();")
            session._flush_frames()

            for key, expected_tab, expected_panel in (
                ("ArrowRight", "tab-usage", "panel-usage"),
                ("ArrowRight", "tab-settings", "panel-settings"),
                ("ArrowRight", "tab-monitor", "panel-monitor"),
                ("ArrowLeft", "tab-settings", "panel-settings"),
                ("Home", "tab-monitor", "panel-monitor"),
                ("End", "tab-settings", "panel-settings"),
            ):
                session.press_key(key)
                st = session.eval_app(read_tab_state_js)
                self.assertEqual(st["activeId"], expected_tab, f"after {key}")
                for t in st["tabs"]:
                    is_exp = t["id"] == expected_tab
                    self.assertEqual(t["selected"], "true" if is_exp else "false", f"{t['id']} after {key}")
                    self.assertEqual(t["tabindex"], "0" if is_exp else "-1", f"{t['id']} tabindex after {key}")
                for p in st["panels"]:
                    self.assertEqual(p["hidden"], p["id"] != expected_panel, f"{p['id']} after {key}")

            usage_loaded = False
            checked_light_brand = False

            for width, height in ((360, 720), (460, 760), (760, 760)):
                session.set_viewport(width, height)
                for theme in ("dark", "light"):
                    session.set_theme(theme)
                    for tab_label in ("Monitor", "Usage & Costs", "Settings"):
                        session.eval_app(
                            f"""(() => {{
                              const btn = [...document.querySelectorAll('[role="tablist"] [role="tab"]')].find(
                                (b) => b.getAttribute('aria-label') === {json.dumps(tab_label)}
                              );
                              if (!btn) throw new Error('Tab missing: {tab_label}');
                              btn.click();
                              return true;
                            }})()"""
                        )
                        if tab_label == "Usage & Costs" and not usage_loaded:
                            session.wait_for(
                                """(() => {
                                  const panel = document.querySelector('#panel-usage[role="tabpanel"][aria-labelledby="tab-usage"]');
                                  return Boolean(panel && !panel.hidden && !/Loading usage history/i.test(panel.textContent || ''));
                                })()""",
                                timeout=5.0,
                            )
                            usage_loaded = True
                        else:
                            session._flush_frames()

                        metrics = session.eval_app(
                            f"""(() => {{
                              {_OPAQUE_BG_HELPER_JS}
                              const docEl = document.documentElement;
                              const scroll = document.querySelector('.pane-scroll');
                              const wrap = document.querySelector('.content-wrap');
                              const rect = wrap ? wrap.getBoundingClientRect() : null;
                              const brand = document.querySelector('.brand-name');
                              const card = [...document.querySelectorAll('.card')].find(
                                (c) => c.offsetParent !== null
                              );
                              const cardRect = card ? card.getBoundingClientRect() : null;
                              return {{
                                docOverflow: docEl.scrollWidth - docEl.clientWidth,
                                scrollOverflow: scroll ? scroll.scrollWidth - scroll.clientWidth : 0,
                                scrollClientWidth: scroll ? scroll.clientWidth : 0,
                                scrollVerticalOverflow: scroll ? scroll.scrollHeight - scroll.clientHeight : 0,
                                viewportWidth: window.innerWidth,
                                wrapOverflow: wrap ? wrap.scrollWidth - wrap.clientWidth : 0,
                                wrapRect: rect ? {{ left: rect.left, right: rect.right, width: rect.width }} : null,
                                cardRect: cardRect ? {{ left: cardRect.left, right: cardRect.right }} : null,
                                bodyText: document.body.innerText || '',
                                brandFg: brand ? getComputedStyle(brand).color : null,
                                brandBg: brand ? opaqueBg(brand) : null,
                                cardFg: card ? getComputedStyle(card).color : null,
                                cardBg: card ? opaqueBg(card) : null,
                              }};
                            }})()"""
                        )
                        ctx = f"viewport={width}x{height} theme={theme} tab={tab_label}"
                        self.assertLessEqual(metrics["docOverflow"], 1, f"documentElement overflow ({ctx})")
                        self.assertLessEqual(metrics["scrollOverflow"], 1, f".pane-scroll overflow ({ctx})")
                        self.assertLessEqual(metrics["wrapOverflow"], 1, f".content-wrap overflow ({ctx})")

                        rect = metrics["wrapRect"]
                        self.assertIsNotNone(rect, f"missing .content-wrap ({ctx})")
                        self.assertLessEqual(
                            abs(rect["width"] - metrics["scrollClientWidth"]),
                            1.5,
                            f".content-wrap not full width ({ctx}): rect={rect} scrollClientWidth={metrics['scrollClientWidth']}",
                        )
                        self.assertLessEqual(
                            abs(rect["left"]),
                            1.5,
                            f".content-wrap not flush left ({ctx}): {rect}",
                        )
                        if metrics["scrollVerticalOverflow"] <= 1 and metrics["cardRect"]:
                            card_left = metrics["cardRect"]["left"]
                            card_right = metrics["viewportWidth"] - metrics["cardRect"]["right"]
                            self.assertLessEqual(
                                abs(card_left - card_right),
                                1.5,
                                f"asymmetric panel side gaps ({ctx}): left={card_left} right={card_right}",
                            )

                        for token in _FORBIDDEN_COPY_TOKENS:
                            self.assertNotIn(token, metrics["bodyText"], f"legacy copy {token!r} ({ctx})")

                        if tab_label == "Settings":
                            self.assertIn("OpenAI Codex", metrics["bodyText"], f"OpenAI Codex card missing ({ctx})")
                            self.assertIn("Sign in with ChatGPT", metrics["bodyText"], f"Codex sign-in CTA missing ({ctx})")

                        # Primary text WCAG AA >= 4.5:1 in both Dark and Light.
                        brand_ratio = wcag_contrast_ratio(
                            parse_css_rgb(metrics["brandFg"]), parse_css_rgb(metrics["brandBg"])
                        )
                        self.assertGreaterEqual(brand_ratio, 4.5, f".brand-name contrast ({ctx}): {brand_ratio:.2f}")
                        if metrics["cardFg"] and metrics["cardBg"]:
                            card_ratio = wcag_contrast_ratio(
                                parse_css_rgb(metrics["cardFg"]), parse_css_rgb(metrics["cardBg"])
                            )
                            self.assertGreaterEqual(card_ratio, 4.5, f".card contrast ({ctx}): {card_ratio:.2f}")

                        # Light --brand (#1558b0) contrast on `.lnk` and enabled `button.btn-primary`.
                        if theme == "light" and tab_label == "Settings" and not checked_light_brand:
                            session.eval_app(
                                """(() => {
                                  const geminiCard = document.querySelector('[data-provider="gemini"]');
                                  const replaceBtn = [...geminiCard.querySelectorAll('button')].find(
                                    (b) => !b.hidden && (b.textContent || '').trim() === 'Replace'
                                  );
                                  if (!replaceBtn) throw new Error('Replace button missing on configured Google AI Studio card');
                                  replaceBtn.click();
                                  const input = document.getElementById('gemini-api-key');
                                  input.value = 'test-smoke-draft-key';
                                  input.dispatchEvent(new Event('input', { bubbles: true }));
                                  return true;
                                })()"""
                            )
                            # Allow .btn's 120ms background transition to settle on --brand (#1558b0).
                            session.wait_for(
                                """(() => {
                                  const btn = document.querySelector('[data-provider="gemini"] button.btn-primary');
                                  return Boolean(btn && !btn.disabled && getComputedStyle(btn).backgroundColor === 'rgb(21, 88, 176)');
                                })()""",
                                timeout=3.0,
                            )
                            brand_check = session.eval_app(
                                f"""(() => {{
                                  {_OPAQUE_BG_HELPER_JS}
                                  const geminiCard = document.querySelector('[data-provider="gemini"]');
                                  const rootColorScheme = getComputedStyle(document.documentElement).colorScheme;
                                  const lnk = geminiCard.querySelector('button.lnk');
                                  const lnkFg = lnk ? getComputedStyle(lnk).color : null;
                                  const lnkBg = lnk ? opaqueBg(lnk) : null;
                                  const input = document.getElementById('gemini-api-key');
                                  const saveBtn = geminiCard.querySelector('button.btn-primary');
                                  const btnDisabled = saveBtn.disabled;
                                  const btnFg = getComputedStyle(saveBtn).color;
                                  const btnBg = opaqueBg(saveBtn);
                                  input.value = '';
                                  input.dispatchEvent(new Event('input', {{ bubbles: true }}));
                                  const cancelBtn = [...geminiCard.querySelectorAll('.key-row button')].find(
                                    (b) => !b.hidden && (b.textContent || '').trim() === 'Cancel'
                                  );
                                  if (cancelBtn) cancelBtn.click();
                                  return {{ rootColorScheme, lnkFg, lnkBg, btnDisabled, btnFg, btnBg }};
                                }})()"""
                            )
                            self.assertEqual(brand_check["rootColorScheme"], "light")
                            self.assertEqual(parse_css_rgb(brand_check["lnkFg"]), (21, 88, 176))
                            self.assertFalse(brand_check["btnDisabled"])
                            self.assertEqual(parse_css_rgb(brand_check["btnBg"]), (21, 88, 176))
                            lnk_ratio = wcag_contrast_ratio(
                                parse_css_rgb(brand_check["lnkFg"]), parse_css_rgb(brand_check["lnkBg"])
                            )
                            btn_ratio = wcag_contrast_ratio(
                                parse_css_rgb(brand_check["btnFg"]), parse_css_rgb(brand_check["btnBg"])
                            )
                            self.assertGreaterEqual(lnk_ratio, 4.5, f"Light .lnk contrast: {lnk_ratio:.2f}")
                            self.assertGreaterEqual(btn_ratio, 4.5, f"Light .btn-primary contrast: {btn_ratio:.2f}")
                            checked_light_brand = True

            self.assertTrue(checked_light_brand)

            # Verify compact symmetric cards when BOTH Google AI Studio is configured and OpenAI Codex is signed in.
            both_authed = _make_snapshot(
                reachable=True,
                rss_bytes=25_165_824,
                codex_authenticated=True,
                codex_plan_type="plus",
                codex_account_hint="j***@gmail.com",
            )
            session.set_snapshot(both_authed)
            session.wait_for(
                """(() => {
                  const codexCard = document.querySelector('[data-provider="codex"]');
                  return Boolean(codexCard && /Plus.*j\\*\\*\\*@gmail\\.com/.test(codexCard.textContent || ''));
                })()""",
                timeout=5.0,
            )
            for width, height in ((360, 720), (460, 760), (760, 760)):
                session.set_viewport(width, height)
                for theme in ("dark", "light"):
                    session.set_theme(theme)
                    session._flush_frames()
                    compact = session.eval_app(
                        """(() => {
                          const docEl = document.documentElement;
                          const scroll = document.querySelector('.pane-scroll');
                          const wrap = document.querySelector('.content-wrap');
                          const geminiCard = document.querySelector('[data-provider="gemini"]');
                          const codexCard = document.querySelector('[data-provider="codex"]');
                          const visibleTexts = (root) => [...root.querySelectorAll('.prov-actions button')]
                            .filter((b) => !b.hidden)
                            .map((b) => (b.textContent || '').trim());
                          const refreshBtns = [...document.querySelectorAll('button')].filter(
                            (b) => !b.hidden && /refresh/i.test((b.textContent || '') + ' ' + (b.getAttribute('aria-label') || ''))
                          ).length;
                          return {
                            docOverflow: docEl.scrollWidth - docEl.clientWidth,
                            scrollOverflow: scroll ? scroll.scrollWidth - scroll.clientWidth : 0,
                            wrapOverflow: wrap ? wrap.scrollWidth - wrap.clientWidth : 0,
                            geminiActions: visibleTexts(geminiCard),
                            codexActions: visibleTexts(codexCard),
                            geminiKeyHidden: Boolean(geminiCard.querySelector('.key-row')?.hidden),
                            refreshBtns,
                          };
                        })()"""
                    )
                    ctx = f"both_authed viewport={width}x{height} theme={theme}"
                    self.assertLessEqual(compact["docOverflow"], 1, f"documentElement overflow ({ctx})")
                    self.assertLessEqual(compact["scrollOverflow"], 1, f".pane-scroll overflow ({ctx})")
                    self.assertLessEqual(compact["wrapOverflow"], 1, f".content-wrap overflow ({ctx})")
                    self.assertEqual(compact["geminiActions"], ["Test", "Replace", "Clear"], ctx)
                    self.assertEqual(compact["codexActions"], ["Test", "Sign out"], ctx)
                    self.assertTrue(compact["geminiKeyHidden"], ctx)
                    self.assertEqual(compact["refreshBtns"], 0, ctx)

            session.assert_no_console_errors()

    def test_ui_smoke_usage_time_filters_clickable_and_header_popovers_non_blocking(self) -> None:
        """Usage tab Today / 7 days / 30 days buttons are hit-testable and clickable via real pointer events (closed header popovers must not intercept clicks)."""
        chrome_bin = require_chrome_or_skip(self)
        env = self.make_env()
        html = self._load_dist_html()

        usage_1d = {
            **_make_usage_7d(),
            "range": "1d",
            "since_utc": "2026-05-15T00:00:00Z",
            "totals": {
                "label": "",
                "requests": 1,
                "input_tokens": 1_000,
                "cached_tokens": 400,
                "output_tokens": 200,
                "reasoning_tokens": 50,
            },
        }
        usage_30d = {
            **_make_usage_7d(),
            "range": "30d",
            "since_utc": "2026-04-16T00:00:00Z",
            "totals": {
                "label": "",
                "requests": 8,
                "input_tokens": 9_000,
                "cached_tokens": 5_000,
                "output_tokens": 2_100,
                "reasoning_tokens": 300,
            },
        }

        boot = {
            "theme": "dark",
            "initialSnapshot": _make_snapshot(reachable=True, rss_bytes=25_165_824),
            "initialUsage": {
                "1d": usage_1d,
                "7d": _make_usage_7d(),
                "30d": usage_30d,
            },
        }

        with UiCdpSession(
            html,
            chrome_bin=chrome_bin,
            boot_config=boot,
            viewport=(420, 760),
            user_data_dir=env.root / "chrome-profile",
        ) as session:
            # Navigate to Usage tab and wait for initial 7d usage summary.
            session.eval_app("document.getElementById('tab-usage').click();")
            session.wait_for(
                """(() => {
                  const panel = document.getElementById('panel-usage');
                  return Boolean(panel && !panel.hidden && /3 calls/.test(panel.innerText || ''));
                })()""",
                timeout=5.0,
            )

            # Closed header popovers must be display:none with zero layout rect so they cannot block top-left controls.
            pop_check = session.eval_app(
                """(() => {
                  const popovers = ['version-popover', 'upgrade-popover'].map((id) => {
                    const el = document.getElementById(id);
                    const r = el ? el.getBoundingClientRect() : null;
                    return {
                      id,
                      display: el ? getComputedStyle(el).display : null,
                      width: r ? r.width : null,
                      height: r ? r.height : null,
                    };
                  });
                  const buttons = ['range:1d', 'range:7d', 'range:30d'].map((ctrl) => {
                    const btn = document.querySelector(`button[data-usage-ctrl="${ctrl}"]`);
                    const r = btn.getBoundingClientRect();
                    const cx = r.left + r.width / 2;
                    const cy = r.top + r.height / 2;
                    const hit = document.elementFromPoint(cx, cy);
                    return {
                      ctrl,
                      cx,
                      cy,
                      pressed: btn.getAttribute('aria-pressed'),
                      hitIsButton: hit === btn || btn.contains(hit),
                      hitId: hit ? hit.id : null,
                      hitClass: hit ? hit.className : null,
                    };
                  });
                  return { popovers, buttons };
                })()"""
            )
            for pop in pop_check["popovers"]:
                self.assertEqual(pop["display"], "none", f"Closed popover {pop['id']} must be display:none: {pop}")
                self.assertEqual(pop["width"], 0, f"Closed popover {pop['id']} must have 0 width: {pop}")
                self.assertEqual(pop["height"], 0, f"Closed popover {pop['id']} must have 0 height: {pop}")

            by_ctrl = {b["ctrl"]: b for b in pop_check["buttons"]}
            self.assertEqual(by_ctrl["range:7d"]["pressed"], "true")
            for ctrl in ("range:1d", "range:7d", "range:30d"):
                self.assertTrue(
                    by_ctrl[ctrl]["hitIsButton"],
                    f"Usage filter {ctrl} is occluded at ({by_ctrl[ctrl]['cx']}, {by_ctrl[ctrl]['cy']}): {by_ctrl[ctrl]}",
                )

            # Real CDP pointer click on "Today" switches active button and loads 1d usage.
            session.click_point(by_ctrl["range:1d"]["cx"], by_ctrl["range:1d"]["cy"])
            session.wait_for(
                """(() => {
                  const btn = document.querySelector('button[data-usage-ctrl="range:1d"]');
                  const panel = document.getElementById('panel-usage');
                  return Boolean(
                    btn &&
                    btn.getAttribute('aria-pressed') === 'true' &&
                    panel &&
                    /1 call\\b/.test(panel.innerText || '')
                  );
                })()""",
                timeout=5.0,
            )

            # Real CDP pointer click on "30 days" switches active button and loads 30d usage.
            btn_30d = session.eval_app(
                """(() => {
                  const btn = document.querySelector('button[data-usage-ctrl="range:30d"]');
                  const r = btn.getBoundingClientRect();
                  return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
                })()"""
            )
            session.click_point(btn_30d["cx"], btn_30d["cy"])
            session.wait_for(
                """(() => {
                  const btn = document.querySelector('button[data-usage-ctrl="range:30d"]');
                  const panel = document.getElementById('panel-usage');
                  return Boolean(
                    btn &&
                    btn.getAttribute('aria-pressed') === 'true' &&
                    panel &&
                    /8 calls/.test(panel.innerText || '')
                  );
                })()""",
                timeout=5.0,
            )

            # Real CDP pointer click on "Project" grouping pill renders project rows & WCAG AA muted contrast.
            proj_btn_pt = session.eval_app(
                """(() => {
                  const btn = document.querySelector('button[data-usage-ctrl="group:project"]');
                  if (!btn) throw new Error('group:project button missing');
                  const r = btn.getBoundingClientRect();
                  return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
                })()"""
            )
            session.click_point(proj_btn_pt["cx"], proj_btn_pt["cy"])
            session.wait_for(
                """(() => {
                  const btn = document.querySelector('button[data-usage-ctrl="group:project"]');
                  const panel = document.getElementById('panel-usage');
                  return Boolean(
                    btn &&
                    btn.getAttribute('aria-pressed') === 'true' &&
                    panel &&
                    /acme-web/.test(panel.innerText || '') &&
                    /Unattributed/.test(panel.innerText || '')
                  );
                })()""",
                timeout=5.0,
            )
            for theme in ("dark", "light"):
                session.set_theme(theme)
                session._flush_frames()
                proj_check = session.eval_app(
                    f"""(() => {{
                      {_OPAQUE_BG_HELPER_JS}
                      const names = [...document.querySelectorAll('#panel-usage .breakdown-list .bk-name')];
                      const muted = document.querySelector('#panel-usage .breakdown-list .bk-name.is-muted');
                      const scroll = document.querySelector('.pane-scroll');
                      return {{
                        labels: names.map((n) => (n.textContent || '').trim()),
                        titles: names.map((n) => n.title || ''),
                        mutedFg: muted ? getComputedStyle(muted).color : null,
                        mutedBg: muted ? opaqueBg(muted) : null,
                        scrollOverflow: scroll ? scroll.scrollWidth - scroll.clientWidth : 0,
                      }};
                    }})()"""
                )
                self.assertEqual(proj_check["labels"], ["acme-web", "acme-org/cloud-app", "Unattributed"], theme)
                self.assertEqual(
                    proj_check["titles"],
                    ["acme-web", "acme-org/cloud-app", "Calls without workspace attribution"],
                    theme,
                )
                self.assertLessEqual(proj_check["scrollOverflow"], 1, f"project tab overflow ({theme})")
                muted_ratio = wcag_contrast_ratio(
                    parse_css_rgb(proj_check["mutedFg"]), parse_css_rgb(proj_check["mutedBg"])
                )
                self.assertGreaterEqual(muted_ratio, 4.5, f"Unattributed .bk-name.is-muted contrast ({theme}): {muted_ratio:.2f}")
            session.set_theme("dark")
            session._flush_frames()

            # Verify header version popover still opens as display:flex and closes back to display:none.
            ver_pt = session.eval_app(
                """(() => {
                  const btn = document.querySelector('button.hdr-ver');
                  const r = btn.getBoundingClientRect();
                  return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
                })()"""
            )
            session.click_point(ver_pt["cx"], ver_pt["cy"])
            session.wait_for(
                """(() => {
                  const pop = document.getElementById('version-popover');
                  return Boolean(pop && pop.matches(':popover-open') && getComputedStyle(pop).display === 'flex');
                })()""",
                timeout=3.0,
            )
            session.press_key("Escape")
            session.wait_for(
                """(() => {
                  const pop = document.getElementById('version-popover');
                  return Boolean(pop && !pop.matches(':popover-open') && getComputedStyle(pop).display === 'none');
                })()""",
                timeout=3.0,
            )

            session.assert_no_console_errors()

    def test_ui_smoke_footer_health_popover_and_ram_telemetry(self) -> None:
        """Footer shows `Live` (no port) + `24 MB RAM`, health-only popover with `Escape` close, and offline RAM hide + `Issue` row."""
        chrome_bin = require_chrome_or_skip(self)
        env = self.make_env()
        html = self._load_dist_html()
        healthy = _make_snapshot(reachable=True, rss_bytes=25_165_824)
        offline = _make_snapshot(reachable=False, rss_bytes=None, error="connection refused")

        with UiCdpSession(
            html,
            chrome_bin=chrome_bin,
            boot_config={"theme": "dark", "initialSnapshot": healthy},
            viewport=(460, 760),
            user_data_dir=env.root / "chrome-profile",
        ) as session:
            read_footer_js = """(() => {
              const trigger = document.querySelector('button.status-trigger');
              const ram = document.querySelector('span.footer-ram');
              const pop = document.getElementById('status-popover');
              const footer = document.querySelector('footer.status-bar');
              const popRect = pop ? pop.getBoundingClientRect() : null;
              const popStyle = pop ? getComputedStyle(pop) : null;
              const popOpen = Boolean(pop && pop.matches(':popover-open'));
              const popVisible = Boolean(
                pop &&
                !pop.hidden &&
                popOpen &&
                popStyle &&
                popStyle.display !== 'none' &&
                popRect &&
                popRect.height > 0 &&
                popRect.width > 0
              );
              return {
                triggerText: (trigger && trigger.innerText || '').trim(),
                expanded: trigger ? trigger.getAttribute('aria-expanded') : null,
                ramHidden: ram ? Boolean(ram.hidden) : true,
                ramText: (ram && ram.textContent || '').trim(),
                footerText: (footer && footer.innerText || '').trim(),
                popoverAttr: pop ? pop.getAttribute('popover') : null,
                popoverOpen: popOpen,
                popPosition: popStyle ? popStyle.position : null,
                popVisible,
                popText: (pop && pop.innerText || '').trim(),
              };
            })()"""

            initial = session.eval_app(read_footer_js)
            self.assertIn("Live", initial["triggerText"])
            self.assertNotIn(str(_MOCK_PROXY_PORT), initial["triggerText"])
            self.assertFalse(initial["ramHidden"])
            self.assertRegex(initial["ramText"], r"\b24\s*MB\s*RAM\b")
            self.assertEqual(initial["popoverAttr"], "auto")
            self.assertFalse(initial["popoverOpen"])
            self.assertFalse(initial["popVisible"])

            # Open popover via click from clean closed state (avoids mouseenter->click toggle race).
            session.eval_app("document.querySelector('button.status-trigger').click()")
            session._flush_frames()
            opened = session.eval_app(read_footer_js)
            self.assertTrue(opened["popoverOpen"])
            self.assertTrue(opened["popVisible"])
            self.assertEqual(opened["popPosition"], "fixed")
            self.assertEqual(opened["expanded"], "true")
            for required in (
                "Companion",
                "Live",
                "Address",
                f"127.0.0.1:{_MOCK_PROXY_PORT}",
                "Plan",
                "Organization (Auto)",
                "Version",
                "v0.1.0",
                "Memory",
                "24 MB",
            ):
                self.assertIn(required, opened["popText"])
            for forbidden in ("Enabled models", "Session", "Platform", "Issue", "MB RAM"):
                self.assertNotIn(forbidden, opened["popText"])

            # Focus trigger inside iframe and dismiss via real CDP Escape key.
            session.eval_app("document.querySelector('button.status-trigger').focus()")
            session.press_key("Escape")
            closed = session.eval_app(read_footer_js)
            self.assertFalse(closed["popoverOpen"])
            self.assertFalse(closed["popVisible"])
            self.assertEqual(closed["expanded"], "false")

            # Real pointer click on trigger opens, and real outside pointer click light-dismisses + syncs aria-expanded.
            pts = session.eval_app(
                """(() => {
                  const t = document.querySelector('button.status-trigger').getBoundingClientRect();
                  const b = document.querySelector('.brand-name').getBoundingClientRect();
                  return {
                    tx: t.left + t.width / 2,
                    ty: t.top + t.height / 2,
                    ox: b.left + b.width / 2,
                    oy: b.top + b.height / 2,
                  };
                })()"""
            )
            session.click_point(pts["tx"], pts["ty"])
            opened_ptr = session.eval_app(read_footer_js)
            self.assertTrue(opened_ptr["popoverOpen"])
            self.assertTrue(opened_ptr["popVisible"])
            self.assertEqual(opened_ptr["expanded"], "true")

            session.click_point(pts["ox"], pts["oy"])
            outside_closed = session.eval_app(read_footer_js)
            self.assertFalse(outside_closed["popoverOpen"])
            self.assertFalse(outside_closed["popVisible"])
            self.assertEqual(outside_closed["expanded"], "false")

            # Real pointer click on trigger opens then second click on trigger closes cleanly (no light-dismiss double-toggle race).
            session.click_point(pts["tx"], pts["ty"])
            self.assertTrue(session.eval_app(read_footer_js)["popoverOpen"])
            session.click_point(pts["tx"], pts["ty"])
            reclosed_ptr = session.eval_app(read_footer_js)
            self.assertFalse(reclosed_ptr["popoverOpen"])
            self.assertEqual(reclosed_ptr["expanded"], "false")

            # Native popover="manual" .host-toast coexists with open popover="auto" #status-popover in the top layer.
            session.click_point(pts["tx"], pts["ty"])
            self.assertTrue(session.eval_app(read_footer_js)["popoverOpen"])
            session.eval_app(
                """(() => {
                  const toast = document.querySelector('.host-toast');
                  toast.textContent = 'Top-layer toast check';
                  toast.showPopover();
                })()"""
            )
            session._flush_frames()
            coexist = session.eval_app(
                """(() => {
                  const toast = document.querySelector('.host-toast');
                  const pop = document.getElementById('status-popover');
                  const tRect = toast ? toast.getBoundingClientRect() : null;
                  return {
                    toastPopover: toast ? toast.getAttribute('popover') : null,
                    toastRole: toast ? toast.getAttribute('role') : null,
                    toastOpen: Boolean(toast && toast.matches(':popover-open')),
                    toastHeight: tRect ? tRect.height : 0,
                    footerStillOpen: Boolean(pop && pop.matches(':popover-open')),
                  };
                })()"""
            )
            self.assertEqual(coexist["toastPopover"], "manual")
            self.assertEqual(coexist["toastRole"], "status")
            self.assertTrue(coexist["toastOpen"])
            self.assertGreater(coexist["toastHeight"], 0)
            self.assertTrue(coexist["footerStillOpen"])
            session.eval_app("document.querySelector('.host-toast').hidePopover()")
            session.press_key("Escape")

            # Push offline snapshot: RAM hides and `Issue` row appears inside popover.
            session.set_snapshot(offline)
            session.wait_for(
                "Boolean(document.querySelector('button.status-trigger') && /Proxy offline/i.test(document.querySelector('button.status-trigger').innerText || ''))",
                timeout=5.0,
            )
            off = session.eval_app(read_footer_js)
            self.assertIn("Proxy offline", off["triggerText"])
            self.assertTrue(off["ramHidden"])
            self.assertNotIn("MB RAM", off["footerText"])

            session.eval_app("document.querySelector('button.status-trigger').click()")
            session._flush_frames()
            off_open = session.eval_app(read_footer_js)
            self.assertTrue(off_open["popVisible"])
            self.assertIn("Issue", off_open["popText"])
            self.assertIn("connection refused", off_open["popText"])
            for forbidden in ("Enabled models", "Session", "Platform"):
                self.assertNotIn(forbidden, off_open["popText"])

            # Click trigger again to close cleanly.
            session.eval_app("document.querySelector('button.status-trigger').click()")
            session._flush_frames()
            self.assertFalse(session.eval_app(read_footer_js)["popVisible"])
            session.assert_no_console_errors()

    def test_ui_smoke_live_sidecar_web_ui_per_session_monitor_and_theme_sync(self) -> None:
        """Real `agy-companion serve` Sidecar Web UI renders in Chrome, isolates per-session Monitor stats, and syncs host theme-change."""
        chrome_bin = require_chrome_or_skip(self)
        self.require_binary()
        mock = self.start_mock_gemini()
        mock.enqueue(
            JsonAction(
                status=200,
                payload={
                    "candidates": [{"content": {"parts": [{"text": "alpha"}]}}],
                    "usageMetadata": {
                        "promptTokenCount": 1200,
                        "candidatesTokenCount": 40,
                        "cachedContentTokenCount": 900,
                        "thoughtsTokenCount": 15,
                    },
                },
            ),
            path_contains="/v1beta/models/gemini-4-neon:generateContent",
        )
        mock.enqueue(
            JsonAction(
                status=200,
                payload={
                    "candidates": [{"content": {"parts": [{"text": "beta"}]}}],
                    "usageMetadata": {
                        "promptTokenCount": 2500,
                        "candidatesTokenCount": 80,
                        "cachedContentTokenCount": 0,
                        "thoughtsTokenCount": 30,
                    },
                },
            ),
            path_contains="/v1beta/models/gemini-4-carbon:generateContent",
        )

        env = self.make_env()
        proxy_port = find_free_port()
        sidecar_port = find_free_port()
        while sidecar_port == proxy_port:
            sidecar_port = find_free_port()

        cfg = env.write_config(
            env.make_config_dict(
                listen_port=proxy_port,
                base_url=mock.base_url,
            )
        )
        env.write_gemini_auth("test-sidecar-cdp-key-01", config_path=cfg)
        token = "sidecar-cdp-token-42"
        self.start_proxy(
            env,
            config_path=cfg,
            port=proxy_port,
            extra_env={
                "ANTIGRAVITY_SIDECAR_WEB_PORT": str(sidecar_port),
                "ANTIGRAVITY_SIDECAR_UI_TOKEN": token,
            },
        )

        # Send two calls in two distinct Antigravity conversations.
        for model, conv_id in (
            ("gemini-4-neon", "conv-alpha-111111"),
            ("gemini-4-carbon", "conv-beta-222222"),
        ):
            payload = json.dumps(
                {
                    "systemInstruction": {
                        "parts": [{"text": f"Conversation ID: {conv_id}\n"}]
                    },
                    "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
                }
            ).encode("utf-8")
            resp = http_raw_request(
                "127.0.0.1",
                proxy_port,
                "POST",
                f"/v1beta/models/{model}:generateContent",
                headers={"Content-Type": "application/json"},
                body=payload,
            )
            self.assertEqual(resp.status, 200)

        browser = ChromeBrowser(
            chrome_bin, env.root / "chrome-sidecar-profile", startup_timeout=15.0
        ).start()
        self.stack.callback(browser.stop)
        cdp = browser.open_page_client(timeout=15.0)
        self.stack.callback(cdp.close)
        cdp.call("Page.enable")
        cdp.call("Runtime.enable")
        cdp.call("Log.enable")
        cdp.set_viewport(420, 760)

        def wait_expr(expr: str, timeout: float = 8.0) -> Any:
            deadline = time.monotonic() + timeout
            last: Any = None
            while time.monotonic() < deadline:
                last = cdp.evaluate(expr)
                if last:
                    return last
                time.sleep(0.03)
            self.fail(f"Timed out waiting for {expr!r} (last={last!r})")

        # 1. Open Sidecar Web UI for conv-alpha-111111: must show Gemini 4 Neon and NOT Gemini 4 Carbon.
        cdp.call(
            "Page.navigate",
            {
                "url": f"http://127.0.0.1:{sidecar_port}/?token={token}&conversationId=conv-alpha-111111"
            },
        )
        wait_expr(
            "Boolean(document.body && /Gemini 4 Neon/.test(document.body.innerText || '') && document.querySelector('footer.status-bar'))"
        )
        alpha_text = cdp.evaluate("document.body.innerText || ''")
        self.assertIn("Gemini 4 Neon", alpha_text)
        self.assertNotIn("Gemini 4 Carbon", alpha_text)
        self.assertIn("75%", alpha_text)
        if os.name != "nt":
            self.assertIn("MB RAM", alpha_text)

        # 1b. Live OS prefers-color-scheme flips update light-dark() when no explicit host theme-change has fired.
        cdp.call(
            "Emulation.setEmulatedMedia",
            {"features": [{"name": "prefers-color-scheme", "value": "light"}]},
        )
        wait_expr("document.documentElement.dataset.theme === 'light'")
        self.assertEqual(
            cdp.evaluate("getComputedStyle(document.body).backgroundColor"),
            "rgb(255, 255, 255)",
        )
        self.assertEqual(
            cdp.evaluate("getComputedStyle(document.documentElement).colorScheme"),
            "light",
        )

        cdp.call(
            "Emulation.setEmulatedMedia",
            {"features": [{"name": "prefers-color-scheme", "value": "dark"}]},
        )
        wait_expr("document.documentElement.dataset.theme === 'dark'")
        self.assertEqual(
            cdp.evaluate("getComputedStyle(document.body).backgroundColor"),
            "rgb(27, 28, 31)",
        )
        self.assertEqual(
            cdp.evaluate("getComputedStyle(document.documentElement).colorScheme"),
            "dark",
        )

        # 2. Live theme-change postMessage from Antigravity host switches Light <-> Dark and takes precedence over OS media flips.
        cdp.evaluate(
            """window.postMessage({
              type: 'theme-change',
              payload: { cssVariables: { '--background': '#ffffff' } }
            }, '*')"""
        )
        wait_expr("document.documentElement.dataset.theme === 'light'")
        cdp.call(
            "Emulation.setEmulatedMedia",
            {"features": [{"name": "prefers-color-scheme", "value": "dark"}]},
        )
        cdp.pump_events(0.05)
        self.assertEqual(cdp.evaluate("document.documentElement.dataset.theme"), "light")
        self.assertEqual(
            cdp.evaluate("getComputedStyle(document.body).backgroundColor"),
            "rgb(255, 255, 255)",
        )
        cdp.call("Emulation.setEmulatedMedia", {"features": []})
        cdp.evaluate(
            """window.postMessage({
              type: 'theme-change',
              payload: { cssVariables: { '--background': '#141414' } }
            }, '*')"""
        )
        wait_expr("document.documentElement.dataset.theme === 'dark'")

        # 3. Switch to conv-beta-222222: must show Gemini 4 Carbon and NOT Gemini 4 Neon.
        cdp.call(
            "Page.navigate",
            {
                "url": f"http://127.0.0.1:{sidecar_port}/?token={token}&conversationId=conv-beta-222222"
            },
        )
        wait_expr(
            "Boolean(document.body && /Gemini 4 Carbon/.test(document.body.innerText || '') && document.querySelector('footer.status-bar'))"
        )
        beta_text = cdp.evaluate("document.body.innerText || ''")
        self.assertIn("Gemini 4 Carbon", beta_text)
        self.assertNotIn("Gemini 4 Neon", beta_text)

        # 4. Switch to an empty conversation: calm empty Monitor + healthy RAM footer & global Usage tab.
        cdp.call(
            "Page.navigate",
            {
                "url": f"http://127.0.0.1:{sidecar_port}/?token={token}&conversationId=conv-empty-999999"
            },
        )
        wait_expr(
            "Boolean(document.body && /Waiting for (?:requests|Antigravity to connect)/.test(document.body.innerText || '') && document.querySelector('footer.status-bar'))"
        )
        empty_text = cdp.evaluate("document.body.innerText || ''")
        self.assertNotIn("Gemini 4 Neon", empty_text)
        self.assertNotIn("Gemini 4 Carbon", empty_text)
        if os.name != "nt":
            self.assertIn("MB RAM", empty_text)
        # Open Usage tab and confirm global SQLite history loaded both calls across sessions.
        cdp.evaluate(
            """(() => {
              const btn = [...document.querySelectorAll('[role="tablist"] [role="tab"]')].find(
                (b) => b.getAttribute('aria-label') === 'Usage & Costs'
              );
              btn.click();
              return true;
            })()"""
        )
        wait_expr(
            """(() => {
              const panel = document.querySelector('#panel-usage[role="tabpanel"][aria-labelledby="tab-usage"]');
              return Boolean(panel && !panel.hidden && /2 calls/i.test(panel.innerText || ''));
            })()"""
        )

        cdp.pump_events(0.05)
        self.assertEqual(cdp.console_errors, [], f"Console errors: {cdp.console_errors}")
        self.assertEqual(cdp.exceptions, [], f"JS exceptions: {cdp.exceptions}")

    def test_ui_smoke_update_header_pill_breakpoints_and_settings_auto_check_switch(self) -> None:
        """340/460/620px x Dark/Light: morphing header pill (Check for updates / Update Available / Update with no version number) & Settings Advanced switch."""
        chrome_bin = require_chrome_or_skip(self)
        env = self.make_env()
        html = self._load_dist_html()

        idle_snap = _make_snapshot(reachable=True, rss_bytes=25_165_824)
        idle_snap["update"] = {
            "state": "up_to_date",
            "channel": "npx",
            "current_version": "0.1.3-dev.8",
            "latest_version": "0.1.3-dev.8",
            "can_one_click_upgrade": True,
            "fallback_command": "npx -y agy-companion@latest install",
            "checked_at_ms": 1_760_000_000_000,
            "error": None,
            "checking": False,
            "check_error": None,
            "last_attempt_at_ms": 1_760_000_000_000,
            "manual_cooldown_remaining_secs": None,
            "auto_check_enabled": True,
            "auto_check_disabled_by_env": False,
        }
        idle_snap["binary_version"] = "0.1.3-dev.8"

        avail_snap = json.loads(json.dumps(idle_snap))
        avail_snap["update"]["state"] = "available"
        avail_snap["update"]["latest_version"] = "0.2.0"

        with UiCdpSession(
            html,
            chrome_bin=chrome_bin,
            boot_config={"theme": "dark", "initialSnapshot": idle_snap},
            viewport=(620, 760),
            user_data_dir=env.root / "chrome-profile",
        ) as session:
            # 1. Idle state across 620px / 460px / 340px: quiet Check for updates visible at 620px, collapsed < 520px
            for width, expect_idle_visible in ((620, True), (460, False), (340, False)):
                session.set_viewport(width, 760)
                st = session.eval_app(
                    """(() => {
                      const pill = document.querySelector('.hdr-action-pill');
                      const docEl = document.documentElement;
                      return {
                        display: pill ? getComputedStyle(pill).display : null,
                        text: pill ? (pill.innerText || '').trim() : '',
                        overflow: docEl.scrollWidth - docEl.clientWidth,
                      };
                    })()"""
                )
                self.assertLessEqual(st["overflow"], 1, f"idle overflow at {width}px")
                if expect_idle_visible:
                    self.assertNotEqual(st["display"], "none", f"idle pill must show at {width}px")
                    self.assertEqual(st["text"], "Check for updates")
                else:
                    self.assertEqual(st["display"], "none", f"idle pill must collapse at {width}px")

            # 2. Update Available state across 340/460/620px x Dark/Light
            session.set_snapshot(avail_snap)
            session.wait_for(
                "Boolean(document.querySelector('.hdr-action-pill.is-available'))",
                timeout=5.0,
            )

            for width, expected_text in ((620, "Update Available"), (460, "Update Available"), (340, "Update")):
                session.set_viewport(width, 760)
                for theme in ("dark", "light"):
                    session.set_theme(theme)
                    st = session.eval_app(
                        f"""(() => {{
                          {_OPAQUE_BG_HELPER_JS}
                          const pill = document.querySelector('.hdr-action-pill.is-available');
                          const brand = document.querySelector('.brand-name');
                          const docEl = document.documentElement;
                          return {{
                            display: pill ? getComputedStyle(pill).display : null,
                            visibleText: pill ? (pill.innerText || '').trim() : '',
                            pillTitle: pill ? pill.title : '',
                            pillFg: pill ? getComputedStyle(pill).color : null,
                            pillBg: pill ? opaqueBg(pill) : null,
                            brandWidth: brand ? brand.getBoundingClientRect().width : 0,
                            overflow: docEl.scrollWidth - docEl.clientWidth,
                          }};
                        }})()"""
                    )
                    ctx = f"available width={width} theme={theme}"
                    self.assertLessEqual(st["overflow"], 1, f"overflow ({ctx})")
                    self.assertNotEqual(st["display"], "none", f"active pill hidden ({ctx})")
                    self.assertEqual(st["visibleText"], expected_text, ctx)
                    self.assertNotIn("0.2.0", st["visibleText"], f"version must not appear in pill ({ctx})")
                    self.assertIn("0.2.0", st["pillTitle"], f"target version missing from title ({ctx})")
                    self.assertGreater(st["brandWidth"], 40, f"brand crushed ({ctx})")
                    ratio = wcag_contrast_ratio(parse_css_rgb(st["pillFg"]), parse_css_rgb(st["pillBg"]))
                    self.assertGreaterEqual(ratio, 4.5, f"pill WCAG contrast ({ctx}): {ratio:.2f}")

            # 3. Settings -> Advanced single-row Auto-check for updates switch
            session.eval_app("document.getElementById('tab-settings').click();")
            session.wait_for(
                "document.getElementById('tab-settings')?.getAttribute('aria-selected') === 'true'",
                timeout=5.0,
            )
            session.eval_app(
                """(() => {
                  const det = document.querySelector('details.adv-details');
                  if (det) det.open = true;
                  return true;
                })()"""
            )
            for width in (340, 460, 620):
                session.set_viewport(width, 760)
                for theme in ("dark", "light"):
                    session.set_theme(theme)
                    adv = session.eval_app(
                        """(() => {
                          const hint = document.querySelector('.adv-hint');
                          const sw = document.querySelector('.updates-ctrl-wrap button[role="switch"]');
                          const wrap = document.querySelector('.updates-ctrl-wrap');
                          const docEl = document.documentElement;
                          return {
                            hint: hint ? (hint.textContent || '').trim() : '',
                            wrapText: wrap ? (wrap.innerText || '').trim() : '',
                            checked: sw ? sw.getAttribute('aria-checked') : null,
                            disabled: sw ? sw.disabled : null,
                            overflow: docEl.scrollWidth - docEl.clientWidth,
                          };
                        })()"""
                    )
                    ctx = f"settings-adv width={width} theme={theme}"
                    self.assertLessEqual(adv["overflow"], 1, f"overflow ({ctx})")
                    self.assertEqual(adv["hint"], "Plan \u00b7 Updates \u00b7 Local proxy", ctx)
                    self.assertIn("Auto-check for updates", adv["wrapText"], ctx)
                    self.assertIn("Checks hourly while running", adv["wrapText"], ctx)
                    self.assertEqual(adv["checked"], "true", ctx)
                    self.assertEqual(adv["disabled"], False, ctx)

            # 4. #version-popover minor-version "What's New" layout, viewport clamping, and WCAG contrast
            session.set_snapshot(idle_snap)
            session.wait_for(
                "document.querySelector('button.hdr-ver')?.textContent?.trim() === '0.1.3-dev.8'",
                timeout=5.0,
            )
            ver_pt = session.eval_app(
                """(() => {
                  const btn = document.querySelector('button.hdr-ver');
                  const r = btn.getBoundingClientRect();
                  return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
                })()"""
            )
            session.click_point(ver_pt["cx"], ver_pt["cy"])
            session.wait_for(
                """(() => {
                  const pop = document.getElementById('version-popover');
                  return Boolean(pop && pop.matches(':popover-open') && getComputedStyle(pop).display === 'flex');
                })()""",
                timeout=3.0,
            )
            for width, height in ((360, 720), (460, 760)):
                session.set_viewport(width, height)
                for theme in ("dark", "light"):
                    session.set_theme(theme)
                    session._flush_frames()
                    wn = session.eval_app(
                        f"""(() => {{
                          {_OPAQUE_BG_HELPER_JS}
                          const compositeBg = (el) => {{
                            const base = opaqueBg(el.parentElement || el);
                            const own = getComputedStyle(el).backgroundColor;
                            const cv = document.createElement('canvas');
                            cv.width = 1;
                            cv.height = 1;
                            const cx = cv.getContext('2d');
                            cx.fillStyle = base;
                            cx.fillRect(0, 0, 1, 1);
                            cx.fillStyle = own;
                            cx.fillRect(0, 0, 1, 1);
                            const d = cx.getImageData(0, 0, 1, 1).data;
                            return `rgb(${{d[0]}}, ${{d[1]}}, ${{d[2]}})`;
                          }};
                          const docEl = document.documentElement;
                          const pop = document.getElementById('version-popover');
                          const r = pop.getBoundingClientRect();
                          const pill = pop.querySelector('.whats-new-diff-pill');
                          const title = pop.querySelector('.whats-new-title');
                          const groupHdrs = [...pop.querySelectorAll('.whats-new-group-hdr')];
                          return {{
                            open: pop.matches(':popover-open'),
                            display: getComputedStyle(pop).display,
                            left: r.left,
                            right: r.right,
                            bottom: r.bottom,
                            viewportWidth: window.innerWidth,
                            viewportHeight: window.innerHeight,
                            docOverflow: docEl.scrollWidth - docEl.clientWidth,
                            titleText: title ? (title.textContent || '').trim() : '',
                            pillText: pill ? (pill.textContent || '').trim() : '',
                            pillFg: pill ? getComputedStyle(pill).color : null,
                            pillBg: pill ? compositeBg(pill) : null,
                            groups: groupHdrs.map((hdr) => ({{
                              text: (hdr.textContent || '').trim(),
                              fg: getComputedStyle(hdr).color,
                              bg: compositeBg(hdr),
                            }})),
                            itemCount: pop.querySelectorAll('.whats-new-item').length,
                          }};
                        }})()"""
                    )
                    ctx = f"version-popover viewport={width}x{height} theme={theme}"
                    self.assertTrue(wn["open"], ctx)
                    self.assertEqual(wn["display"], "flex", ctx)
                    self.assertGreaterEqual(wn["left"], 10.0 - 0.5, f"left clamped ({ctx}): {wn}")
                    self.assertLessEqual(wn["right"], wn["viewportWidth"] - 10.0 + 0.5, f"right clamped ({ctx}): {wn}")
                    self.assertLessEqual(wn["bottom"], wn["viewportHeight"] - 40.0 + 0.5, f"bottom clamped ({ctx}): {wn}")
                    self.assertLessEqual(wn["docOverflow"], 1, f"docOverflow ({ctx})")
                    self.assertEqual(wn["titleText"], "Highlights in 0.1 (dev)", ctx)
                    self.assertEqual(wn["pillText"], "0.1.0 \u2192 0.1.3", ctx)
                    self.assertEqual(wn["itemCount"], 4, ctx)
                    self.assertEqual([g["text"] for g in wn["groups"]], ["New", "Improved"], ctx)
                    pill_ratio = wcag_contrast_ratio(
                        parse_css_rgb(wn["pillFg"]), parse_css_rgb(wn["pillBg"])
                    )
                    self.assertGreaterEqual(pill_ratio, 4.5, f"diff-pill contrast ({ctx}): {pill_ratio:.2f}")
                    for grp in wn["groups"]:
                        grp_ratio = wcag_contrast_ratio(
                            parse_css_rgb(grp["fg"]), parse_css_rgb(grp["bg"])
                        )
                        self.assertGreaterEqual(grp_ratio, 4.5, f"group-hdr {grp['text']!r} contrast ({ctx}): {grp_ratio:.2f}")

            session.eval_app("document.querySelector('button.hdr-ver').focus()")
            session.press_key("Escape")
            session.wait_for(
                """(() => {
                  const pop = document.getElementById('version-popover');
                  return Boolean(pop && !pop.matches(':popover-open') && getComputedStyle(pop).display === 'none');
                })()""",
                timeout=3.0,
            )

            session.assert_no_console_errors()

    def test_ui_smoke_single_usage_limit_full_width_and_two_tile_grid(self) -> None:
        """1-tile Ollama Usage limits bar spans full .quota-grid width across 360/460/760px x Dark/Light; 2-tile grid stays side-by-side at >= 320px."""
        chrome_bin = require_chrome_or_skip(self)
        env = self.make_env()
        html = self._load_dist_html()

        def _make_ollama_snap(purchased_usd: float | None) -> dict[str, Any]:
            snap = _make_snapshot(reachable=True, rss_bytes=25_165_824)
            snap["config"]["providers"]["ollama"] = {
                "base_url": "https://ollama.com",
                "default_model": "kimi-k3.1-pro",
                "enabled_models": ["kimi-k3.1-pro", "glm-5.3", "gemma4:31b"],
                "timeout_secs": 900,
                "api_key_configured": True,
                "api_key_hint": "ol_t...5678",
            }
            period_until = (datetime.now(timezone.utc) + timedelta(days=20)).strftime(
                "%Y-%m-%dT%H:%M:%SZ"
            )
            snap["ollama_balance"] = {
                "snapshot": {
                    "included": {
                        "balance_usd": 59.9,
                        "allowance_usd": 60.0,
                        "period_until": period_until,
                    },
                    "purchased_balance_usd": purchased_usd,
                    "session": None,
                    "weekly": None,
                    "plan_tier": "pro",
                },
                "fetched_at_ms": 1_747_299_990_000,
                "next_allowed_poll_at_ms": 1_747_300_110_000,
                "last_error": None,
                "last_attempt_at_ms": 1_747_299_990_000,
                "refreshing": False,
            }
            return snap

        single_snap = _make_ollama_snap(purchased_usd=None)
        two_tile_snap = _make_ollama_snap(purchased_usd=5.5)

        with UiCdpSession(
            html,
            chrome_bin=chrome_bin,
            boot_config={"theme": "dark", "initialSnapshot": single_snap},
            viewport=(460, 760),
            user_data_dir=env.root / "chrome-profile",
        ) as session:
            session.eval_app("document.getElementById('tab-settings').click();")
            session.wait_for(
                """(() => {
                  const tab = document.getElementById('tab-settings');
                  const tiles = document.querySelectorAll('[data-provider="ollama"] .quota-grid .codex-limit');
                  return Boolean(tab && tab.getAttribute('aria-selected') === 'true' && tiles.length === 1);
                })()""",
                timeout=5.0,
            )

            measure_js = """(() => {
              const docEl = document.documentElement;
              const wrap = document.querySelector('.content-wrap');
              const grid = document.querySelector('[data-provider="ollama"] .quota-grid');
              const tiles = [...document.querySelectorAll('[data-provider="ollama"] .quota-grid .codex-limit')];
              const gRect = grid ? grid.getBoundingClientRect() : null;
              const rectObj = (el) => {
                if (!el) return null;
                const r = el.getBoundingClientRect();
                return { width: r.width, top: r.top, left: r.left, right: r.right, bottom: r.bottom };
              };
              return {
                docOverflow: docEl.scrollWidth - docEl.clientWidth,
                wrapOverflow: wrap ? wrap.scrollWidth - wrap.clientWidth : 0,
                gridRect: gRect ? { width: gRect.width, left: gRect.left, right: gRect.right } : null,
                tiles: tiles.map((t) => {
                  const r = t.getBoundingClientRect();
                  const bottom = t.querySelector('.quota-bottom');
                  const subtext = t.querySelector('.quota-subtext');
                  const reset = t.querySelector('.quota-reset');
                  return {
                    width: r.width,
                    top: r.top,
                    left: r.left,
                    right: r.right,
                    scrollWidth: t.scrollWidth,
                    clientWidth: t.clientWidth,
                    bottom: bottom
                      ? { scrollWidth: bottom.scrollWidth, clientWidth: bottom.clientWidth }
                      : null,
                    subtext: subtext
                      ? {
                          rect: rectObj(subtext),
                          scrollWidth: subtext.scrollWidth,
                          clientWidth: subtext.clientWidth,
                          text: subtext.textContent || '',
                        }
                      : null,
                    reset: reset
                      ? {
                          rect: rectObj(reset),
                          scrollWidth: reset.scrollWidth,
                          clientWidth: reset.clientWidth,
                          text: reset.textContent || '',
                        }
                      : null,
                  };
                }),
              };
            })()"""

            def _assert_included_row2(
                tile: dict[str, Any], ctx: str, *, check_reset_no_truncate: bool
            ) -> None:
                self.assertLessEqual(
                    tile["scrollWidth"],
                    tile["clientWidth"],
                    f"tile horizontal overflow ({ctx}): {tile}",
                )
                bottom = tile["bottom"]
                self.assertIsNotNone(bottom, f"missing .quota-bottom ({ctx})")
                self.assertLessEqual(
                    bottom["scrollWidth"],
                    bottom["clientWidth"],
                    f".quota-bottom overflow ({ctx}): {bottom}",
                )
                subtext = tile["subtext"]
                reset = tile["reset"]
                self.assertIsNotNone(subtext, f"missing .quota-subtext ({ctx})")
                self.assertIsNotNone(reset, f"missing .quota-reset ({ctx})")
                self.assertEqual(subtext["text"], "$59.90 / $60.00", f"subtext copy ({ctx})")
                self.assertTrue(
                    reset["text"].startswith("Resets ")
                    and bool(re.search(r"\d:\d{2}", reset["text"])),
                    f"expected 'Resets ... <time>' copy ({ctx}): {reset}",
                )
                self.assertGreaterEqual(
                    reset["rect"]["left"],
                    subtext["rect"]["right"],
                    f".quota-reset must sit right of .quota-subtext ({ctx}): subtext={subtext} reset={reset}",
                )
                self.assertLessEqual(
                    abs(subtext["rect"]["top"] - reset["rect"]["top"]),
                    3.0,
                    f".quota-subtext and .quota-reset must share row 2 baseline ({ctx}): subtext={subtext} reset={reset}",
                )
                self.assertLessEqual(
                    subtext["scrollWidth"],
                    subtext["clientWidth"],
                    f".quota-subtext truncated ({ctx}): {subtext}",
                )
                if check_reset_no_truncate:
                    self.assertLessEqual(
                        reset["scrollWidth"],
                        reset["clientWidth"],
                        f".quota-reset truncated ({ctx}): {reset}",
                    )

            # 1-tile Ollama: occupies full .quota-grid width across all viewports & themes
            for width, height in ((360, 720), (460, 760), (760, 760)):
                session.set_viewport(width, height)
                for theme in ("dark", "light"):
                    session.set_theme(theme)
                    session._flush_frames()
                    m = session.eval_app(measure_js)
                    ctx = f"1-tile viewport={width}x{height} theme={theme}"
                    self.assertLessEqual(m["docOverflow"], 1, f"docOverflow ({ctx})")
                    self.assertLessEqual(m["wrapOverflow"], 1, f"wrapOverflow ({ctx})")
                    self.assertIsNotNone(m["gridRect"], f"missing .quota-grid ({ctx})")
                    self.assertEqual(len(m["tiles"]), 1, f"expected 1 tile ({ctx})")
                    tile_rect = m["tiles"][0]
                    grid_rect = m["gridRect"]
                    self.assertGreater(tile_rect["width"], 0, f"tile width <= 0 ({ctx})")
                    self.assertLessEqual(
                        abs(tile_rect["width"] - grid_rect["width"]),
                        1.0,
                        f"single tile must span full .quota-grid width ({ctx}): tile={tile_rect} grid={grid_rect}",
                    )
                    _assert_included_row2(tile_rect, ctx, check_reset_no_truncate=True)

            # 2-tile Ollama (included + purchased): remains side-by-side in 2 columns at >= 360px
            session.set_snapshot(two_tile_snap)
            session.wait_for(
                "document.querySelectorAll('[data-provider=\"ollama\"] .quota-grid .codex-limit').length === 2",
                timeout=5.0,
            )
            for width, height in ((360, 720), (460, 760), (760, 760)):
                session.set_viewport(width, height)
                for theme in ("dark", "light"):
                    session.set_theme(theme)
                    session._flush_frames()
                    m = session.eval_app(measure_js)
                    ctx = f"2-tile viewport={width}x{height} theme={theme}"
                    self.assertLessEqual(m["docOverflow"], 1, f"docOverflow ({ctx})")
                    self.assertLessEqual(m["wrapOverflow"], 1, f"wrapOverflow ({ctx})")
                    self.assertIsNotNone(m["gridRect"], f"missing .quota-grid ({ctx})")
                    self.assertEqual(len(m["tiles"]), 2, f"expected 2 tiles ({ctx})")
                    t0, t1 = m["tiles"]
                    grid_rect = m["gridRect"]
                    self.assertLessEqual(
                        abs(t0["top"] - t1["top"]),
                        1.0,
                        f"2-tile grid should stay on one row ({ctx}): t0={t0} t1={t1}",
                    )
                    self.assertLessEqual(
                        t0["width"],
                        grid_rect["width"] * 0.55,
                        f"tile 0 too wide for 2-column grid ({ctx}): t0={t0} grid={grid_rect}",
                    )
                    self.assertLessEqual(
                        t1["width"],
                        grid_rect["width"] * 0.55,
                        f"tile 1 too wide for 2-column grid ({ctx}): t1={t1} grid={grid_rect}",
                    )
                    _assert_included_row2(
                        t0, ctx, check_reset_no_truncate=(width >= 760)
                    )

            session.assert_no_console_errors()

    def test_ui_smoke_usage_bar_hover_tooltip_360px_clamping_and_dismissal(self) -> None:
        """Usage tab at 360px: leftmost & peak .dbar-col open clamped #model-tooltip.bar-tooltip.visible (>= 8px inset) with caret, dim siblings, zero overflow, and clean Escape + viewport-shrink reset."""
        chrome_bin = require_chrome_or_skip(self)
        env = self.make_env()
        html = self._load_dist_html()

        usage_7d = {
            **_make_usage_7d(),
            "totals": {
                "label": "",
                "requests": 920,
                "input_tokens": 170_000_000,
                "cached_tokens": 150_000_000,
                "output_tokens": 1_600_000,
                "reasoning_tokens": 120_000,
            },
            "buckets": [
                {"label": "2026-05-09", "requests": 0, "input_tokens": 0, "cached_tokens": 0, "output_tokens": 0, "reasoning_tokens": 0},
                {"label": "2026-05-10", "requests": 12, "input_tokens": 2_000_000, "cached_tokens": 1_000_000, "output_tokens": 40_000, "reasoning_tokens": 0},
                {"label": "2026-05-11", "requests": 0, "input_tokens": 0, "cached_tokens": 0, "output_tokens": 0, "reasoning_tokens": 0},
                {"label": "2026-05-12", "requests": 24, "input_tokens": 4_000_000, "cached_tokens": 3_000_000, "output_tokens": 60_000, "reasoning_tokens": 0},
                {"label": "2026-05-13", "requests": 0, "input_tokens": 0, "cached_tokens": 0, "output_tokens": 0, "reasoning_tokens": 0},
                {"label": "2026-05-14", "requests": 42, "input_tokens": 6_000_000, "cached_tokens": 6_000_000, "output_tokens": 100_000, "reasoning_tokens": 0},
                {"label": "2026-05-15", "requests": 842, "input_tokens": 158_000_000, "cached_tokens": 140_000_000, "output_tokens": 1_400_000, "reasoning_tokens": 120_000},
            ],
            "by_model": [
                {
                    "key": "gemini-4-carbon",
                    "provider": "gemini",
                    "source": "proxy",
                    "model_count": None,
                    "requests": 920,
                    "input_tokens": 170_000_000,
                    "cached_tokens": 150_000_000,
                    "output_tokens": 1_600_000,
                    "reasoning_tokens": 120_000,
                    "avg_latency_ms": 480,
                },
            ],
        }
        boot = {
            "theme": "dark",
            "initialSnapshot": _make_snapshot(reachable=True, rss_bytes=25_165_824),
            "initialUsage": {"7d": usage_7d},
        }

        with UiCdpSession(
            html,
            chrome_bin=chrome_bin,
            boot_config=boot,
            viewport=(360, 720),
            user_data_dir=env.root / "chrome-profile",
        ) as session:
            session.eval_app("document.getElementById('tab-usage').click();")
            session.wait_for(
                """(() => {
                  const panel = document.getElementById('panel-usage');
                  const bars = panel ? panel.querySelectorAll('.daily-bars button.dbar-col') : [];
                  return Boolean(panel && !panel.hidden && bars.length === 7);
                })()""",
                timeout=5.0,
            )

            inspect_tip_js = """(() => {
              const docEl = document.documentElement;
              const scroll = document.querySelector('.pane-scroll');
              const barsWrap = document.querySelector('#panel-usage .daily-bars');
              const bars = [...document.querySelectorAll('#panel-usage .daily-bars button.dbar-col')];
              const tip = document.getElementById('model-tooltip');
              const caret = tip ? tip.querySelector('.bar-tip-caret') : null;
              const r = tip ? tip.getBoundingClientRect() : null;
              const sibling = bars.find((b) => !b.classList.contains('is-active'));
              return {
                viewportWidth: window.innerWidth,
                docOverflow: docEl.scrollWidth - docEl.clientWidth,
                scrollOverflow: scroll ? scroll.scrollWidth - scroll.clientWidth : 0,
                hasActive: Boolean(barsWrap && barsWrap.classList.contains('has-active')),
                activeIdx: bars.findIndex((b) => b.classList.contains('is-active')),
                siblingOpacity: sibling ? Number.parseFloat(getComputedStyle(sibling).opacity) : null,
                tipVisible: Boolean(tip && tip.classList.contains('visible')),
                tipBarClass: Boolean(tip && tip.classList.contains('bar-tooltip')),
                tipVisibility: tip ? getComputedStyle(tip).visibility : null,
                tipRect: r ? { left: r.left, right: r.right, width: r.width, height: r.height } : null,
                hasCaret: Boolean(caret),
                tipText: tip ? (tip.innerText || '').trim() : '',
                tipChildCount: tip ? tip.childNodes.length : -1,
              };
            })()"""

            # 1. Click leftmost bar (index 0) via real CDP pointer event at 360px -> focuses iframe, opens clamped popover (>= 8px inset), caret present, siblings dimmed, zero overflow
            left_pt = session.eval_app(
                """(() => {
                  const bar = document.querySelectorAll('#panel-usage .daily-bars button.dbar-col')[0];
                  const r = bar.getBoundingClientRect();
                  return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
                })()"""
            )
            session.click_point(left_pt["cx"], left_pt["cy"])
            session.wait_for(
                """(() => {
                  const tip = document.getElementById('model-tooltip');
                  const sibling = [...document.querySelectorAll('#panel-usage .daily-bars button.dbar-col')].find(
                    (b) => !b.classList.contains('is-active')
                  );
                  return Boolean(
                    tip &&
                    tip.classList.contains('bar-tooltip') &&
                    tip.classList.contains('visible') &&
                    sibling &&
                    Number.parseFloat(getComputedStyle(sibling).opacity) < 0.8
                  );
                })()""",
                timeout=3.0,
            )
            left_state = session.eval_app(inspect_tip_js)
            self.assertTrue(left_state["tipVisible"])
            self.assertTrue(left_state["tipBarClass"])
            self.assertNotEqual(left_state["tipVisibility"], "hidden")
            self.assertTrue(left_state["hasCaret"])
            self.assertTrue(left_state["hasActive"])
            self.assertEqual(left_state["activeIdx"], 0)
            self.assertLess(left_state["siblingOpacity"], 0.8)
            self.assertGreaterEqual(left_state["tipRect"]["left"], 8.0 - 0.5, f"left bar clipped left: {left_state}")
            self.assertLessEqual(
                left_state["tipRect"]["right"],
                left_state["viewportWidth"] - 8.0 + 0.5,
                f"left bar clipped right: {left_state}",
            )
            self.assertLessEqual(left_state["docOverflow"], 1, f"left bar docOverflow: {left_state}")
            self.assertLessEqual(left_state["scrollOverflow"], 1, f"left bar scrollOverflow: {left_state}")
            self.assertIn("No activity", left_state["tipText"])

            # 1b. Keyboard ArrowRight transfers focus & tooltip cleanly from bar 0 -> bar 1 (May 10)
            session.press_key("ArrowRight")
            session.wait_for(
                """(() => {
                  const tip = document.getElementById('model-tooltip');
                  const bars = document.querySelectorAll('#panel-usage .daily-bars button.dbar-col');
                  return Boolean(
                    document.activeElement === bars[1] &&
                    bars[1].classList.contains('is-active') &&
                    tip &&
                    tip.classList.contains('bar-tooltip') &&
                    tip.classList.contains('visible') &&
                    /May 10/.test(tip.innerText || '')
                  );
                })()""",
                timeout=3.0,
            )
            arrow_state = session.eval_app(inspect_tip_js)
            self.assertEqual(arrow_state["activeIdx"], 1)
            self.assertTrue(arrow_state["hasActive"])
            self.assertGreaterEqual(arrow_state["tipRect"]["left"], 8.0 - 0.5, f"bar 1 clipped left: {arrow_state}")
            self.assertLessEqual(
                arrow_state["tipRect"]["right"],
                arrow_state["viewportWidth"] - 8.0 + 0.5,
                f"bar 1 clipped right: {arrow_state}",
            )

            # 2. Hover / click rightmost peak bar (index 6) via real pointer event at 360px -> clamped, Peak pill + breakdown + savings
            peak_pt = session.eval_app(
                """(() => {
                  const bar = document.querySelectorAll('#panel-usage .daily-bars button.dbar-col')[6];
                  const r = bar.getBoundingClientRect();
                  return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
                })()"""
            )
            session.click_point(peak_pt["cx"], peak_pt["cy"])
            session.wait_for(
                """(() => {
                  const tip = document.getElementById('model-tooltip');
                  const bars = [...document.querySelectorAll('#panel-usage .daily-bars button.dbar-col')];
                  const sibling = bars.find((b) => !b.classList.contains('is-active'));
                  return Boolean(
                    tip &&
                    tip.classList.contains('bar-tooltip') &&
                    tip.classList.contains('visible') &&
                    bars[6] &&
                    bars[6].classList.contains('is-active') &&
                    sibling &&
                    Number.parseFloat(getComputedStyle(sibling).opacity) < 0.8
                  );
                })()""",
                timeout=3.0,
            )
            peak_state = session.eval_app(inspect_tip_js)
            self.assertTrue(peak_state["tipVisible"])
            self.assertTrue(peak_state["tipBarClass"])
            self.assertTrue(peak_state["hasCaret"])
            self.assertTrue(peak_state["hasActive"])
            self.assertEqual(peak_state["activeIdx"], 6)
            self.assertLess(peak_state["siblingOpacity"], 0.8)
            self.assertGreaterEqual(peak_state["tipRect"]["left"], 8.0 - 0.5, f"peak bar clipped left: {peak_state}")
            self.assertLessEqual(
                peak_state["tipRect"]["right"],
                peak_state["viewportWidth"] - 8.0 + 0.5,
                f"peak bar clipped right: {peak_state}",
            )
            self.assertLessEqual(peak_state["docOverflow"], 1, f"peak bar docOverflow: {peak_state}")
            self.assertLessEqual(peak_state["scrollOverflow"], 1, f"peak bar scrollOverflow: {peak_state}")
            for token in ("May 15", "Peak", "Cache read", "New input", "Output", "842 calls", "saved"):
                self.assertIn(token, peak_state["tipText"], f"missing {token!r} in peak tooltip: {peak_state}")

            # 3. Escape key dismisses tooltip and resets bar dimming cleanly
            session.press_key("Escape")
            session.wait_for(
                """(() => {
                  const tip = document.getElementById('model-tooltip');
                  const barsWrap = document.querySelector('#panel-usage .daily-bars');
                  return Boolean(
                    tip &&
                    !tip.classList.contains('visible') &&
                    !tip.classList.contains('bar-tooltip') &&
                    barsWrap &&
                    !barsWrap.classList.contains('has-active')
                  );
                })()""",
                timeout=3.0,
            )
            esc_state = session.eval_app(inspect_tip_js)
            self.assertFalse(esc_state["tipVisible"])
            self.assertFalse(esc_state["tipBarClass"])
            self.assertFalse(esc_state["hasActive"])
            self.assertEqual(esc_state["tipChildCount"], 0)

            # 4. Re-open on peak bar via click (already focused after Escape), then shrink viewport -> resize hides & resets cleanly with zero overflow
            session.click_point(peak_pt["cx"], peak_pt["cy"])
            session.wait_for(
                "Boolean(document.getElementById('model-tooltip')?.classList.contains('visible'))",
                timeout=3.0,
            )
            session.set_viewport(320, 640)
            # Pump headless Chromium's BeginMainFrame so Blink dispatches the real queued window.resize event.
            session.capture_screenshot()
            session.wait_for(
                """(() => {
                  const tip = document.getElementById('model-tooltip');
                  const barsWrap = document.querySelector('#panel-usage .daily-bars');
                  return Boolean(
                    tip &&
                    !tip.classList.contains('visible') &&
                    !tip.classList.contains('bar-tooltip') &&
                    barsWrap &&
                    !barsWrap.classList.contains('has-active')
                  );
                })()""",
                timeout=3.0,
            )
            shrunk = session.eval_app(inspect_tip_js)
            self.assertFalse(shrunk["tipVisible"])
            self.assertFalse(shrunk["tipBarClass"])
            self.assertFalse(shrunk["hasActive"])
            self.assertEqual(shrunk["tipChildCount"], 0)
            self.assertLessEqual(shrunk["docOverflow"], 1, f"post-shrink docOverflow: {shrunk}")
            self.assertLessEqual(shrunk["scrollOverflow"], 1, f"post-shrink scrollOverflow: {shrunk}")

            session.assert_no_console_errors()

#!/usr/bin/env python3
"""Capture and upload synthetic Before / After UI screenshots for PR comments.

Subcommands:
  capture  Render Before (`origin/main:ui/dist/index.html`) and After
           (`ui/dist/index.html`) PNG screenshots in headless Chrome using
           strictly synthetic JSON fixtures and write a manifest outside the
           git repository.
  upload   Upload validated PNG screenshots to an unlisted (secret) GitHub Gist
           via `gh` + `git`, emit a ready-to-paste Before / After Markdown
           comparison table with commit-pinned `gist.githubusercontent.com`
           image URLs, and optionally post it via `gh pr comment`.
"""

from __future__ import annotations

import argparse
import contextlib
import copy
import dataclasses
import html
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any, Sequence

sys.dont_write_bytecode = True

_PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
_MAX_PNG_BYTES = 10 * 1024 * 1024  # 10 MiB per screenshot
_VALID_TABS: tuple[str, ...] = ("monitor", "usage", "settings")
_VALID_THEMES: tuple[str, ...] = ("dark", "light")
_TAB_TITLES: dict[str, str] = {
    "monitor": "Monitor",
    "usage": "Usage",
    "settings": "Settings",
}
_THEME_TITLES: dict[str, str] = {
    "dark": "Dark",
    "light": "Light",
}
_GIST_URL_RE = re.compile(r"https://gist\.github\.com/(?:[^/\s]+/)?([0-9a-fA-F]{8,64})(?:/|\s|$)")
_SAFE_GIST_FILENAME_RE = re.compile(r"^[A-Za-z0-9._-]+\.png$")
_HIGHLIGHT_OVERLAY_ID = "__agy_pr_highlight_overlay__"
_CLEAR_HIGHLIGHT_OVERLAY_JS = (
    f"(() => {{ document.getElementById({json.dumps(_HIGHLIGHT_OVERLAY_ID)})?.remove(); return true; }})()"
)


@dataclasses.dataclass(frozen=True)
class ScreenshotPair:
    label: str
    before_path: pathlib.Path | None
    after_path: pathlib.Path | None


@dataclasses.dataclass(frozen=True)
class ComparisonRow:
    label: str
    before_url: str | None
    after_url: str | None


@dataclasses.dataclass(frozen=True)
class GistUploadResult:
    owner: str
    gist_id: str
    commit_sha: str
    gist_url: str
    rows: list[ComparisonRow]


def repo_root_from_script() -> pathlib.Path:
    return pathlib.Path(__file__).resolve().parent.parent


def parse_viewport(spec: str) -> tuple[int, int]:
    match = re.fullmatch(r"\s*(\d+)\s*[xX]\s*(\d+)\s*", spec or "")
    if not match:
        raise ValueError(f"invalid viewport {spec!r} (expected WxH, e.g. 460x760)")
    width, height = int(match.group(1)), int(match.group(2))
    if not (200 <= width <= 4096 and 200 <= height <= 4096):
        raise ValueError(f"viewport out of supported bounds (200..4096): {width}x{height}")
    return width, height


def parse_csv_choices(raw: str, allowed: Sequence[str]) -> list[str]:
    allowed_set = set(allowed)
    result: list[str] = []
    for part in (raw or "").split(","):
        item = part.strip().lower()
        if not item:
            continue
        if item not in allowed_set:
            raise ValueError(f"unsupported choice {item!r}; allowed: {', '.join(allowed)}")
        if item not in result:
            result.append(item)
    if not result:
        raise ValueError(f"at least one choice is required ({', '.join(allowed)})")
    return result


def parse_highlight_specs(raw_specs: Sequence[str] | None) -> dict[str | None, list[str]]:
    """Parse repeatable `--highlight` specs (`selector` or `tab:selector`)."""
    grouped: dict[str | None, list[str]] = {}
    for raw in raw_specs or []:
        spec = (raw or "").strip()
        if not spec:
            raise ValueError("empty --highlight selector is not allowed")
        tab_key: str | None = None
        selector = spec
        if ":" in spec:
            prefix, rest = spec.split(":", 1)
            candidate_tab = prefix.strip().lower()
            if candidate_tab in _VALID_TABS:
                tab_key = candidate_tab
                selector = rest.strip()
                if not selector:
                    raise ValueError(f"--highlight spec {raw!r} is missing a CSS selector after '{candidate_tab}:'")
        bucket = grouped.setdefault(tab_key, [])
        if selector not in bucket:
            bucket.append(selector)
    return grouped


def selectors_for_tab(highlights: dict[str | None, list[str]], tab: str) -> list[str]:
    result: list[str] = []
    for selector in (*highlights.get(None, ()), *highlights.get(tab, ())):
        if selector not in result:
            result.append(selector)
    return result


def build_highlight_overlay_js(selectors: Sequence[str], *, pad_px: int = 4) -> str:
    """Build JS that draws non-intrusive high-contrast callout boxes around matched elements."""
    sel_json = json.dumps(list(selectors))
    overlay_id_json = json.dumps(_HIGHLIGHT_OVERLAY_ID)
    pad = max(0, int(pad_px))
    return (
        "(() => {"
        f" const overlayId = {overlay_id_json};"
        " document.getElementById(overlayId)?.remove();"
        f" const selectors = {sel_json};"
        f" const pad = {pad};"
        " const root = document.createElement('div');"
        " root.id = overlayId;"
        " root.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;overflow:visible;';"
        " const seen = new Set();"
        " let count = 0;"
        " const vw = window.innerWidth || document.documentElement.clientWidth || 0;"
        " const vh = window.innerHeight || document.documentElement.clientHeight || 0;"
        " for (const sel of selectors) {"
        "  for (const el of document.querySelectorAll(sel)) {"
        "   if (seen.has(el)) continue;"
        "   seen.add(el);"
        "   const r = el.getBoundingClientRect();"
        "   if (r.width <= 0 || r.height <= 0) continue;"
        "   const left = Math.max(1, r.left - pad);"
        "   const top = Math.max(1, r.top - pad);"
        "   const right = vw > 0 ? Math.min(vw - 1, r.right + pad) : r.right + pad;"
        "   const bottom = vh > 0 ? Math.min(vh - 1, r.bottom + pad) : r.bottom + pad;"
        "   const width = Math.max(2, right - left);"
        "   const height = Math.max(2, bottom - top);"
        "   const box = document.createElement('div');"
        "   box.style.cssText = 'position:fixed;box-sizing:border-box;pointer-events:none;'"
        "    + `left:${left}px;top:${top}px;width:${width}px;height:${height}px;`"
        "    + 'border:2.5px solid #ff3b5c;border-radius:8px;'"
        "    + 'background:rgba(255,59,92,0.06);'"
        "    + 'box-shadow:0 0 0 1.5px rgba(255,255,255,0.85),0 0 8px rgba(255,59,92,0.45);';"
        "   root.appendChild(box);"
        "   count += 1;"
        "  }"
        " }"
        " if (count > 0 && document.body) { document.body.appendChild(root); }"
        " return count;"
        "})()"
    )


@contextlib.contextmanager
def highlighted_elements(session: Any, selectors: Sequence[str], *, pad_px: int = 4):
    """Temporarily draw callout boxes over matching DOM elements during screenshot capture."""
    cleaned = [s.strip() for s in selectors if s and s.strip()]
    if not cleaned:
        yield 0
        return
    matched = session.eval_app(build_highlight_overlay_js(cleaned, pad_px=pad_px))
    try:
        yield matched
    finally:
        session.eval_app(_CLEAR_HIGHLIGHT_OVERLAY_JS)


def ensure_outside_repo(out_dir: pathlib.Path, repo_root: pathlib.Path) -> pathlib.Path:
    resolved_out = out_dir.expanduser().resolve()
    resolved_repo = repo_root.expanduser().resolve()
    try:
        resolved_out.relative_to(resolved_repo)
    except ValueError:
        return resolved_out
    raise ValueError(
        f"output directory {resolved_out} must be outside repository root {resolved_repo} "
        "to avoid committing temporary screenshots"
    )


def validate_png_file(path: pathlib.Path, *, max_bytes: int = _MAX_PNG_BYTES) -> pathlib.Path:
    resolved = path.expanduser().resolve()
    if not resolved.is_file():
        raise ValueError(f"screenshot file does not exist or is not a regular file: {path}")
    size = resolved.stat().st_size
    if size <= 0:
        raise ValueError(f"screenshot file is empty: {path}")
    if size > max_bytes:
        raise ValueError(f"screenshot file exceeds {max_bytes} bytes ({size}): {path}")
    with resolved.open("rb") as fh:
        header = fh.read(len(_PNG_SIGNATURE))
    if header != _PNG_SIGNATURE:
        raise ValueError(f"file is not a valid PNG image: {path}")
    return resolved


def sanitize_gist_filename(raw_name: str) -> str:
    stem = raw_name.strip()
    if stem.lower().endswith(".png"):
        stem = stem[:-4]
    cleaned = re.sub(r"[^A-Za-z0-9._-]+", "-", stem.lower()).strip(".-_")
    if not cleaned:
        raise ValueError(f"cannot derive a safe PNG filename from {raw_name!r}")
    candidate = f"{cleaned}.png"
    if not _SAFE_GIST_FILENAME_RE.fullmatch(candidate):
        raise ValueError(f"unsafe gist filename: {candidate!r}")
    return candidate


def parse_gist_id(output: str) -> str:
    match = _GIST_URL_RE.search(output or "")
    if not match:
        raise ValueError(f"could not parse gist ID from gh output: {output!r}")
    return match.group(1)


def parse_pair_spec(spec: str) -> ScreenshotPair:
    parts = spec.split("::")
    if len(parts) != 3:
        raise ValueError(
            f"invalid --pair value {spec!r}; expected 'Label::/path/before.png::/path/after.png'"
        )
    label = parts[0].strip()
    if not label:
        raise ValueError(f"empty label in --pair {spec!r}")
    before_raw = parts[1].strip()
    after_raw = parts[2].strip()
    if not before_raw and not after_raw:
        raise ValueError(f"pair {label!r} must provide at least one of before or after path")
    before_path = validate_png_file(pathlib.Path(before_raw)) if before_raw else None
    after_path = validate_png_file(pathlib.Path(after_raw)) if after_raw else None
    return ScreenshotPair(label=label, before_path=before_path, after_path=after_path)


def load_manifest_pairs(manifest_path: pathlib.Path) -> list[ScreenshotPair]:
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    raw_rows = data.get("rows")
    if not isinstance(raw_rows, list) or not raw_rows:
        raise ValueError(f"manifest {manifest_path} contains no screenshot rows")
    pairs: list[ScreenshotPair] = []
    for row in raw_rows:
        if not isinstance(row, dict):
            raise ValueError(f"invalid row entry in {manifest_path}: {row!r}")
        label = str(row.get("label") or "").strip()
        if not label:
            raise ValueError(f"manifest row missing label: {row!r}")
        before_val = row.get("before")
        after_val = row.get("after")
        before_path = validate_png_file(pathlib.Path(str(before_val))) if before_val else None
        after_path = validate_png_file(pathlib.Path(str(after_val))) if after_val else None
        if before_path is None and after_path is None:
            raise ValueError(f"manifest row {label!r} has neither before nor after image")
        pairs.append(ScreenshotPair(label=label, before_path=before_path, after_path=after_path))
    return pairs


def _img_tag(url: str, alt: str, width: int) -> str:
    safe_alt = html.escape(alt, quote=True)
    safe_url = html.escape(url, quote=True)
    return f'<img src="{safe_url}" width="{int(width)}" alt="{safe_alt}" />'


def render_comparison_markdown(
    rows: Sequence[ComparisonRow],
    *,
    summary: str | None = None,
    base_label: str = "`origin/main`",
    after_label: str = "PR branch",
    img_width: int = 380,
) -> str:
    if not rows:
        raise ValueError("at least one comparison row is required")
    lines = ["## Before / After Comparison (Synthetic Data)", ""]
    if summary and summary.strip():
        lines.append(summary.strip())
        lines.append("")
    lines.append(f"| View | Before ({base_label}) | After ({after_label}) |")
    lines.append("| --- | --- | --- |")
    for row in rows:
        safe_label = row.label.replace("|", "\\|")
        before_cell = (
            _img_tag(row.before_url, f"Before — {row.label}", img_width)
            if row.before_url
            else "_N/A_"
        )
        after_cell = (
            _img_tag(row.after_url, f"After — {row.label}", img_width)
            if row.after_url
            else "_N/A_"
        )
        lines.append(f"| {safe_label} | {before_cell} | {after_cell} |")
    lines.append("")
    return "\n".join(lines)


def _run_checked(
    cmd: list[str],
    *,
    cwd: pathlib.Path | None = None,
    input_text: str | None = None,
    context_label: str,
) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd is not None else None,
        input=input_text,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "").strip()
        raise RuntimeError(f"{context_label} failed (exit {proc.returncode}): {detail}")
    return proc


def _allocate_unique_filename(raw_name: str, used: set[str]) -> str:
    base = sanitize_gist_filename(raw_name)
    if base not in used:
        used.add(base)
        return base
    stem = base[:-4]
    idx = 2
    while True:
        candidate = f"{stem}-{idx}.png"
        if candidate not in used:
            used.add(candidate)
            return candidate
        idx += 1


def _plan_gist_files(
    pairs: Sequence[ScreenshotPair],
) -> tuple[list[tuple[str, pathlib.Path]], list[tuple[str, str | None, str | None]]]:
    used: set[str] = set()
    uploads: list[tuple[str, pathlib.Path]] = []
    row_plan: list[tuple[str, str | None, str | None]] = []
    for pair in pairs:
        before_name: str | None = None
        after_name: str | None = None
        if pair.before_path is not None:
            valid_before = validate_png_file(pair.before_path)
            before_name = _allocate_unique_filename(valid_before.name, used)
            uploads.append((before_name, valid_before))
        if pair.after_path is not None:
            valid_after = validate_png_file(pair.after_path)
            after_name = _allocate_unique_filename(valid_after.name, used)
            uploads.append((after_name, valid_after))
        row_plan.append((pair.label, before_name, after_name))
    return uploads, row_plan


def upload_pairs_to_secret_gist(
    pairs: Sequence[ScreenshotPair],
    *,
    title: str = "Before / After UI comparison (synthetic data)",
) -> GistUploadResult:
    if not pairs:
        raise ValueError("at least one screenshot pair is required")

    uploads, row_plan = _plan_gist_files(pairs)

    owner_proc = _run_checked(
        ["gh", "api", "user", "--jq", ".login"],
        context_label="resolve GitHub login via gh",
    )
    owner = owner_proc.stdout.strip()
    if not owner:
        raise RuntimeError("gh api user returned an empty login")

    gist_id: str | None = None
    try:
        with tempfile.TemporaryDirectory(prefix="agy-gist-upload-") as td:
            tmp_root = pathlib.Path(td)
            readme_path = tmp_root / "README.md"
            readme_path.write_text(
                f"# {title}\n\n"
                "Unlisted synthetic-data UI comparison screenshots for a Pull Request comment.\n",
                encoding="utf-8",
            )
            create_proc = _run_checked(
                ["gh", "gist", "create", "--desc", title, str(readme_path)],
                context_label="create unlisted GitHub Gist",
            )
            gist_id = parse_gist_id(create_proc.stdout)
            gist_url = f"https://gist.github.com/{owner}/{gist_id}"
            clone_dir = tmp_root / "gist-repo"
            git_auth_args = ["-c", "credential.helper=!gh auth git-credential"]
            _run_checked(
                ["git", *git_auth_args, "clone", f"https://gist.github.com/{gist_id}.git", str(clone_dir)],
                context_label="clone unlisted GitHub Gist",
            )
            for fname, src_path in uploads:
                shutil.copy2(src_path, clone_dir / fname)

            _run_checked(
                ["git", "add", "--", *[fname for fname, _ in uploads]],
                cwd=clone_dir,
                context_label="stage PNG screenshots in gist repo",
            )
            _run_checked(
                ["git", "-c", "commit.gpgsign=false", "commit", "-m", "Add synthetic Before/After UI screenshots"],
                cwd=clone_dir,
                context_label="commit PNG screenshots in gist repo",
            )
            _run_checked(
                ["git", *git_auth_args, "push", "origin", "HEAD"],
                cwd=clone_dir,
                context_label="push PNG screenshots to unlisted GitHub Gist",
            )
            sha_proc = _run_checked(
                ["git", "rev-parse", "HEAD"],
                cwd=clone_dir,
                context_label="resolve gist commit SHA",
            )
            commit_sha = sha_proc.stdout.strip()
            if not commit_sha:
                raise RuntimeError("git rev-parse HEAD returned empty SHA for gist")

            raw_prefix = f"https://gist.githubusercontent.com/{owner}/{gist_id}/raw/{commit_sha}"
            rows = [
                ComparisonRow(
                    label=label,
                    before_url=f"{raw_prefix}/{b_name}" if b_name else None,
                    after_url=f"{raw_prefix}/{a_name}" if a_name else None,
                )
                for label, b_name, a_name in row_plan
            ]
            return GistUploadResult(
                owner=owner,
                gist_id=gist_id,
                commit_sha=commit_sha,
                gist_url=gist_url,
                rows=rows,
            )
    except Exception:
        if gist_id:
            with contextlib.suppress(Exception):
                subprocess.run(
                    ["gh", "gist", "delete", gist_id, "--yes"],
                    capture_output=True,
                    text=True,
                    check=False,
                )
        raise


def _load_usage_fixture(usage_path: pathlib.Path) -> dict[str, Any]:
    raw = json.loads(usage_path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError(f"usage fixture must be a JSON object: {usage_path}")
    if "totals" in raw and "range" in raw:
        return {
            "1d": {**raw, "range": "1d"},
            "7d": {**raw, "range": "7d"},
            "30d": {**raw, "range": "30d"},
        }
    return raw


def _load_git_html(repo_root: pathlib.Path, git_ref: str, rel_path: str = "ui/dist/index.html") -> bytes:
    proc = subprocess.run(
        ["git", "show", f"{git_ref}:{rel_path}"],
        cwd=str(repo_root),
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0 or not proc.stdout:
        detail = proc.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"failed to read {git_ref}:{rel_path}: {detail}")
    return proc.stdout


def _load_repo_version(repo_root: pathlib.Path, git_ref: str | None = None) -> str:
    if git_ref is None:
        raw = (repo_root / "plugin" / "plugin.json").read_bytes()
    else:
        raw = _load_git_html(repo_root, git_ref, rel_path="plugin/plugin.json")
    data = json.loads(raw.decode("utf-8"))
    version = data.get("version") if isinstance(data, dict) else None
    if not isinstance(version, str) or not version.strip():
        source = f"{git_ref}:plugin/plugin.json" if git_ref else "plugin/plugin.json"
        raise ValueError(f"missing or invalid version in {source}")
    return version.strip()


def apply_snapshot_version(snapshot: dict[str, Any], version: str) -> dict[str, Any]:
    """Return a deep copy of snapshot stamped with version across binary/proxy/update fields."""
    stamped = copy.deepcopy(snapshot)
    stamped["binary_version"] = version
    if isinstance(stamped.get("proxy"), dict):
        stamped["proxy"]["version"] = version
    if isinstance(stamped.get("update"), dict) and "current_version" in stamped["update"]:
        stamped["update"]["current_version"] = version
    return stamped


def _capture_variant_screenshots(
    *,
    repo_root: pathlib.Path,
    html_bytes: bytes,
    prefix: str,
    out_dir: pathlib.Path,
    tabs: Sequence[str],
    themes: Sequence[str],
    viewport: tuple[int, int],
    scale: float,
    snapshot: dict[str, Any],
    usage_by_range: dict[str, Any],
    highlights: dict[str | None, list[str]] | None = None,
    clicks: dict[str | None, list[str]] | None = None,
    settle_secs: float = 0.15,
) -> dict[tuple[str, str], pathlib.Path]:
    e2e_dir = repo_root / "e2e"
    if str(e2e_dir) not in sys.path:
        sys.path.insert(0, str(e2e_dir))
    import cdp_smoke  # noqa: E402

    chrome_bin = cdp_smoke.find_chrome_binary()
    if not chrome_bin:
        raise RuntimeError(
            "Headless Chrome not found (install Chrome/Chromium or set AGY_E2E_CHROME_BIN)"
        )

    boot = {
        "theme": themes[0],
        "initialSnapshot": snapshot,
        "initialUsage": usage_by_range,
    }
    captured: dict[tuple[str, str], pathlib.Path] = {}
    with cdp_smoke.UiCdpSession(
        html_bytes,
        chrome_bin=chrome_bin,
        boot_config=boot,
        viewport=viewport,
        device_scale_factor=scale,
    ) as session:
        for theme in themes:
            session.set_theme(theme)
            for tab in tabs:
                tab_id = f"tab-{tab}"
                session.eval_app(f"document.getElementById({json.dumps(tab_id)})?.click()")
                session.wait_for(
                    f"document.getElementById({json.dumps(tab_id)})?.getAttribute('aria-selected') === 'true'",
                    timeout=5.0,
                )
                session.eval_app(
                    "document.querySelectorAll('[popover]:popover-open').forEach((el) => el.hidePopover?.())"
                )
                for sel in selectors_for_tab(clicks or {}, tab):
                    session.eval_app(f"document.querySelector({json.dumps(sel)})?.click()")
                if settle_secs > 0:
                    time.sleep(settle_secs)
                out_path = out_dir / f"{prefix}-{tab}-{theme}.png"
                tab_selectors = selectors_for_tab(highlights or {}, tab)
                with highlighted_elements(session, tab_selectors):
                    session.capture_screenshot(out_path)
                session.eval_app(
                    "document.querySelectorAll('[popover]:popover-open').forEach((el) => el.hidePopover?.())"
                )
                captured[(tab, theme)] = out_path
        session.assert_no_console_errors()
    return captured


def _cmd_capture(args: argparse.Namespace) -> int:
    repo_root = repo_root_from_script()
    viewport = parse_viewport(args.viewport)
    tabs = parse_csv_choices(args.tabs, _VALID_TABS)
    themes = parse_csv_choices(args.themes, _VALID_THEMES)
    highlights = parse_highlight_specs(args.highlight)
    clicks = parse_highlight_specs(args.click)
    if args.scale <= 0 or args.scale > 4.0:
        raise ValueError(f"--scale must be in (0, 4.0], got {args.scale}")

    if args.out_dir:
        out_dir = ensure_outside_repo(pathlib.Path(args.out_dir), repo_root)
        out_dir.mkdir(parents=True, exist_ok=True)
    else:
        out_dir = ensure_outside_repo(
            pathlib.Path(tempfile.mkdtemp(prefix="agy-pr-screenshots-")),
            repo_root,
        )

    snapshot_path = (
        pathlib.Path(args.snapshot).expanduser().resolve()
        if args.snapshot
        else repo_root / "ui" / "tests" / "fixtures" / "settings_snapshot_active.json"
    )
    usage_path = (
        pathlib.Path(args.usage).expanduser().resolve()
        if args.usage
        else repo_root / "ui" / "tests" / "fixtures" / "usage_summary_7d.json"
    )
    snapshot = json.loads(snapshot_path.read_text(encoding="utf-8"))
    usage_by_range = _load_usage_fixture(usage_path)

    if args.snapshot:
        before_snapshot = snapshot
        after_snapshot = snapshot
    else:
        before_snapshot = apply_snapshot_version(
            snapshot, _load_repo_version(repo_root, args.base_ref)
        )
        after_snapshot = apply_snapshot_version(
            snapshot, _load_repo_version(repo_root, None)
        )

    before_map: dict[tuple[str, str], pathlib.Path] = {}
    after_map: dict[tuple[str, str], pathlib.Path] = {}

    if not args.after_only:
        before_html = _load_git_html(repo_root, args.base_ref)
        before_map = _capture_variant_screenshots(
            repo_root=repo_root,
            html_bytes=before_html,
            prefix="before",
            out_dir=out_dir,
            tabs=tabs,
            themes=themes,
            viewport=viewport,
            scale=args.scale,
            snapshot=before_snapshot,
            usage_by_range=usage_by_range,
            highlights=highlights,
            clicks=clicks,
        )

    if not args.before_only:
        after_path = pathlib.Path(args.after_html)
        if not after_path.is_absolute():
            after_path = repo_root / after_path
        if not after_path.is_file():
            raise RuntimeError(
                f"After UI bundle missing at {after_path}; run 'npm --prefix ui run build' first"
            )
        after_map = _capture_variant_screenshots(
            repo_root=repo_root,
            html_bytes=after_path.read_bytes(),
            prefix="after",
            out_dir=out_dir,
            tabs=tabs,
            themes=themes,
            viewport=viewport,
            scale=args.scale,
            snapshot=after_snapshot,
            usage_by_range=usage_by_range,
            highlights=highlights,
            clicks=clicks,
        )

    rows: list[dict[str, Any]] = []
    for tab in tabs:
        for theme in themes:
            label = f"{_TAB_TITLES[tab]} ({_THEME_TITLES[theme]})"
            before_file = before_map.get((tab, theme))
            after_file = after_map.get((tab, theme))
            rows.append(
                {
                    "label": label,
                    "before": str(before_file) if before_file else None,
                    "after": str(after_file) if after_file else None,
                }
            )

    manifest = {
        "base_ref": args.base_ref,
        "viewport": f"{viewport[0]}x{viewport[1]}",
        "scale": args.scale,
        "tabs": tabs,
        "themes": themes,
        "highlights": list(args.highlight or []),
        "rows": rows,
    }
    manifest_path = out_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

    print(f"Captured {len(rows)} Before/After row(s) in {out_dir}")
    print(f"Manifest: {manifest_path}")
    print(
        "Next: python3 -B scripts/pr_screenshots.py upload "
        f"--manifest {manifest_path} --post-pr <PR_NUMBER>"
    )
    return 0


def _cmd_upload(args: argparse.Namespace) -> int:
    if not (100 <= args.width <= 1200):
        raise ValueError(f"--width must be between 100 and 1200, got {args.width}")

    pairs: list[ScreenshotPair] = []
    manifest_meta: dict[str, Any] = {}
    if args.manifest:
        manifest_path = pathlib.Path(args.manifest).expanduser().resolve()
        manifest_meta = json.loads(manifest_path.read_text(encoding="utf-8"))
        pairs.extend(load_manifest_pairs(manifest_path))
    for spec in args.pair or []:
        pairs.append(parse_pair_spec(spec))

    if not pairs:
        raise ValueError("provide --manifest <path> and/or at least one --pair")

    summary = args.summary
    if not summary and manifest_meta:
        vp = manifest_meta.get("viewport")
        scale = manifest_meta.get("scale")
        if vp:
            scale_part = f" at `{scale:g}x`" if isinstance(scale, (int, float)) else ""
            summary = (
                f"Rendered in headless Chrome (`{vp}`{scale_part}) using strictly synthetic fixtures "
                "(zero real user data, usage DBs, or credentials)."
            )

    if args.dry_run:
        _, row_plan = _plan_gist_files(pairs)
        rows = [
            ComparisonRow(
                label=label,
                before_url=(
                    f"https://gist.githubusercontent.com/OWNER/GIST_ID/raw/COMMIT_SHA/{b_name}"
                    if b_name
                    else None
                ),
                after_url=(
                    f"https://gist.githubusercontent.com/OWNER/GIST_ID/raw/COMMIT_SHA/{a_name}"
                    if a_name
                    else None
                ),
            )
            for label, b_name, a_name in row_plan
        ]
    else:
        upload_res = upload_pairs_to_secret_gist(pairs, title=args.title)
        rows = upload_res.rows

    markdown = render_comparison_markdown(
        rows,
        summary=summary,
        base_label=args.base_label,
        after_label=args.after_label,
        img_width=args.width,
    )

    if args.markdown_out:
        md_out = pathlib.Path(args.markdown_out).expanduser().resolve()
        md_out.parent.mkdir(parents=True, exist_ok=True)
        md_out.write_text(markdown, encoding="utf-8")

    if args.post_pr is not None:
        if args.dry_run:
            raise ValueError("--post-pr cannot be combined with --dry-run")
        _run_checked(
            ["gh", "pr", "comment", str(args.post_pr), "--body-file", "-"],
            input_text=markdown,
            context_label=f"post PR #{args.post_pr} comparison comment",
        )
        print(f"Posted Before / After screenshot comparison comment to PR #{args.post_pr}.")
    else:
        sys.stdout.write(markdown)
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Capture and upload synthetic Before / After UI screenshots for PR comments."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    cap = sub.add_parser("capture", help="Render Before/After PNGs in headless Chrome with synthetic fixtures.")
    cap.add_argument("--out-dir", help="Output directory outside the git repo (default: new temp dir).")
    cap.add_argument("--base-ref", default="origin/main", help="Git ref for Before UI bundle (default: origin/main).")
    cap.add_argument("--after-html", default="ui/dist/index.html", help="Path to After UI bundle HTML.")
    cap.add_argument("--tabs", default="monitor,usage,settings", help="Comma-separated tabs (monitor,usage,settings).")
    cap.add_argument("--themes", default="dark,light", help="Comma-separated themes (dark,light).")
    cap.add_argument("--viewport", default="460x760", help="Viewport WxH (default: 460x760).")
    cap.add_argument("--scale", type=float, default=2.0, help="Device scale factor (default: 2.0).")
    cap.add_argument("--snapshot", help="Optional custom synthetic settings snapshot JSON path.")
    cap.add_argument("--usage", help="Optional custom synthetic usage summary JSON path.")
    cap.add_argument(
        "--highlight",
        action="append",
        help="Repeatable CSS selector (or 'tab:selector') to highlight/circle changed UI regions in screenshots.",
    )
    cap.add_argument(
        "--click",
        action="append",
        help="Repeatable CSS selector (or 'tab:selector') to click before capturing screenshots.",
    )
    side = cap.add_mutually_exclusive_group()
    side.add_argument("--before-only", action="store_true", help="Capture only Before screenshots.")
    side.add_argument("--after-only", action="store_true", help="Capture only After screenshots.")

    up = sub.add_parser("upload", help="Upload PNGs to an unlisted GitHub Gist and render/post PR Markdown.")
    up.add_argument("--manifest", help="Path to manifest.json generated by `capture`.")
    up.add_argument(
        "--pair",
        action="append",
        help="Repeatable custom pair: 'Label::/tmp/before.png::/tmp/after.png' (omit path for N/A).",
    )
    up.add_argument(
        "--title",
        default="Before / After UI comparison (synthetic data)",
        help="Description for the unlisted GitHub Gist.",
    )
    up.add_argument("--summary", help="Optional note shown above the comparison table.")
    up.add_argument("--base-label", default="`origin/main`", help="Column header label for Before.")
    up.add_argument("--after-label", default="PR branch", help="Column header label for After.")
    up.add_argument("--width", type=int, default=380, help="Rendered <img> width in px (default: 380).")
    up.add_argument("--markdown-out", help="Optional file path to write the generated Markdown.")
    up.add_argument("--post-pr", type=int, help="Post the generated Markdown directly to this PR via `gh pr comment`.")
    up.add_argument("--dry-run", action="store_true", help="Validate inputs and print placeholder Markdown without network calls.")

    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(list(argv) if argv is not None else None)
    try:
        if args.command == "capture":
            return _cmd_capture(args)
        if args.command == "upload":
            return _cmd_upload(args)
        parser.error(f"unknown command: {args.command}")
        return 2
    except (ValueError, RuntimeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

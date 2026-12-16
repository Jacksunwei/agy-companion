#!/usr/bin/env python3
"""Inject the Cloudflare Web Analytics beacon into static HTML files at deploy time."""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import sys

sys.dont_write_bytecode = True

TOKEN_ENV_VAR = "CLOUDFLARE_WEB_ANALYTICS_TOKEN"
TOKEN_PATTERN = re.compile(r"[A-Za-z0-9_-]{8,128}")
BEACON_SCRIPT_SRC = "https://static.cloudflareinsights.com/beacon.min.js"
BEACON_MARKER = "static.cloudflareinsights.com/beacon.min.js"
BODY_CLOSE_RE = re.compile(r"</body>", re.IGNORECASE)
GOOGLE_VERIFICATION_FILENAME_RE = re.compile(r"google[0-9a-f]+\.html", re.IGNORECASE)
GOOGLE_VERIFICATION_CONTENT_PREFIX = "google-site-verification:"


def is_google_site_verification(rel_posix: str, text: str) -> bool:
    if "/" in rel_posix:
        return False
    if not GOOGLE_VERIFICATION_FILENAME_RE.fullmatch(rel_posix):
        return False
    return text.lstrip().startswith(GOOGLE_VERIFICATION_CONTENT_PREFIX)


def build_beacon_snippet(token: str) -> str:
    config = json.dumps({"token": token, "spa": False}, separators=(",", ":"))
    return f'  <script defer src="{BEACON_SCRIPT_SRC}" data-cf-beacon=\'{config}\'></script>\n'


def collect_html_files(site_dir: pathlib.Path) -> list[tuple[str, pathlib.Path]]:
    if not site_dir.exists() or site_dir.is_symlink() or not site_dir.is_dir():
        raise ValueError(f"site_dir must be an existing non-symlink directory: {site_dir}")

    resolved_root = site_dir.resolve(strict=True)
    collected: list[tuple[str, pathlib.Path]] = []

    for dirpath_str, dirnames, filenames in os.walk(site_dir, followlinks=False):
        dirpath = pathlib.Path(dirpath_str)
        dirnames[:] = sorted(
            d for d in dirnames if not (dirpath / d).is_symlink()
        )
        for filename in sorted(filenames):
            if not filename.endswith(".html"):
                continue
            candidate = dirpath / filename
            if candidate.is_symlink():
                continue
            resolved_candidate = candidate.resolve(strict=True)
            if not resolved_candidate.is_relative_to(resolved_root):
                raise ValueError(
                    f"refusing HTML file resolving outside site_dir: {candidate.relative_to(site_dir).as_posix()}"
                )
            if not candidate.is_file():
                continue
            rel_posix = candidate.relative_to(site_dir).as_posix()
            collected.append((rel_posix, candidate))

    collected.sort(key=lambda item: item[0])
    return collected


def inject_site(site_dir: pathlib.Path, token: str) -> tuple[int, int]:
    html_files = collect_html_files(site_dir)
    if not html_files:
        raise ValueError(f"no regular *.html files found under {site_dir}")

    snippet = build_beacon_snippet(token)
    pending_writes: list[tuple[pathlib.Path, str]] = []
    skipped = 0

    for rel_posix, html_path in html_files:
        text = html_path.read_text(encoding="utf-8")
        if is_google_site_verification(rel_posix, text):
            skipped += 1
            continue
        if BEACON_MARKER in text:
            skipped += 1
            continue

        matches = list(BODY_CLOSE_RE.finditer(text))
        if not matches:
            raise ValueError(f"missing closing </body> tag in {rel_posix}")

        insert_at = matches[-1].start()
        prefix = "" if (insert_at == 0 or text[insert_at - 1] == "\n") else "\n"
        updated = f"{text[:insert_at]}{prefix}{snippet}{text[insert_at:]}"
        pending_writes.append((html_path, updated))

    for html_path, updated in pending_writes:
        html_path.write_text(updated, encoding="utf-8")

    return len(pending_writes), skipped


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Inject Cloudflare Web Analytics beacon into built static HTML files."
    )
    parser.add_argument(
        "site_dir",
        type=pathlib.Path,
        help="Path to the assembled static site directory (e.g. _site).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)

    token = os.environ.get(TOKEN_ENV_VAR, "").strip()
    if token == "":
        print(
            f"Cloudflare Web Analytics: {TOKEN_ENV_VAR} is unset; skipping beacon injection."
        )
        return 0

    if not TOKEN_PATTERN.fullmatch(token):
        print(
            f"Error: {TOKEN_ENV_VAR} has invalid format "
            "(expected 8-128 characters matching [A-Za-z0-9_-]).",
            file=sys.stderr,
        )
        return 1

    try:
        injected, skipped = inject_site(args.site_dir, token)
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        print(f"Error: {exc}", file=sys.stderr)
        return 1

    print(
        f"Cloudflare Web Analytics: injected beacon into {injected} file(s) ({skipped} skipped)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

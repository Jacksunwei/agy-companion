#!/usr/bin/env python3
"""Unit tests for check.py ui/src/whats_new.json schema and final-release gate."""

from __future__ import annotations

import json
import pathlib
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import check  # noqa: E402


def _valid_entry(minor: str = "0.1", prev_label: str = "0.1.0") -> dict[str, object]:
    return {
        "minor": minor,
        "prevLabel": prev_label,
        "compareUrl": f"https://github.com/Jacksunwei/agy-companion/compare/v{prev_label}...v{minor}.0",
        "highlights": [
            {
                "kind": "new",
                "title": "Feature A",
                "detail": "Adds capability A.",
            },
            {
                "kind": "improved",
                "title": "Flow B",
                "detail": "From manual steps \u2192 to one click.",
            },
        ],
    }


def _write_temp_manifest_repo(
    root: pathlib.Path,
    *,
    cargo_version: str,
    manifest_obj: object,
) -> None:
    (root / "Cargo.toml").write_text(
        f'[workspace]\nmembers = []\n\n[workspace.package]\nversion = "{cargo_version}"\n',
        encoding="utf-8",
    )
    ui_src = root / "ui" / "src"
    ui_src.mkdir(parents=True, exist_ok=True)
    (ui_src / "whats_new.json").write_text(
        json.dumps(manifest_obj, indent=2) + "\n",
        encoding="utf-8",
    )


class TestValidateWhatsNewManifest(unittest.TestCase):
    def test_real_repo_manifest_passes(self) -> None:
        self.assertEqual(check._validate_whats_new_manifest(REPO_ROOT), [])

    def test_dev_build_allows_missing_in_progress_minor(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_temp_manifest_repo(
                root,
                cargo_version="0.2.0-dev.0",
                manifest_obj=[_valid_entry("0.1", "0.1.0")],
            )
            self.assertEqual(check._validate_whats_new_manifest(root), [])

    def test_final_release_fails_closed_when_current_minor_missing(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_temp_manifest_repo(
                root,
                cargo_version="0.2.0",
                manifest_obj=[_valid_entry("0.1", "0.1.0")],
            )
            errors = check._validate_whats_new_manifest(root)
            self.assertEqual(len(errors), 1)
            self.assertIn("0.2", errors[0])
            self.assertIn("final release", errors[0])

    def test_final_release_passes_when_current_minor_present(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            _write_temp_manifest_repo(
                root,
                cargo_version="0.2.0",
                manifest_obj=[_valid_entry("0.1", "0.1.0"), _valid_entry("0.2", "0.1")],
            )
            self.assertEqual(check._validate_whats_new_manifest(root), [])

    def test_missing_or_malformed_json_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "Cargo.toml").write_text(
                '[workspace]\n[workspace.package]\nversion = "0.1.9-dev.0"\n',
                encoding="utf-8",
            )
            errors = check._validate_whats_new_manifest(root)
            self.assertEqual(errors, ["missing ui/src/whats_new.json"])

            ui_src = root / "ui" / "src"
            ui_src.mkdir(parents=True, exist_ok=True)
            (ui_src / "whats_new.json").write_text("{not json", encoding="utf-8")
            self.assertTrue(check._validate_whats_new_manifest(root))

            (ui_src / "whats_new.json").write_text("{}", encoding="utf-8")
            self.assertEqual(
                check._validate_whats_new_manifest(root),
                ["ui/src/whats_new.json root must be a JSON array"],
            )

    def test_rejects_invalid_schema_fields(self) -> None:
        cases: list[tuple[str, object]] = [
            ("non_object_entry", ["0.1"]),
            ("bad_minor_prefix", [{**_valid_entry(), "minor": "v0.1"}]),
            ("bad_minor_leading_zero", [{**_valid_entry(), "minor": "01.0"}]),
            ("duplicate_minor", [_valid_entry("0.1", "0.1.0"), _valid_entry("0.1", "0.1.0")]),
            ("empty_prev_label", [{**_valid_entry(), "prevLabel": "   "}]),
            (
                "http_compare_url",
                [{**_valid_entry(), "compareUrl": "http://github.com/Jacksunwei/agy-companion/releases"}],
            ),
            (
                "wrong_repo_compare_url",
                [{**_valid_entry(), "compareUrl": "https://example.com/compare"}],
            ),
            (
                "whitespace_compare_url",
                [{**_valid_entry(), "compareUrl": "https://github.com/Jacksunwei/agy-companion/releases v0.1"}],
            ),
            ("empty_highlights", [{**_valid_entry(), "highlights": []}]),
            (
                "too_many_highlights",
                [
                    {
                        **_valid_entry(),
                        "highlights": [
                            {"kind": "new", "title": f"Item {i}", "detail": "Detail"}
                            for i in range(6)
                        ],
                    }
                ],
            ),
            (
                "invalid_kind",
                [
                    {
                        **_valid_entry(),
                        "highlights": [{"kind": "fixed", "title": "Bug", "detail": "Fixed"}],
                    }
                ],
            ),
            (
                "empty_title",
                [
                    {
                        **_valid_entry(),
                        "highlights": [{"kind": "new", "title": "", "detail": "Detail"}],
                    }
                ],
            ),
            (
                "empty_detail",
                [
                    {
                        **_valid_entry(),
                        "highlights": [{"kind": "new", "title": "Title", "detail": "  "}],
                    }
                ],
            ),
        ]

        for label, manifest_obj in cases:
            with self.subTest(label=label):
                with tempfile.TemporaryDirectory() as td:
                    root = pathlib.Path(td)
                    _write_temp_manifest_repo(
                        root,
                        cargo_version="0.1.9-dev.0",
                        manifest_obj=manifest_obj,
                    )
                    errors = check._validate_whats_new_manifest(root)
                    self.assertTrue(errors, f"Expected validation error for {label}")


if __name__ == "__main__":
    unittest.main()

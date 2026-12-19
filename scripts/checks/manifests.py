"""Manifest sync, TOML parsing, whats_new.json, npm platform, README URL, and py_compile checks."""

from __future__ import annotations

import json
import os
import pathlib
import py_compile
import re
import sys
import tempfile

_SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent.parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

import versioning  # noqa: E402

from .docs_audit import _README_MD_LINK_RE  # noqa: E402

MAX_UI_BUNDLE_BYTES = 512_000

_WHATS_NEW_MINOR_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
_WHATS_NEW_COMPARE_PREFIX = "https://github.com/Jacksunwei/agy-companion/"
_README_HTML_ATTR_RE = re.compile(r"""\b(?:src|href)\s*=\s*(?:"([^"]+)"|'([^']+)')""", re.IGNORECASE)


def _parse_toml_value(path: pathlib.Path, section: str, key: str) -> str:
    return _parse_toml_value_text(path.read_text(encoding="utf-8"), section, key, str(path))


def _parse_toml_value_text(text: str, section: str, key: str, label: str) -> str:
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(text)
        node: object = data
        for part in section.split("."):
            if not isinstance(node, dict) or part not in node:
                raise KeyError(f"missing [{section}]")
            node = node[part]
        if not isinstance(node, dict) or key not in node:
            raise KeyError(f"missing [{section}].{key}")
        val = node[key]
        if not isinstance(val, str) or not val:
            raise ValueError(f"[{section}].{key} must be a non-empty string")
        return val
    except ImportError:
        in_sec = False
        sec_re = re.compile(r"^\s*\[" + re.escape(section) + r"\]\s*(?:#.*)?$")
        any_sec_re = re.compile(r"^\s*\[")
        key_re = re.compile(r"^\s*" + re.escape(key) + r'\s*=\s*"([^"]+)"\s*(?:#.*)?$')
        for line in text.splitlines():
            if sec_re.match(line):
                in_sec = True
                continue
            if any_sec_re.match(line):
                in_sec = False
                continue
            if in_sec:
                m = key_re.match(line)
                if m:
                    return m.group(1)
        raise ValueError(f"could not locate [{section}].{key} in {label}")


def _validate_whats_new_manifest(root: pathlib.Path) -> list[str]:
    errors: list[str] = []
    manifest_path = root / "ui" / "src" / "whats_new.json"
    if not manifest_path.is_file():
        return ["missing ui/src/whats_new.json"]

    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"ui/src/whats_new.json must be valid UTF-8 JSON: {exc}"]

    if not isinstance(data, list):
        return ["ui/src/whats_new.json root must be a JSON array"]

    seen_minors: set[str] = set()
    for idx, entry in enumerate(data):
        ctx = f"ui/src/whats_new.json[{idx}]"
        if not isinstance(entry, dict):
            errors.append(f"{ctx} must be an object")
            continue

        minor = entry.get("minor")
        if not isinstance(minor, str) or not _WHATS_NEW_MINOR_RE.match(minor):
            errors.append(f"{ctx}.minor must match X.Y (got {minor!r})")
        elif minor in seen_minors:
            errors.append(f"{ctx}.minor {minor!r} is duplicated")
        else:
            seen_minors.add(minor)

        prev_label = entry.get("prevLabel")
        if not isinstance(prev_label, str) or not prev_label.strip():
            errors.append(f"{ctx}.prevLabel must be a non-empty string")

        compare_url = entry.get("compareUrl")
        if (
            not isinstance(compare_url, str)
            or not compare_url.startswith(_WHATS_NEW_COMPARE_PREFIX)
            or len(compare_url) <= len(_WHATS_NEW_COMPARE_PREFIX)
            or any(ch.isspace() for ch in compare_url)
        ):
            errors.append(
                f"{ctx}.compareUrl must start with {_WHATS_NEW_COMPARE_PREFIX!r} without whitespace"
            )

        highlights = entry.get("highlights")
        if not isinstance(highlights, list) or not (1 <= len(highlights) <= 5):
            errors.append(f"{ctx}.highlights must be a list of 1..=5 items")
            continue

        for h_idx, item in enumerate(highlights):
            h_ctx = f"{ctx}.highlights[{h_idx}]"
            if not isinstance(item, dict):
                errors.append(f"{h_ctx} must be an object")
                continue
            kind = item.get("kind")
            if kind not in ("new", "improved"):
                errors.append(f"{h_ctx}.kind must be 'new' or 'improved' (got {kind!r})")
            title = item.get("title")
            if not isinstance(title, str) or not title.strip():
                errors.append(f"{h_ctx}.title must be a non-empty string")
            detail = item.get("detail")
            if not isinstance(detail, str) or not detail.strip():
                errors.append(f"{h_ctx}.detail must be a non-empty string")

    cargo_toml = root / "Cargo.toml"
    if not cargo_toml.is_file():
        errors.append("missing Cargo.toml for ui/src/whats_new.json release validation")
    else:
        try:
            cargo_ver = _parse_toml_value(cargo_toml, "workspace.package", "version")
            parsed = versioning.parse_version(cargo_ver)
        except Exception as exc:
            errors.append(f"failed to parse Cargo.toml [workspace.package].version: {exc}")
        else:
            if parsed.is_final:
                cur_minor = f"{parsed.major}.{parsed.minor}"
                if cur_minor not in seen_minors:
                    errors.append(
                        f"ui/src/whats_new.json missing required entry for final release minor "
                        f"{cur_minor!r} (Cargo.toml version={cargo_ver})"
                    )

    return errors


def _validate_manifests_and_py_compile(root: pathlib.Path) -> tuple[str | None, list[str]]:
    errors: list[str] = []
    cargo_toml = root / "Cargo.toml"
    plugin_json = root / "plugin" / "plugin.json"
    npm_pkg_json = root / "packages" / "npm" / "agy-companion" / "package.json"
    pyproject_toml = root / "packages" / "python" / "pyproject.toml"
    py_src_root = root / "packages" / "python" / "python"

    for required in (cargo_toml, plugin_json, npm_pkg_json, pyproject_toml):
        if not required.is_file():
            errors.append(f"missing required manifest: {required.relative_to(root).as_posix()}")

    if errors:
        return None, errors

    try:
        cargo_ver = _parse_toml_value(cargo_toml, "workspace.package", "version")
        plugin_data = json.loads(plugin_json.read_text(encoding="utf-8"))
        plugin_ver = plugin_data.get("version")
        npm_data = json.loads(npm_pkg_json.read_text(encoding="utf-8"))
        npm_ver = npm_data.get("version")
        py_ver = _parse_toml_value(pyproject_toml, "project", "version")
        py_requires_python = _parse_toml_value(pyproject_toml, "project", "requires-python")
        py_readme = _parse_toml_value(pyproject_toml, "project", "readme")
        maturin_bindings = _parse_toml_value(pyproject_toml, "tool.maturin", "bindings")
        maturin_manifest = _parse_toml_value(pyproject_toml, "tool.maturin", "manifest-path")
        maturin_module = _parse_toml_value(pyproject_toml, "tool.maturin", "module-name")
    except Exception as exc:
        return None, [str(exc)]

    if not (cargo_ver == plugin_ver == npm_ver == py_ver):
        errors.append(
            f"4-way version mismatch: Cargo.toml={cargo_ver!r}, "
            f"plugin/plugin.json={plugin_ver!r}, "
            f"packages/npm/agy-companion/package.json={npm_ver!r}, "
            f"packages/python/pyproject.toml={py_ver!r}"
        )

    try:
        versioning.parse_version(cargo_ver)
    except ValueError as exc:
        errors.append(f"Cargo.toml [workspace.package].version {exc}")

    expected_publish = {"registry": "https://registry.npmjs.org/", "access": "public"}
    if npm_data.get("publishConfig") != expected_publish:
        errors.append(
            f"packages/npm/agy-companion/package.json publishConfig must be {expected_publish!r}, "
            f"got {npm_data.get('publishConfig')!r}"
        )

    expected_bin = {
        "agy-companion": "bin/agy-companion.js",
        "agyc": "bin/agy-companion.js",
    }
    if npm_data.get("bin") != expected_bin:
        errors.append(
            f"packages/npm/agy-companion/package.json bin must be {expected_bin!r}, "
            f"got {npm_data.get('bin')!r}"
        )

    expected_targets = {
        "@agy-companion/darwin-arm64",
        "@agy-companion/darwin-x64",
        "@agy-companion/linux-x64",
        "@agy-companion/linux-arm64",
        "@agy-companion/win32-x64",
    }
    opt_deps = npm_data.get("optionalDependencies")
    if not isinstance(opt_deps, dict):
        errors.append("packages/npm/agy-companion/package.json missing optionalDependencies object")
    else:
        missing_targets = sorted(expected_targets - set(opt_deps.keys()))
        if missing_targets:
            errors.append(f"optionalDependencies missing targets: {missing_targets}")
        for dep_name, dep_ver in sorted(opt_deps.items()):
            if dep_name.startswith("@agy-companion/") and dep_ver != cargo_ver:
                errors.append(f"optionalDependencies[{dep_name!r}]={dep_ver!r} != {cargo_ver!r}")

    if py_requires_python != ">=3.11":
        errors.append(
            f"[project].requires-python must be '>=3.11', got {py_requires_python!r}"
        )

    if py_readme != "../../README.md":
        errors.append(
            f"[project].readme must be '../../README.md', got {py_readme!r}"
        )
    else:
        resolved_readme = (pyproject_toml.parent / py_readme).resolve()
        if not resolved_readme.is_file():
            errors.append(f"[project].readme target does not exist: {py_readme}")

    if maturin_bindings != "bin":
        errors.append(f"[tool.maturin].bindings must be 'bin', got {maturin_bindings!r}")

    if maturin_module != "agy_companion":
        errors.append(
            f"[tool.maturin].module-name must be 'agy_companion', got {maturin_module!r}"
        )

    resolved_manifest = (pyproject_toml.parent / maturin_manifest).resolve()
    if not resolved_manifest.is_file():
        errors.append(f"[tool.maturin].manifest-path does not exist: {maturin_manifest}")

    py_init = py_src_root / "agy_companion" / "__init__.py"
    if not py_init.is_file():
        errors.append("missing packages/python/python/agy_companion/__init__.py")
    else:
        py_files = sorted(py_src_root.rglob("*.py"))
        e2e_runner = root / "e2e" / "run_e2e.py"
        if e2e_runner.is_file():
            py_files.extend(
                sorted(p for p in (root / "e2e").rglob("*.py") if "__pycache__" not in p.parts)
            )
        scripts_dir = root / "scripts"
        if scripts_dir.is_dir():
            py_files.extend(
                sorted(p for p in scripts_dir.rglob("*.py") if "__pycache__" not in p.parts)
            )
        with tempfile.TemporaryDirectory() as td:
            for idx, py_file in enumerate(py_files):
                try:
                    py_compile.compile(
                        str(py_file),
                        cfile=os.path.join(td, f"mod_{idx}.pyc"),
                        doraise=True,
                    )
                except py_compile.PyCompileError as exc:
                    errors.append(f"py_compile failed for {py_file.relative_to(root).as_posix()}: {exc}")

    return cargo_ver, errors


def _validate_generated_platform_pkgs(out_dir: pathlib.Path, expected_ver: str) -> list[str]:
    expected_publish = {"registry": "https://registry.npmjs.org/", "access": "public"}
    targets = {
        "darwin-arm64": (["darwin"], ["arm64"]),
        "darwin-x64": (["darwin"], ["x64"]),
        "linux-x64": (["linux"], ["x64"]),
        "linux-arm64": (["linux"], ["arm64"]),
        "win32-x64": (["win32"], ["x64"]),
    }
    errors: list[str] = []
    for target, (exp_os, exp_cpu) in targets.items():
        manifest_path = out_dir / target / "package.json"
        if not manifest_path.is_file():
            errors.append(f"missing generated manifest: {target}/package.json")
            continue
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
        if data.get("name") != f"@agy-companion/{target}":
            errors.append(f"{target}: unexpected name {data.get('name')!r}")
        if data.get("version") != expected_ver:
            errors.append(f"{target}: version {data.get('version')!r} != {expected_ver!r}")
        if data.get("publishConfig") != expected_publish:
            errors.append(f"{target}: unexpected publishConfig {data.get('publishConfig')!r}")
        if data.get("os") != exp_os or data.get("cpu") != exp_cpu:
            errors.append(f"{target}: unexpected os/cpu {data.get('os')!r}/{data.get('cpu')!r}")
        if data.get("files") != ["bin/"]:
            errors.append(f"{target}: unexpected files {data.get('files')!r}")
        if data.get("preferUnplugged") is not True:
            errors.append(f"{target}: preferUnplugged must be true")
        if "exports" in data:
            errors.append(f"{target}: must omit 'exports' field")
        repo_dir = (
            data.get("repository", {}).get("directory")
            if isinstance(data.get("repository"), dict)
            else None
        )
        if repo_dir != "packages/npm":
            errors.append(f"{target}: repository.directory must be 'packages/npm', got {repo_dir!r}")
        readme_path = out_dir / target / "README.md"
        if not readme_path.is_file() or not readme_path.read_text(encoding="utf-8").strip():
            errors.append(f"{target}: missing or empty generated README.md")
    return errors


def _validate_readme_absolute_urls(readme_path: pathlib.Path) -> list[str]:
    if not readme_path.is_file():
        return [f"missing {readme_path.name}"]

    errors: list[str] = []
    in_fence = False
    for idx, line in enumerate(readme_path.read_text(encoding="utf-8").splitlines(), start=1):
        stripped = line.lstrip()
        if stripped.startswith("```"):
            in_fence = not in_fence
            continue
        if in_fence:
            continue

        for match in _README_HTML_ATTR_RE.finditer(line):
            url = (match.group(1) or match.group(2) or "").strip()
            if url and not url.startswith(("https://", "http://", "#", "mailto:")):
                errors.append(f"README.md:{idx}: relative HTML src/href {url!r}")

        for match in _README_MD_LINK_RE.finditer(line):
            url = match.group(1).strip()
            if url and not url.startswith(("https://", "http://", "#", "mailto:")):
                errors.append(f"README.md:{idx}: relative Markdown link {url!r}")

    return errors

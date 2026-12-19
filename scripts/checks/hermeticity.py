"""Static hermeticity, S3/S4/S5 security, and commit-hygiene regex/AST guards."""

from __future__ import annotations

import ast
import io
import pathlib
import re
import tokenize

FORBIDDEN_TRACKED_RE = re.compile(
    r"(^|/)\.DS_Store$"
    r"|(^|/)\.env($|\.)"
    r"|(^|/)\.antigravitycli/"
    r"|(^|/)\.remember/"
    r"|^target/"
    r"|(^|/)node_modules/"
    r"|(^|/)__pycache__/"
    r"|\.py[cod]$"
    r"|\.(pem|key)$"
)
ENV_EXAMPLE_RE = re.compile(r"(^|/)\.env\.example$")

GOOGLE_API_KEY_PATTERN = r"AIza[0-9A-Za-z_-]{35}"

AI_ATTRIBUTION_RE = re.compile(
    r"co-authored-by:.*((claude|gemini|copilot|openai|chatgpt|anthropic|antigravity|cursor)"
    r"|(^|[^A-Za-z0-9])(ai|bot)([^A-Za-z0-9]|$))"
    r"|generated with\s+((claude|gemini|copilot)|ai([^A-Za-z0-9]|$))",
    re.IGNORECASE,
)

NON_AI_AUTOMATION_COAUTHOR_RE = re.compile(
    r"^\s*co-authored-by:\s*(dependabot|renovate|github-actions)\[bot\]\s*<[^<>]+>\s*$",
    re.IGNORECASE,
)

UNSAFE_JS_RE = re.compile(
    r"""(^|[^A-Za-z0-9_$])(exec|execSync)\s*\(|shell\s*:\s*(true|['"])"""
)

UI_S5_SINK_RE = re.compile(
    r"innerHTML|outerHTML|insertAdjacentHTML|document\.write|dangerouslySetInnerHTML"
    r"|localStorage|sessionStorage|document\.cookie|new\s+Function|XMLHttpRequest"
    r"|(^|[^A-Za-z0-9_$])(eval|alert|confirm|prompt)\s*\("
)

UI_FETCH_RE = re.compile(r"(^|[^A-Za-z0-9_$])fetch\s*\(")
UI_ALLOWED_SIDECAR_FETCH_RE = re.compile(r"""fetch\(\s*[`'"]/_api/""")
UI_BUNDLE_EXT_FETCH_RE = re.compile(
    r"""(^|[^A-Za-z0-9_$])fetch\s*\(\s*[`'"]\s*(https?:|//)""",
    re.IGNORECASE,
)

UI_EXTERNAL_TAG_RE = re.compile(
    r"<script[^>]*\ssrc\s*=|<link[^>]*\shref\s*=|<img[^>]*\ssrc\s*=|<iframe|@import",
    re.IGNORECASE,
)

_RUST_TOKEN_RE = re.compile(
    r'[bc]?r(#*)"[\s\S]*?"\1'
    r"|b?'(?:\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f_]+\}|.)|[^'\\])'"
    r'|[bc]?"(?:\\[\s\S]|[^"\\])*"'
    r"|//[^\n]*"
    r"|/\*[\s\S]*?\*/"
)

_CFG_TEST_ATTR_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")


def _is_ai_attribution_line(line: str) -> bool:
    if NON_AI_AUTOMATION_COAUTHOR_RE.match(line):
        return False
    return bool(AI_ATTRIBUTION_RE.search(line))


def _snippet(line: str, match: re.Match[str], radius: int = 80) -> str:
    start = max(0, match.start() - radius)
    end = min(len(line), match.end() + radius)
    text = line[start:end].strip()
    if start > 0:
        text = "..." + text
    if end < len(line):
        text = text + "..."
    return text


def _scan_file_regex(
    root: pathlib.Path, path: pathlib.Path, pattern: re.Pattern[str]
) -> list[str]:
    hits: list[str] = []
    rel = path.relative_to(root).as_posix()
    text = path.read_text(encoding="utf-8", errors="replace")
    for idx, line in enumerate(text.splitlines(), start=1):
        m = pattern.search(line)
        if m:
            hits.append(f"{rel}:{idx}: {_snippet(line, m)}")
    return hits


def _scan_dir_regex(
    root: pathlib.Path, directory: pathlib.Path, pattern: re.Pattern[str]
) -> list[str]:
    hits: list[str] = []
    for path in sorted(directory.rglob("*")):
        if not path.is_file():
            continue
        hits.extend(_scan_file_regex(root, path, pattern))
    return hits


def _strip_rust_comments(text: str) -> str:
    def _repl(match: re.Match[str]) -> str:
        tok = match.group(0)
        if tok.startswith("//"):
            return ""
        if tok.startswith("/*"):
            return "\n" * tok.count("\n")
        return tok

    return _RUST_TOKEN_RE.sub(_repl, text)


def _mask_rust_strings_and_comments(text: str) -> str:
    """Replace comments and string/char literals with spaces while preserving offsets and newlines."""
    return _RUST_TOKEN_RE.sub(
        lambda m: "".join("\n" if ch == "\n" else " " for ch in m.group(0)),
        text,
    )


def _extract_cfg_test_spans(raw_text: str) -> list[tuple[int, str]]:
    """Extract (start_offset, raw_slice) spans for braced items/blocks gated by #[cfg(test)].

    Ignores #[cfg(test)] inside comments/strings, skips ;-terminated declarations
    (e.g. #[cfg(test)] mod tests;) and non-braced fields/enum variants/match arms
    terminated by ',' or ';', and returns balanced { ... } spans (including any
    trailing else / else if blocks).
    """
    masked = _mask_rust_strings_and_comments(raw_text)
    spans: list[tuple[int, str]] = []
    n = len(masked)
    pos = 0

    while pos < n:
        match = _CFG_TEST_ATTR_RE.search(masked, pos)
        if match is None:
            break

        attr_start = match.start()
        i = match.end()
        paren_depth = 0
        bracket_depth = 0
        span_end: int | None = None

        while i < n:
            ch = masked[i]
            if ch == "(":
                paren_depth += 1
                i += 1
            elif ch == ")":
                paren_depth = max(0, paren_depth - 1)
                i += 1
            elif ch == "[":
                bracket_depth += 1
                i += 1
            elif ch == "]":
                bracket_depth = max(0, bracket_depth - 1)
                i += 1
            elif paren_depth == 0 and bracket_depth == 0:
                if ch in (";", ",", "}"):
                    pos = i + 1
                    span_end = None
                    break
                if ch == "{":
                    brace_depth = 1
                    j = i + 1
                    while j < n and brace_depth > 0:
                        if masked[j] == "{":
                            brace_depth += 1
                        elif masked[j] == "}":
                            brace_depth -= 1
                        j += 1
                    span_end = j
                    k = j
                    while k < n and masked[k].isspace():
                        k += 1
                    if masked.startswith("else", k) and (
                        k + 4 >= n or not (masked[k + 4].isalnum() or masked[k + 4] == "_")
                    ):
                        i = k + 4
                        continue
                    break
                i += 1
            else:
                i += 1

        if span_end is not None:
            spans.append((attr_start, raw_text[attr_start:span_end]))
            pos = span_end
        elif i >= n:
            break

    return spans


def _strip_py_comments(text: str) -> str:
    lines = text.splitlines(keepends=True)
    try:
        tokens = list(tokenize.generate_tokens(io.StringIO(text).readline))
    except tokenize.TokenError:
        return text
    comment_tokens = [tok for tok in tokens if tok.type == tokenize.COMMENT]
    for tok in reversed(comment_tokens):
        row = tok.start[0] - 1
        lines[row] = lines[row][: tok.start[1]] + lines[row][tok.end[1] :]
    return "".join(lines)


def _extract_repo_root_segments(node: ast.AST) -> list[str] | None:
    if isinstance(node, ast.Name) and node.id == "repo_root":
        return []
    if isinstance(node, ast.Attribute) and node.attr == "repo_root":
        return []
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
        base = _extract_repo_root_segments(node.left)
        if base is not None:
            if isinstance(node.right, ast.Constant) and isinstance(node.right.value, str):
                return base + [p for p in node.right.value.split("/") if p]
            return base
    if isinstance(node, ast.Call):
        if isinstance(node.func, ast.Attribute) and node.func.attr == "joinpath":
            base = _extract_repo_root_segments(node.func.value)
            if base is not None:
                segs = list(base)
                for arg in node.args:
                    if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                        segs.extend(p for p in arg.value.split("/") if p)
                return segs
        if (
            (isinstance(node.func, ast.Attribute) and node.func.attr == "join")
            or (isinstance(node.func, ast.Name) and node.func.id == "Path")
        ) and node.args:
            base = _extract_repo_root_segments(node.args[0])
            if base is not None:
                segs = list(base)
                for arg in node.args[1:]:
                    if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                        segs.extend(p for p in arg.value.split("/") if p)
                return segs
    return None


def _run_static_hermeticity_guards(root: pathlib.Path) -> list[str]:
    errors: list[str] = []

    # Guard 1: Zero direct 24141 binds or live port literals in crates/ tests or e2e/.
    rust_port_patterns = (
        re.compile(r"\bbind\s*\([^;{}]{0,200}24141\b"),
        re.compile(r"(?<![:\w])(?:listen_)?port\s*=\s*24141\b"),
        re.compile(r"\b(?:NonZeroU16::new|ProxyPort::new)\s*\(\s*24141\s*\)"),
    )
    crates_dir = root / "crates"
    for rs_file in sorted(crates_dir.rglob("*.rs")):
        rel = rs_file.relative_to(root)
        raw_text = rs_file.read_text(encoding="utf-8")
        is_test_file = "tests" in rel.parts or rs_file.name == "tests.rs"
        if is_test_file:
            spans = [(0, _strip_rust_comments(raw_text))]
        else:
            raw_spans = _extract_cfg_test_spans(raw_text)
            if not raw_spans:
                continue
            spans = [(offset, _strip_rust_comments(span_raw)) for offset, span_raw in raw_spans]
        for test_offset, test_text in spans:
            for pat in rust_port_patterns:
                for match in pat.finditer(test_text):
                    line_no = (
                        raw_text.count("\n", 0, test_offset)
                        + test_text.count("\n", 0, match.start())
                        + 1
                    )
                    errors.append(
                        f"Guard 1 ({rel.as_posix()}:{line_no}): "
                        "direct 24141 bind/port literal in Rust test"
                    )

    py_port_patterns = (
        re.compile(r"\bbind\s*\([^;\n]{0,200}24141\b"),
        re.compile(r"\b(?:listen_)?port\s*=\s*24141\b"),
        re.compile(r"""["'][^"']*:24141\b"""),
    )
    e2e_dir = root / "e2e"
    if e2e_dir.is_dir():
        for py_file in sorted(e2e_dir.rglob("*.py")):
            if "__pycache__" in py_file.parts:
                continue
            rel = py_file.relative_to(root).as_posix()
            cleaned = _strip_py_comments(py_file.read_text(encoding="utf-8"))
            for pat in py_port_patterns:
                for match in pat.finditer(cleaned):
                    line_no = cleaned.count("\n", 0, match.start()) + 1
                    errors.append(
                        f"Guard 1 ({rel}:{line_no}): direct 24141 bind/port literal in e2e"
                    )

    # Guard 2 & Guard 3: e2e opaque-box hygiene & explicit non-None env= on run_cli().
    forbidden_repo_substr = re.compile(
        r"(?:^|/)(?:crates|docs|\.agents|ui/src)(?:/|$)|(?:^|/)(?:README\.md|AGENTS\.md)$"
    )
    forbidden_repo_segments = frozenset({"crates", "docs", ".agents", "README.md", "AGENTS.md"})
    forbidden_gate_refs = ("agent_check.sh", "scripts/check.py")

    if e2e_dir.is_dir():
        for py_file in sorted(e2e_dir.rglob("*.py")):
            if "__pycache__" in py_file.parts:
                continue
            rel = py_file.relative_to(root).as_posix()
            src = py_file.read_text(encoding="utf-8")
            tree = ast.parse(src, filename=rel)
            cleaned = _strip_py_comments(src)
            for gate_ref in forbidden_gate_refs:
                if gate_ref in cleaned:
                    errors.append(f"Guard 2 ({rel}): forbidden {gate_ref} reference in e2e")
            for node in ast.walk(tree):
                if isinstance(node, ast.Constant) and isinstance(node.value, str):
                    for gate_ref in forbidden_gate_refs:
                        if gate_ref in node.value:
                            errors.append(
                                f"Guard 2 ({rel}:{node.lineno}): forbidden {gate_ref} string in e2e"
                            )

            if not py_file.name.startswith("test_"):
                continue

            for node in ast.walk(tree):
                if isinstance(node, ast.Constant) and isinstance(node.value, str):
                    if forbidden_repo_substr.search(node.value):
                        errors.append(
                            f"Guard 2 ({rel}:{node.lineno}): white-box repo path string {node.value!r}"
                        )
                segs = _extract_repo_root_segments(node)
                if segs:
                    if segs[0] in forbidden_repo_segments or segs[:2] == ["ui", "src"]:
                        errors.append(
                            f"Guard 2 ({rel}:{getattr(node, 'lineno', 0)}): "
                            f"white-box repo_root read {'/'.join(segs)!r}"
                        )
                if isinstance(node, ast.Call):
                    is_run_cli = (
                        (isinstance(node.func, ast.Name) and node.func.id == "run_cli")
                        or (isinstance(node.func, ast.Attribute) and node.func.attr == "run_cli")
                    )
                    if is_run_cli:
                        env_kw = next((kw for kw in node.keywords if kw.arg == "env"), None)
                        if env_kw is None:
                            errors.append(
                                f"Guard 3 ({rel}:{node.lineno}): run_cli() missing explicit env= keyword"
                            )
                        elif isinstance(env_kw.value, ast.Constant) and env_kw.value.value is None:
                            errors.append(
                                f"Guard 3 ({rel}:{node.lineno}): run_cli() passed env=None"
                            )

    # Guard 4 (S4): reqwest must keep default-features = false and enable zero compression features
    # (gzip, brotli, deflate, zstd) across root Cargo.toml and all crates/*/Cargo.toml.
    forbidden_reqwest_features = frozenset({"gzip", "brotli", "deflate", "zstd"})
    cargo_manifests = [root / "Cargo.toml", *sorted(crates_dir.glob("*/Cargo.toml"))]
    saw_workspace_reqwest = False
    for manifest in cargo_manifests:
        if not manifest.is_file():
            continue
        rel = manifest.relative_to(root).as_posix()
        text = manifest.read_text(encoding="utf-8")
        try:
            import tomllib  # type: ignore[import-not-found]

            data = tomllib.loads(text)
        except ImportError:
            # Minimal fallback for Python <3.11 without tomllib.
            for line_no, line in enumerate(text.splitlines(), start=1):
                stripped = line.split("#", 1)[0]
                if not re.match(r"^\s*reqwest\s*=", stripped):
                    continue
                if manifest == root / "Cargo.toml":
                    saw_workspace_reqwest = True
                for feat in sorted(forbidden_reqwest_features):
                    if re.search(rf"""["']{feat}["']""", stripped, re.IGNORECASE):
                        errors.append(
                            f"Guard 4 ({rel}:{line_no}): forbidden reqwest compression feature {feat!r}"
                        )
                if "workspace" not in stripped and not re.search(
                    r"default[-_]features\s*=\s*false\b", stripped
                ):
                    errors.append(
                        f"Guard 4 ({rel}:{line_no}): reqwest must set default-features = false"
                    )
            continue
        except Exception as exc:
            errors.append(f"Guard 4 ({rel}): failed to parse TOML: {exc}")
            continue

        dep_tables: list[tuple[str, object]] = []
        ws_node = data.get("workspace")
        if isinstance(ws_node, dict) and isinstance(ws_node.get("dependencies"), dict):
            dep_tables.append(("workspace.dependencies", ws_node["dependencies"]))
        for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
            if isinstance(data.get(sec), dict):
                dep_tables.append((sec, data[sec]))
        target_node = data.get("target")
        if isinstance(target_node, dict):
            for tgt_name, tgt_val in target_node.items():
                if not isinstance(tgt_val, dict):
                    continue
                for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
                    if isinstance(tgt_val.get(sec), dict):
                        dep_tables.append((f"target.{tgt_name}.{sec}", tgt_val[sec]))

        for sec_name, deps in dep_tables:
            assert isinstance(deps, dict)
            for dep_key, spec in deps.items():
                is_reqwest = dep_key == "reqwest" or (
                    isinstance(spec, dict) and spec.get("package") == "reqwest"
                )
                if not is_reqwest:
                    continue
                if manifest == root / "Cargo.toml" and sec_name == "workspace.dependencies":
                    saw_workspace_reqwest = True
                if isinstance(spec, str):
                    errors.append(
                        f"Guard 4 ({rel} [{sec_name}].{dep_key}): "
                        "reqwest must use table syntax with default-features = false"
                    )
                    continue
                if not isinstance(spec, dict):
                    errors.append(
                        f"Guard 4 ({rel} [{sec_name}].{dep_key}): unsupported reqwest dependency entry"
                    )
                    continue

                features = spec.get("features") or []
                if isinstance(features, list):
                    for feat in features:
                        if isinstance(feat, str) and feat.strip().lower() in forbidden_reqwest_features:
                            errors.append(
                                f"Guard 4 ({rel} [{sec_name}].{dep_key}): "
                                f"forbidden reqwest compression feature {feat!r} (S4)"
                            )

                df = spec.get("default-features", spec.get("default_features"))
                if spec.get("workspace") is True:
                    if df is True:
                        errors.append(
                            f"Guard 4 ({rel} [{sec_name}].{dep_key}): "
                            "reqwest workspace dependency must not set default-features = true (S4)"
                        )
                elif df is not False:
                    errors.append(
                        f"Guard 4 ({rel} [{sec_name}].{dep_key}): "
                        "reqwest must explicitly set default-features = false (S4)"
                    )

    if not saw_workspace_reqwest:
        errors.append(
            "Guard 4 (Cargo.toml): expected reqwest in [workspace.dependencies] with default-features = false"
        )

    # Guard 5 (S3): Zero danger_accept_invalid_certs anywhere in crates/**/*.rs (comment-stripped).
    danger_certs_re = re.compile(r"\bdanger_accept_invalid_certs\b")
    for rs_file in sorted(crates_dir.rglob("*.rs")):
        rel = rs_file.relative_to(root).as_posix()
        cleaned = _strip_rust_comments(rs_file.read_text(encoding="utf-8"))
        for match in danger_certs_re.finditer(cleaned):
            line_no = cleaned.count("\n", 0, match.start()) + 1
            errors.append(
                f"Guard 5 ({rel}:{line_no}): forbidden danger_accept_invalid_certs in Rust workspace (S3)"
            )

    return errors

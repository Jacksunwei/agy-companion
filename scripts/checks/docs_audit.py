"""Governance, .agents/ budget, Markdown link, docs/ lifecycle, and LOC audit checks."""

from __future__ import annotations

import datetime
import pathlib
import re

from .hermeticity import _extract_cfg_test_spans

ENFORCE_AGENTS_BUDGETS = True
ENFORCE_DOCS_LIFECYCLE = True

AGENTS_ALWAYS_ON_ADVISORY_BYTES = 14_000
AGENTS_ALWAYS_ON_MAX_BYTES = 16_384
SKILL_DESC_ADVISORY_BYTES = 300
SKILL_DESC_MAX_BYTES = 450
SKILL_DESC_TOTAL_ADVISORY_BYTES = 1_700
SKILL_DESC_TOTAL_MAX_BYTES = 2_200
SKILL_FILE_MAX_BYTES = 16_384

_INLINE_CODE_RE = re.compile(r"(`+)(?:(?!\1).)*?\1")
_ISO_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_VALID_RULE_TRIGGERS = frozenset({"always_on", "model_decision", "manual", "glob"})
_README_MD_LINK_RE = re.compile(r"""!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+["'][^"']*["'])?\s*\)""")


def _unescape_yaml_double_quoted(raw: str) -> str:
    out: list[str] = []
    i = 0
    while i < len(raw):
        ch = raw[i]
        if ch == "\\" and i + 1 < len(raw):
            nxt = raw[i + 1]
            escapes = {"n": "\n", "t": "\t", "r": "\r", "\\": "\\", '"': '"'}
            out.append(escapes.get(nxt, nxt))
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def _parse_yaml_frontmatter(text: str) -> tuple[dict[str, str] | None, str | None]:
    norm = text.replace("\r\n", "\n")
    if not norm.startswith("---\n"):
        return None, "missing leading '---' YAML frontmatter delimiter"
    lines = norm.split("\n")
    end_idx: int | None = None
    for idx in range(1, len(lines)):
        if lines[idx].strip() == "---":
            end_idx = idx
            break
    if end_idx is None:
        return None, "missing closing '---' YAML frontmatter delimiter"

    data: dict[str, str] = {}
    fm_lines = lines[1:end_idx]
    i = 0
    current_key: str | None = None
    while i < len(fm_lines):
        line = fm_lines[i]
        i += 1
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if line[0].isspace():
            if current_key is None:
                return None, f"unexpected indented line in YAML frontmatter: {line!r}"
            data[current_key] = f"{data[current_key]} {stripped}".strip()
            continue

        m = re.match(r"^([A-Za-z0-9_-]+):(?:\s*(.*))?$", line)
        if not m:
            return None, f"invalid YAML frontmatter line: {line!r}"
        key = m.group(1)
        if key in data:
            return None, f"duplicate YAML frontmatter key {key!r}"
        raw_val = (m.group(2) or "").strip()
        current_key = key

        if raw_val in ("|", "|-", ">", ">-"):
            block_lines: list[str] = []
            while i < len(fm_lines):
                nxt = fm_lines[i]
                if not nxt.strip():
                    block_lines.append("")
                    i += 1
                elif nxt[0].isspace():
                    block_lines.append(nxt)
                    i += 1
                else:
                    break
            non_empty_indents = [
                len(bl) - len(bl.lstrip(" \t")) for bl in block_lines if bl.strip()
            ]
            min_indent = min(non_empty_indents) if non_empty_indents else 0
            dedented = [bl[min_indent:] if len(bl) >= min_indent else "" for bl in block_lines]
            while dedented and not dedented[-1].strip():
                dedented.pop()
            if raw_val.startswith(">"):
                paragraphs: list[str] = []
                buf: list[str] = []
                for bl in dedented:
                    if not bl.strip():
                        if buf:
                            paragraphs.append(" ".join(buf))
                            buf = []
                    else:
                        buf.append(bl.strip())
                if buf:
                    paragraphs.append(" ".join(buf))
                data[key] = "\n".join(paragraphs)
            else:
                data[key] = "\n".join(dedented)
            current_key = None
        elif len(raw_val) >= 2 and raw_val[0] == '"' and raw_val[-1] == '"':
            data[key] = _unescape_yaml_double_quoted(raw_val[1:-1])
            current_key = None
        elif len(raw_val) >= 2 and raw_val[0] == "'" and raw_val[-1] == "'":
            data[key] = raw_val[1:-1].replace("''", "'")
            current_key = None
        else:
            data[key] = raw_val

    return data, None


def _collect_agents_budget_stats(root: pathlib.Path) -> dict[str, object]:
    agents_md = root / "AGENTS.md"
    agents_md_bytes = agents_md.stat().st_size if agents_md.is_file() else 0
    always_on_rules: list[tuple[str, int]] = []

    rules_dir = root / ".agents" / "rules"
    if rules_dir.is_dir():
        for rule_path in sorted(rules_dir.glob("*.md")):
            fm, _ = _parse_yaml_frontmatter(rule_path.read_text(encoding="utf-8", errors="replace"))
            if fm is not None and fm.get("trigger", "").strip() == "always_on":
                always_on_rules.append(
                    (rule_path.relative_to(root).as_posix(), rule_path.stat().st_size)
                )

    always_on_bytes = agents_md_bytes + sum(size for _, size in always_on_rules)

    skills: list[tuple[str, int, int]] = []
    skills_dir = root / ".agents" / "skills"
    if skills_dir.is_dir():
        for skill_dir in sorted(p for p in skills_dir.iterdir() if p.is_dir()):
            skill_md = skill_dir / "SKILL.md"
            if not skill_md.is_file():
                continue
            file_bytes = skill_md.stat().st_size
            fm, _ = _parse_yaml_frontmatter(skill_md.read_text(encoding="utf-8", errors="replace"))
            desc = fm.get("description", "").strip() if fm is not None else ""
            desc_bytes = len(desc.encode("utf-8"))
            skills.append((skill_dir.name, desc_bytes, file_bytes))

    return {
        "agents_md_bytes": agents_md_bytes,
        "always_on_rules": always_on_rules,
        "always_on_bytes": always_on_bytes,
        "skills": skills,
        "skills_total_desc_bytes": sum(item[1] for item in skills),
    }


def _validate_agents_layout(
    root: pathlib.Path, *, enforce_budgets: bool = ENFORCE_AGENTS_BUDGETS
) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    advisories: list[str] = []

    agents_dir = root / ".agents"
    if not agents_dir.is_dir():
        return ["missing .agents/ directory"], advisories

    rules_dir = agents_dir / "rules"
    if rules_dir.is_dir():
        for rule_path in sorted(rules_dir.glob("*.md")):
            rel = rule_path.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(
                rule_path.read_text(encoding="utf-8", errors="replace")
            )
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            trigger = fm.get("trigger", "").strip()
            if trigger not in _VALID_RULE_TRIGGERS:
                errors.append(
                    f"{rel}: frontmatter 'trigger' must be one of {sorted(_VALID_RULE_TRIGGERS)}, got {trigger!r}"
                )
            elif trigger == "model_decision" and not fm.get("description", "").strip():
                errors.append(
                    f"{rel}: frontmatter 'description' is required when trigger == 'model_decision'"
                )

    skills_dir = agents_dir / "skills"
    if skills_dir.is_dir():
        for skill_dir in sorted(p for p in skills_dir.iterdir() if p.is_dir()):
            skill_md = skill_dir / "SKILL.md"
            if not skill_md.is_file():
                errors.append(f".agents/skills/{skill_dir.name}: missing SKILL.md")
                continue
            rel = skill_md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(
                skill_md.read_text(encoding="utf-8", errors="replace")
            )
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            name = fm.get("name", "").strip()
            if name != skill_dir.name:
                errors.append(
                    f"{rel}: frontmatter 'name' ({name!r}) must match directory name ({skill_dir.name!r})"
                )
            if not fm.get("description", "").strip():
                errors.append(f"{rel}: frontmatter 'description' must be non-empty")

    stats = _collect_agents_budget_stats(root)
    always_on_bytes = int(stats["always_on_bytes"])  # type: ignore[arg-type]
    if always_on_bytes > AGENTS_ALWAYS_ON_MAX_BYTES:
        msg = (
            f".agents/ always_on prose {always_on_bytes} B exceeds "
            f"{AGENTS_ALWAYS_ON_MAX_BYTES} B hard cap"
        )
        (errors if enforce_budgets else advisories).append(msg)
    elif always_on_bytes > AGENTS_ALWAYS_ON_ADVISORY_BYTES:
        advisories.append(
            f".agents/ always_on prose {always_on_bytes} B exceeds "
            f"{AGENTS_ALWAYS_ON_ADVISORY_BYTES} B advisory target (cap {AGENTS_ALWAYS_ON_MAX_BYTES} B)"
        )

    skills_stats: list[tuple[str, int, int]] = stats["skills"]  # type: ignore[assignment]
    for skill_name, desc_bytes, file_bytes in skills_stats:
        if desc_bytes > SKILL_DESC_MAX_BYTES:
            msg = (
                f".agents/skills/{skill_name}/SKILL.md: description {desc_bytes} B exceeds "
                f"{SKILL_DESC_MAX_BYTES} B cap"
            )
            (errors if enforce_budgets else advisories).append(msg)
        elif desc_bytes > SKILL_DESC_ADVISORY_BYTES:
            advisories.append(
                f".agents/skills/{skill_name}/SKILL.md: description {desc_bytes} B exceeds "
                f"{SKILL_DESC_ADVISORY_BYTES} B advisory target (cap {SKILL_DESC_MAX_BYTES} B)"
            )
        if file_bytes > SKILL_FILE_MAX_BYTES:
            msg = (
                f".agents/skills/{skill_name}/SKILL.md: file size {file_bytes} B exceeds "
                f"{SKILL_FILE_MAX_BYTES} B cap"
            )
            (errors if enforce_budgets else advisories).append(msg)

    total_desc_bytes = int(stats["skills_total_desc_bytes"])  # type: ignore[arg-type]
    if total_desc_bytes > SKILL_DESC_TOTAL_MAX_BYTES:
        msg = (
            f".agents/skills/ total description {total_desc_bytes} B exceeds "
            f"{SKILL_DESC_TOTAL_MAX_BYTES} B cap"
        )
        (errors if enforce_budgets else advisories).append(msg)
    elif total_desc_bytes > SKILL_DESC_TOTAL_ADVISORY_BYTES:
        advisories.append(
            f".agents/skills/ total description {total_desc_bytes} B exceeds "
            f"{SKILL_DESC_TOTAL_ADVISORY_BYTES} B advisory target (cap {SKILL_DESC_TOTAL_MAX_BYTES} B)"
        )

    return errors, advisories


def _iter_markdown_links(text: str) -> list[tuple[int, str]]:
    """Return (1-based line_no, link_target) tuples, skipping fenced code blocks and inline code spans."""
    results: list[tuple[int, str]] = []
    in_fence = False
    fence_char = ""
    fence_len = 0
    for line_no, line in enumerate(text.splitlines(), start=1):
        stripped = line.lstrip()
        if not in_fence:
            fence_open = re.match(r"^(`{3,}|~{3,})", stripped)
            if fence_open:
                in_fence = True
                fence_char = fence_open.group(1)[0]
                fence_len = len(fence_open.group(1))
                continue
        else:
            fence_close = re.match(r"^(`{3,}|~{3,})\s*$", stripped)
            if (
                fence_close
                and fence_close.group(1)[0] == fence_char
                and len(fence_close.group(1)) >= fence_len
            ):
                in_fence = False
            continue

        cleaned = _INLINE_CODE_RE.sub(" ", line)
        for match in _README_MD_LINK_RE.finditer(cleaned):
            results.append((line_no, match.group(1).strip()))
    return results


def _validate_markdown_relative_links(root: pathlib.Path) -> list[str]:
    root_resolved = root.resolve()
    candidates: list[pathlib.Path] = []
    for single in ("AGENTS.md", "CONTRIBUTING.md", "SECURITY.md", "e2e/README.md"):
        p = root / single
        if p.is_file():
            candidates.append(p)
    for base_rel, glob_pat in (
        (".agents", "*.md"),
        ("docs", "*.md"),
        ("crates", "README.md"),
        ("plugin", "*.md"),
    ):
        base_dir = root / base_rel
        if base_dir.is_dir():
            candidates.extend(sorted(p for p in base_dir.rglob(glob_pat) if p.is_file()))

    seen: set[pathlib.Path] = set()
    md_files: list[pathlib.Path] = []
    for p in candidates:
        rp = p.resolve()
        if rp not in seen:
            seen.add(rp)
            md_files.append(p)
    md_files.sort(key=lambda p: p.relative_to(root).as_posix())

    errors: list[str] = []
    for md_path in md_files:
        rel = md_path.relative_to(root).as_posix()
        text = md_path.read_text(encoding="utf-8", errors="replace")
        for line_no, raw_target in _iter_markdown_links(text):
            lower = raw_target.lower()
            if lower.startswith(("http://", "https://", "mailto:", "sidecar://")) or raw_target.startswith("#"):
                continue
            target = raw_target.split("#", 1)[0].split("?", 1)[0]
            if not target:
                continue
            if target.startswith("/"):
                errors.append(
                    f"{rel}:{line_no}: relative Markdown link {raw_target!r} must not start with '/'"
                )
                continue
            resolved = (md_path.parent / target).resolve()
            try:
                resolved.relative_to(root_resolved)
            except ValueError:
                errors.append(
                    f"{rel}:{line_no}: relative Markdown link {raw_target!r} escapes repository root"
                )
                continue
            if not resolved.exists():
                errors.append(
                    f"{rel}:{line_no}: broken relative Markdown link {raw_target!r} "
                    f"(resolved to {resolved.relative_to(root_resolved).as_posix()})"
                )
    return errors


def _is_valid_iso_date(value: str) -> bool:
    if not _ISO_DATE_RE.match(value):
        return False
    try:
        datetime.date.fromisoformat(value)
    except ValueError:
        return False
    return True


def _validate_docs_lifecycle(root: pathlib.Path) -> list[str]:
    errors: list[str] = []
    docs_dir = root / "docs"
    if not docs_dir.is_dir():
        return ["missing docs/ directory"]

    docs_resolved = docs_dir.resolve()
    if (docs_dir / "archive").exists():
        errors.append("docs/archive/ directory is banned (close superseded work into git/GH issues)")

    for todo_file in sorted(docs_dir.rglob("*-todo.md")):
        if todo_file.is_file():
            errors.append(
                f"{todo_file.relative_to(root).as_posix()}: '*-todo.md' docs are banned "
                "(track work items in GitHub Issues)"
            )

    design_dir = docs_dir / "design"
    if design_dir.is_dir():
        for md in sorted(design_dir.glob("*.md")):
            rel = md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            if fm.get("status", "").strip() != "canonical":
                errors.append(
                    f"{rel}: docs/design/*.md frontmatter 'status' must be 'canonical', "
                    f"got {fm.get('status', '')!r}"
                )
            lv = fm.get("last_verified", "").strip()
            if not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: docs/design/*.md frontmatter 'last_verified' must be YYYY-MM-DD, got {lv!r}"
                )

    proposals_dir = docs_dir / "proposals"
    if proposals_dir.is_dir():
        for md in sorted(proposals_dir.glob("*.md")):
            rel = md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            status = fm.get("status", "").strip()
            if status not in ("proposed", "deferred"):
                errors.append(
                    f"{rel}: docs/proposals/*.md frontmatter 'status' must be 'proposed' or 'deferred', "
                    f"got {status!r}"
                )
            lv = fm.get("last_verified", "").strip()
            if status == "deferred" and not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: deferred proposal frontmatter 'last_verified' must be YYYY-MM-DD, got {lv!r}"
                )
            elif lv and not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: proposal frontmatter 'last_verified' must be YYYY-MM-DD when present, got {lv!r}"
                )

    decisions_dir = docs_dir / "decisions"
    if decisions_dir.is_dir():
        for md in sorted(decisions_dir.glob("*.md")):
            rel = md.relative_to(root).as_posix()
            fm, err = _parse_yaml_frontmatter(md.read_text(encoding="utf-8", errors="replace"))
            if fm is None:
                errors.append(f"{rel}: {err}")
                continue
            status = fm.get("status", "").strip()
            if status not in ("accepted", "superseded"):
                errors.append(
                    f"{rel}: docs/decisions/*.md frontmatter 'status' must be 'accepted' or 'superseded', "
                    f"got {status!r}"
                )
            lv = fm.get("last_verified", "").strip()
            if not _is_valid_iso_date(lv):
                errors.append(
                    f"{rel}: docs/decisions/*.md frontmatter 'last_verified' must be YYYY-MM-DD, got {lv!r}"
                )

    docs_readme = docs_dir / "README.md"
    if not docs_readme.is_file():
        errors.append("missing docs/README.md")
    else:
        linked_docs: set[str] = set()
        readme_text = docs_readme.read_text(encoding="utf-8", errors="replace")
        for line_no, raw_target in _iter_markdown_links(readme_text):
            lower = raw_target.lower()
            if lower.startswith(("http://", "https://", "mailto:", "sidecar://")) or raw_target.startswith("#"):
                continue
            target = raw_target.split("#", 1)[0].split("?", 1)[0]
            if not target:
                continue
            if target.startswith("/"):
                errors.append(f"docs/README.md:{line_no}: relative link {raw_target!r} must not start with '/'")
                continue
            resolved = (docs_dir / target).resolve()
            try:
                rel_under_docs = resolved.relative_to(docs_resolved).as_posix()
            except ValueError:
                continue
            linked_docs.add(rel_under_docs)
            if not resolved.exists():
                errors.append(f"docs/README.md:{line_no}: broken link to docs/{rel_under_docs}")

        for subdir in ("design", "proposals", "decisions", "assets"):
            sub_path = docs_dir / subdir
            if not sub_path.is_dir():
                continue
            for item in sorted(sub_path.rglob("*")):
                if not item.is_file():
                    continue
                rel_under_docs = item.relative_to(docs_dir).as_posix()
                if rel_under_docs not in linked_docs:
                    errors.append(f"docs/README.md: missing link to docs/{rel_under_docs}")

    return errors


def _audit_readme_table_cells(root: pathlib.Path, max_chars: int = 120) -> list[str]:
    findings: list[str] = []
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return findings
    for readme in sorted(crates_dir.glob("*/README.md")):
        rel = readme.relative_to(root).as_posix()
        for line_no, line in enumerate(readme.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
            stripped = line.strip()
            if not stripped.startswith("|"):
                continue
            raw_cells = stripped.strip("|").split("|")
            if all(re.fullmatch(r":?-{3,}:?", c.strip()) or not c.strip() for c in raw_cells):
                continue
            for col_idx, cell in enumerate(raw_cells, start=1):
                cell_text = cell.strip()
                if len(cell_text) > max_chars:
                    findings.append(f"{rel}:{line_no} col {col_idx}: {len(cell_text)} chars (> {max_chars})")
    return findings


def _collect_loc_leaderboard(root: pathlib.Path) -> list[tuple[str, str, int, int]]:
    rows: list[tuple[str, str, int, int]] = []

    crates_dir = root / "crates"
    if crates_dir.is_dir():
        for rs_file in sorted(crates_dir.rglob("*.rs")):
            rel = rs_file.relative_to(root)
            text = rs_file.read_text(encoding="utf-8", errors="replace")
            total_loc = len(text.splitlines())
            is_test_file = "tests" in rel.parts or rs_file.name == "tests.rs"
            if is_test_file:
                prod_loc, test_loc = 0, total_loc
            else:
                spans = _extract_cfg_test_spans(text)
                test_loc = min(total_loc, sum(span.count("\n") + 1 for _, span in spans))
                prod_loc = total_loc - test_loc
            rows.append(("rust", rel.as_posix(), prod_loc, test_loc))

    for ui_dir_rel, is_test in (("ui/src", False), ("ui/tests", True)):
        ui_dir = root / ui_dir_rel
        if ui_dir.is_dir():
            for ts_file in sorted(ui_dir.rglob("*.ts")):
                rel = ts_file.relative_to(root).as_posix()
                loc = len(ts_file.read_text(encoding="utf-8", errors="replace").splitlines())
                rows.append(("ts", rel, 0 if is_test else loc, loc if is_test else 0))

    for py_dir_rel in ("scripts", "e2e"):
        py_dir = root / py_dir_rel
        if py_dir.is_dir():
            for py_file in sorted(py_dir.glob("*.py")):
                rel = py_file.relative_to(root).as_posix()
                loc = len(py_file.read_text(encoding="utf-8", errors="replace").splitlines())
                is_test = py_file.name.startswith("test_")
                rows.append(("py", rel, 0 if is_test else loc, loc if is_test else 0))

    return rows

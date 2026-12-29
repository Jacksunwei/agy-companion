#!/usr/bin/env python3
"""npm release staging, publishing, and availability-gate helpers for agy-companion.

Subcommands:
  check-npm-version  Verify bundled npm meets minimum version (OIDC >= 11.5.1).
  stage-platform     Generate platform manifests and stage a single target binary.
  stage-meta         Stage the agy-companion meta-package for npm publish.
  publish-platform   Publish one @agy-companion/<target> package and wait until fetchable.
  publish-meta       Verify platforms, publish agy-companion to latest, verify tarball.
"""

from __future__ import annotations

import argparse
import contextlib
from dataclasses import dataclass
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Callable, Iterator, Mapping, Optional, TextIO, Union
import urllib.error
import urllib.parse
import urllib.request

sys.dont_write_bytecode = True

SCRIPTS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent

SUPPORTED_TARGETS: tuple[str, ...] = (
    "darwin-arm64",
    "darwin-x64",
    "linux-x64",
    "linux-arm64",
    "win32-x64",
)
META_PACKAGE = "agy-companion"
DEFAULT_REGISTRY = "https://registry.npmjs.org/"
DEFAULT_MIN_NPM_VERSION = "11.5.1"
MIN_POLL_INTERVAL_SECS = 60
DEFAULT_POLL_INTERVAL_SECS = 60
DEFAULT_WAIT_SECS = 1200
TARBALL_HEAD_TIMEOUT_SECS = 10.0
TARBALL_HEAD_RETRY_SLEEP_SECS = 3

SEMVER_RE = re.compile(
    r"\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?\Z",
    re.ASCII,
)
NUMERIC_ID_RE = re.compile(r"\A(?:0|[1-9][0-9]*)\Z", re.ASCII)
LEADING_ZERO_DIGITS_RE = re.compile(r"\A0[0-9]+\Z", re.ASCII)

PUBLISHED_RE = re.compile(
    r"cannot publish over the previously published|previously published version|\bEPUBLISHCONFLICT\b",
    re.IGNORECASE,
)
STAGED_PHRASE_RE = re.compile(
    r"previously staged|already been staged|already being staged|already staged",
    re.IGNORECASE,
)
E409_RE = re.compile(r"^npm (?:error|err!) code E409\b", re.MULTILINE | re.IGNORECASE)
E403_RE = re.compile(r"^npm (?:error|err!) code E403\b", re.MULTILINE | re.IGNORECASE)


class NpmPublishError(RuntimeError):
    """Fail-closed error raised by npm release helpers."""


@dataclass(frozen=True)
class CmdResult:
    returncode: int
    stdout: str
    stderr: str


@dataclass(frozen=True)
class ParsedSemVer:
    major: int
    minor: int
    patch: int
    prerelease: tuple[Union[int, str], ...]
    build: Optional[str] = None

    @property
    def is_prerelease(self) -> bool:
        return len(self.prerelease) > 0


RunCmdFn = Callable[[list[str], dict[str, str]], CmdResult]
HttpHeadFn = Callable[[str, float], int]
ClockFn = Callable[[], float]
SleepFn = Callable[[float], None]


def _default_run_cmd(argv: list[str], env: dict[str, str]) -> CmdResult:
    proc = subprocess.run(
        argv,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    return CmdResult(proc.returncode, proc.stdout, proc.stderr)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # type: ignore[override]
        return None


_HEAD_OPENER = urllib.request.build_opener(_NoRedirect())


def _default_http_head(url: str, timeout: float) -> int:
    parsed = urllib.parse.urlparse(url)
    host = (parsed.hostname or "").lower()
    if parsed.scheme != "https" and not (
        parsed.scheme == "http" and host in ("127.0.0.1", "localhost")
    ):
        raise NpmPublishError(f"Refusing non-HTTPS tarball probe URL: {url!r}")
    req = urllib.request.Request(url, method="HEAD")
    try:
        with _HEAD_OPENER.open(req, timeout=timeout) as resp:
            return int(resp.status)
    except urllib.error.HTTPError as exc:
        return int(exc.code)
    except urllib.error.URLError:
        return 0


def parse_semver(version: str) -> ParsedSemVer:
    """Parse a full SemVer 2.0.0 string, failing closed on invalid input."""
    if not isinstance(version, str):
        raise ValueError(f"Invalid SemVer version {version!r}")
    match = SEMVER_RE.fullmatch(version)
    if not match:
        raise ValueError(f"Invalid SemVer version {version!r}")

    pre_raw = match.group(4)
    pre_parts: list[Union[int, str]] = []
    if pre_raw is not None:
        for ident in pre_raw.split("."):
            if LEADING_ZERO_DIGITS_RE.fullmatch(ident):
                raise ValueError(f"Invalid SemVer prerelease identifier {ident!r} in {version!r}")
            if NUMERIC_ID_RE.fullmatch(ident):
                pre_parts.append(int(ident))
            else:
                pre_parts.append(ident)

    return ParsedSemVer(
        major=int(match.group(1)),
        minor=int(match.group(2)),
        patch=int(match.group(3)),
        prerelease=tuple(pre_parts),
        build=match.group(5),
    )


def compare_semver(a: str, b: str) -> int:
    """Compare two SemVer 2.0.0 strings: returns -1, 0, or 1."""
    pa = parse_semver(a)
    pb = parse_semver(b)

    core_a = (pa.major, pa.minor, pa.patch)
    core_b = (pb.major, pb.minor, pb.patch)
    if core_a < core_b:
        return -1
    if core_a > core_b:
        return 1

    # Normal release has higher precedence than prerelease.
    if not pa.prerelease and not pb.prerelease:
        return 0
    if not pa.prerelease and pb.prerelease:
        return 1
    if pa.prerelease and not pb.prerelease:
        return -1

    for ida, idb in zip(pa.prerelease, pb.prerelease):
        if ida == idb:
            continue
        is_int_a = isinstance(ida, int)
        is_int_b = isinstance(idb, int)
        if is_int_a and is_int_b:
            return -1 if ida < idb else 1  # type: ignore[operator]
        if is_int_a and not is_int_b:
            return -1  # numeric identifiers always have lower precedence
        if not is_int_a and is_int_b:
            return 1
        return -1 if str(ida) < str(idb) else 1

    if len(pa.prerelease) < len(pb.prerelease):
        return -1
    if len(pa.prerelease) > len(pb.prerelease):
        return 1
    return 0


def semver_gt(a: str, b: str) -> bool:
    """Return True when SemVer string `a` is strictly newer than `b`."""
    return compare_semver(a, b) > 0


def normalize_registry(registry: Optional[str]) -> str:
    raw = (registry or "").strip() or DEFAULT_REGISTRY
    if any(ch in raw for ch in ("\x00", "\r", "\n")) or any(ch.isspace() for ch in raw):
        raise NpmPublishError(f"Invalid npm registry URL: {raw!r}")
    parsed = urllib.parse.urlparse(raw)
    host = (parsed.hostname or "").lower()
    if parsed.scheme != "https" and not (
        parsed.scheme == "http" and host in ("127.0.0.1", "localhost")
    ):
        raise NpmPublishError(f"Unsupported npm registry URL scheme: {raw!r}")
    if not parsed.netloc:
        raise NpmPublishError(f"Missing host in npm registry URL: {raw!r}")
    return raw if raw.endswith("/") else f"{raw}/"


def classify_publish_failure(output: str) -> str:
    """Classify npm publish failure text into published | staged | forbidden | fatal."""
    if PUBLISHED_RE.search(output):
        return "published"
    if STAGED_PHRASE_RE.search(output):
        return "staged"
    if E409_RE.search(output):
        return "staged"
    if E403_RE.search(output):
        return "forbidden"
    return "fatal"


@contextlib.contextmanager
def npm_auth_env(
    base_env: Optional[Mapping[str, str]] = None,
    *,
    registry: str = DEFAULT_REGISTRY,
) -> Iterator[dict[str, str]]:
    """Prepare child env for npm publish, writing temp 0600 .npmrc only when NPM_TOKEN is set."""
    norm_registry = normalize_registry(registry)
    child_env = dict(os.environ if base_env is None else base_env)
    child_env.pop("NPM_CONFIG_USERCONFIG", None)
    raw_token = child_env.pop("NPM_TOKEN", None)

    if raw_token is None or raw_token.strip() == "":
        yield child_env
        return

    if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in raw_token):
        raise NpmPublishError("NPM_TOKEN contains invalid whitespace or control characters.")
    token = raw_token

    parsed = urllib.parse.urlparse(norm_registry)
    auth_prefix = f"//{parsed.netloc}/"
    fd, tmp_name = tempfile.mkstemp(prefix="agy-npmrc-", text=True)
    tmp_path = pathlib.Path(tmp_name)
    try:
        os.close(fd)
        os.chmod(tmp_path, 0o600)
        tmp_path.write_text(f"{auth_prefix}:_authToken={token}\n", encoding="utf-8")
        child_env["NPM_CONFIG_USERCONFIG"] = str(tmp_path)
        yield child_env
    finally:
        try:
            tmp_path.unlink()
        except FileNotFoundError:
            pass


def check_npm_version(
    min_version: str = DEFAULT_MIN_NPM_VERSION,
    *,
    run_cmd: RunCmdFn = _default_run_cmd,
    env: Optional[Mapping[str, str]] = None,
    stream: TextIO = sys.stdout,
) -> str:
    """Verify bundled npm meets min_version (default 11.5.1 for OIDC Trusted Publishing)."""
    parse_semver(min_version)
    child_env = dict(os.environ if env is None else env)
    proc = run_cmd(["npm", "--version"], child_env)
    if proc.returncode != 0:
        raise NpmPublishError(
            f"Failed to query npm --version (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    current = proc.stdout.strip()
    try:
        ok = compare_semver(current, min_version) >= 0
    except ValueError as exc:
        raise NpmPublishError(f"Malformed npm --version output {current!r}: {exc}") from exc

    stream.write(f"Detected npm {current} (OIDC-ready: {'true' if ok else 'false'})\n")
    if not ok:
        raise NpmPublishError(
            f"Bundled npm {current} is older than {min_version}; failing closed."
        )
    return current


def _validate_target(target: str) -> str:
    if target not in SUPPORTED_TARGETS:
        raise NpmPublishError(
            f"Unsupported npm target {target!r} (expected one of {', '.join(SUPPORTED_TARGETS)})"
        )
    return target


def stage_platform(
    *,
    target: str,
    bin_dir: pathlib.Path,
    out_dir: pathlib.Path,
    repo_root: pathlib.Path = REPO_ROOT,
    run_cmd: Optional[RunCmdFn] = None,
) -> pathlib.Path:
    """Generate platform manifests and stage a single @agy-companion/<target> package."""
    _validate_target(target)
    exe_name = "agy-companion.exe" if target == "win32-x64" else "agy-companion"

    if not bin_dir.is_dir():
        raise NpmPublishError(f"Binary directory does not exist: {bin_dir}")
    bin_src = bin_dir / exe_name
    if bin_src.is_symlink():
        raise NpmPublishError(f"Refusing symlink binary: {bin_src}")
    if not bin_src.is_file():
        raise NpmPublishError(f"Missing binary for {target}: {bin_src}")
    if bin_src.stat().st_size <= 0:
        raise NpmPublishError(f"Empty binary for {target}: {bin_src}")

    license_src = repo_root / "LICENSE"
    if not license_src.is_file():
        raise NpmPublishError(f"Missing LICENSE file: {license_src}")

    gen_script = repo_root / "packages" / "npm" / "generate-platform-pkgs.mjs"
    if not gen_script.is_file():
        raise NpmPublishError(f"Missing generator script: {gen_script}")

    runner = run_cmd or _default_run_cmd
    gen_proc = runner(
        ["node", str(gen_script), "--out-dir", str(out_dir)],
        dict(os.environ),
    )
    if gen_proc.returncode != 0:
        raise NpmPublishError(
            f"generate-platform-pkgs.mjs failed (exit {gen_proc.returncode}): "
            f"{(gen_proc.stderr or gen_proc.stdout).strip()}"
        )

    pkg_dir = out_dir / target
    if not (pkg_dir / "package.json").is_file():
        raise NpmPublishError(f"Generator did not produce {pkg_dir / 'package.json'}")

    bin_dst_dir = pkg_dir / "bin"
    bin_dst_dir.mkdir(parents=True, exist_ok=True)
    bin_dst = bin_dst_dir / exe_name
    shutil.copyfile(bin_src, bin_dst)
    os.chmod(bin_dst, 0o755)
    shutil.copyfile(license_src, pkg_dir / "LICENSE")
    return pkg_dir


def stage_meta(
    *,
    out_dir: pathlib.Path,
    repo_root: pathlib.Path = REPO_ROOT,
) -> pathlib.Path:
    """Stage agy-companion meta-package with only publishable files."""
    pkg_src_dir = repo_root / "packages" / "npm" / "agy-companion"
    manifest_src = pkg_src_dir / "package.json"
    js_src = pkg_src_dir / "bin" / "agy-companion.js"
    agyc_js_src = pkg_src_dir / "bin" / "agyc.js"
    readme_src = repo_root / "README.md"
    license_src = repo_root / "LICENSE"

    for path in (manifest_src, js_src, agyc_js_src, readme_src, license_src):
        if path.is_symlink():
            raise NpmPublishError(f"Refusing symlink meta input: {path}")
        if not path.is_file():
            raise NpmPublishError(f"Missing meta package file: {path}")

    (out_dir / "bin").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(manifest_src, out_dir / "package.json")
    for src_file, name in ((js_src, "agy-companion.js"), (agyc_js_src, "agyc.js")):
        dst_file = out_dir / "bin" / name
        shutil.copyfile(src_file, dst_file)
        os.chmod(dst_file, 0o755)
    shutil.copyfile(readme_src, out_dir / "README.md")
    shutil.copyfile(license_src, out_dir / "LICENSE")
    return out_dir


def _npm_view(
    spec: str,
    field: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
) -> str:
    proc = run_cmd(
        ["npm", "view", spec, field, f"--registry={registry}", "--prefer-online"],
        env,
    )
    if proc.returncode != 0:
        return ""
    return proc.stdout.strip()


def resolve_version(
    pkg_name: str,
    version: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
) -> str:
    return _npm_view(
        f"{pkg_name}@{version}",
        "version",
        registry=registry,
        run_cmd=run_cmd,
        env=env,
    )


def dist_tag(
    pkg_name: str,
    tag: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
) -> str:
    return _npm_view(
        pkg_name,
        f"dist-tags.{tag}",
        registry=registry,
        run_cmd=run_cmd,
        env=env,
    )


def tarball_ok(
    pkg_name: str,
    version: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
    http_head: HttpHeadFn,
    sleep: SleepFn,
) -> bool:
    url = _npm_view(
        f"{pkg_name}@{version}",
        "dist.tarball",
        registry=registry,
        run_cmd=run_cmd,
        env=env,
    )
    if not url:
        return False
    for attempt in (1, 2):
        try:
            status = http_head(url, TARBALL_HEAD_TIMEOUT_SECS)
        except NpmPublishError:
            raise
        except Exception:
            status = 0
        if 200 <= status < 400:
            return True
        if attempt == 1:
            sleep(TARBALL_HEAD_RETRY_SLEEP_SECS)
    return False


def platform_ready(
    pkg_name: str,
    version: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
    http_head: HttpHeadFn,
    sleep: SleepFn,
) -> bool:
    return resolve_version(
        pkg_name, version, registry=registry, run_cmd=run_cmd, env=env
    ) == version and tarball_ok(
        pkg_name,
        version,
        registry=registry,
        run_cmd=run_cmd,
        env=env,
        http_head=http_head,
        sleep=sleep,
    )


def _parse_poll_config(env: Mapping[str, str]) -> tuple[int, int]:
    raw_interval = env.get("NPM_PLATFORM_POLL_INTERVAL_SECS", str(DEFAULT_POLL_INTERVAL_SECS))
    raw_wait = env.get("NPM_PLATFORM_WAIT_SECS", str(DEFAULT_WAIT_SECS))

    try:
        poll_interval = int(raw_interval)
    except (TypeError, ValueError):
        poll_interval = DEFAULT_POLL_INTERVAL_SECS
    if poll_interval < MIN_POLL_INTERVAL_SECS:
        poll_interval = MIN_POLL_INTERVAL_SECS

    try:
        wait_budget = int(raw_wait)
    except (TypeError, ValueError):
        wait_budget = DEFAULT_WAIT_SECS
    if wait_budget < 0:
        wait_budget = DEFAULT_WAIT_SECS

    return poll_interval, wait_budget


def _publish_pending(
    pkg_name: str,
    pkg_dir: pathlib.Path,
    version: str,
    *,
    extra_args: list[str],
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
    stream: TextIO,
) -> tuple[int, int]:
    """Publish package unless already resolved; returns (exit_code, pending_increment)."""
    if resolve_version(pkg_name, version, registry=registry, run_cmd=run_cmd, env=env) == version:
        stream.write(f"Skipping {pkg_name}@{version} (already published)\n")
        return 0, 0

    tag_label = " ".join(extra_args) if extra_args else "latest"
    stream.write(f"Publishing {pkg_name}@{version} from {pkg_dir} (dist-tag: {tag_label})...\n")
    proc = run_cmd(
        [
            "npm",
            "publish",
            str(pkg_dir),
            f"--registry={registry}",
            "--provenance",
            "--access",
            "public",
            *extra_args,
        ],
        env,
    )
    combined = "\n".join(part for part in (proc.stdout.strip(), proc.stderr.strip()) if part)
    if combined:
        stream.write(f"{combined}\n")
    if proc.returncode == 0:
        return 0, 0

    kind = classify_publish_failure(combined)
    if kind in ("staged", "published"):
        stream.write(
            f"::warning::{pkg_name}@{version} already exists or is staged ({kind}); "
            "recording it as pending and continuing.\n"
        )
        return 0, 1

    stream.write(f"::error::Publishing {pkg_name}@{version} failed with exit code {proc.returncode}.\n")
    return proc.returncode, 0


def _print_table_header(stream: TextIO) -> None:
    stream.write(f"{'PACKAGE':<34} {'VERSION':<14} {'LATEST':<14} STATUS\n")
    stream.write(f"{'-' * 33:<34} {'-' * 13:<14} {'-' * 13:<14} {'-' * 6}\n")


def _print_platform_table(
    pkg_name: str,
    version: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
    http_head: HttpHeadFn,
    sleep: SleepFn,
    stream: TextIO,
) -> None:
    _print_table_header(stream)
    ver = resolve_version(pkg_name, version, registry=registry, run_cmd=run_cmd, env=env)
    latest = dist_tag(pkg_name, "latest", registry=registry, run_cmd=run_cmd, env=env)
    ready = ver == version and tarball_ok(
        pkg_name,
        version,
        registry=registry,
        run_cmd=run_cmd,
        env=env,
        http_head=http_head,
        sleep=sleep,
    )
    status = "PASS" if ready else "FAIL"
    stream.write(
        f"{pkg_name:<34} {(ver or 'none'):<14} {(latest or 'none'):<14} {status}\n"
    )


def _is_newer_semver(candidate: str, version: str) -> bool:
    if not candidate:
        return False
    try:
        return semver_gt(candidate, version)
    except ValueError:
        return False


def _print_meta_table(
    version: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
    http_head: HttpHeadFn,
    sleep: SleepFn,
    stream: TextIO,
) -> None:
    _print_table_header(stream)
    for target in SUPPORTED_TARGETS:
        pkg_name = f"@agy-companion/{target}"
        ver = resolve_version(pkg_name, version, registry=registry, run_cmd=run_cmd, env=env)
        latest = dist_tag(pkg_name, "latest", registry=registry, run_cmd=run_cmd, env=env)
        ready = ver == version and tarball_ok(
            pkg_name,
            version,
            registry=registry,
            run_cmd=run_cmd,
            env=env,
            http_head=http_head,
            sleep=sleep,
        )
        status = "PASS" if ready else "FAIL"
        stream.write(
            f"{pkg_name:<34} {(ver or 'none'):<14} {(latest or 'none'):<14} {status}\n"
        )

    ver = resolve_version(META_PACKAGE, version, registry=registry, run_cmd=run_cmd, env=env)
    latest = dist_tag(META_PACKAGE, "latest", registry=registry, run_cmd=run_cmd, env=env)
    status = "FAIL"
    if ver == version and tarball_ok(
        META_PACKAGE,
        version,
        registry=registry,
        run_cmd=run_cmd,
        env=env,
        http_head=http_head,
        sleep=sleep,
    ):
        if latest == version:
            status = "PASS"
        elif _is_newer_semver(latest, version):
            status = "NEWER"
        else:
            status = "FAIL"
    stream.write(
        f"{META_PACKAGE:<34} {(ver or 'none'):<14} {(latest or 'none'):<14} {status}\n"
    )


def _check_downgrade_guard(
    pkg_names: list[str],
    version: str,
    *,
    registry: str,
    run_cmd: RunCmdFn,
    env: dict[str, str],
    stream: TextIO,
) -> bool:
    for pkg_name in pkg_names:
        current = dist_tag(pkg_name, "latest", registry=registry, run_cmd=run_cmd, env=env)
        if current:
            try:
                is_newer = semver_gt(current, version)
            except ValueError as exc:
                stream.write(
                    f"::error::{pkg_name} latest has invalid SemVer {current!r}: {exc}\n"
                )
                return False
            if is_newer:
                stream.write(
                    f"::error::{pkg_name} latest is {current}, newer than {version}; "
                    "this tag predates the current release, refusing to publish.\n"
                )
                return False
    return True


def publish_platform(
    *,
    target: str,
    pkg_dir: pathlib.Path,
    version: str,
    registry: Optional[str] = None,
    env: Optional[Mapping[str, str]] = None,
    run_cmd: RunCmdFn = _default_run_cmd,
    http_head: HttpHeadFn = _default_http_head,
    clock: ClockFn = time.monotonic,
    sleep: SleepFn = time.sleep,
    stream: TextIO = sys.stdout,
) -> int:
    """Publish a single @agy-companion/<target> package and poll until fetchable."""
    _validate_target(target)
    parse_semver(version)
    if not pkg_dir.is_dir():
        raise NpmPublishError(f"Package directory does not exist: {pkg_dir}")

    base_env = os.environ if env is None else env
    norm_registry = normalize_registry(registry or base_env.get("NPM_REGISTRY"))
    pkg_name = f"@agy-companion/{target}"
    poll_interval, wait_budget = _parse_poll_config(base_env)

    with npm_auth_env(base_env, registry=norm_registry) as child_env:
        if "NPM_CONFIG_USERCONFIG" in child_env:
            stream.write("Authenticating npm publish with NPM_TOKEN + OIDC provenance\n")
        else:
            stream.write("Authenticating npm publish with OIDC Trusted Publishing (no NPM_TOKEN set)\n")

        if not _check_downgrade_guard(
            [pkg_name], version, registry=norm_registry, run_cmd=run_cmd, env=child_env, stream=stream
        ):
            return 1

        rc, _pending = _publish_pending(
            pkg_name,
            pkg_dir,
            version,
            extra_args=[],
            registry=norm_registry,
            run_cmd=run_cmd,
            env=child_env,
            stream=stream,
        )
        if rc != 0:
            return rc

        deadline = clock() + wait_budget
        round_num = 0
        while True:
            round_num += 1
            if platform_ready(
                pkg_name,
                version,
                registry=norm_registry,
                run_cmd=run_cmd,
                env=child_env,
                http_head=http_head,
                sleep=sleep,
            ):
                stream.write(
                    f"Round {round_num}: {pkg_name}@{version} resolves with servable tarball.\n"
                )
                break
            if clock() >= deadline:
                _print_platform_table(
                    pkg_name,
                    version,
                    registry=norm_registry,
                    run_cmd=run_cmd,
                    env=child_env,
                    http_head=http_head,
                    sleep=sleep,
                    stream=stream,
                )
                stream.write(
                    f"::error::{pkg_name}@{version} was not fetchable within {wait_budget}s.\n"
                )
                return 1
            stream.write(
                f"Round {round_num}: {pkg_name}@{version} not yet fetchable; "
                f"retrying in {poll_interval}s.\n"
            )
            sleep(poll_interval)

        _print_platform_table(
            pkg_name,
            version,
            registry=norm_registry,
            run_cmd=run_cmd,
            env=child_env,
            http_head=http_head,
            sleep=sleep,
            stream=stream,
        )
        return 0


def publish_meta(
    *,
    pkg_dir: pathlib.Path,
    version: str,
    registry: Optional[str] = None,
    env: Optional[Mapping[str, str]] = None,
    run_cmd: RunCmdFn = _default_run_cmd,
    http_head: HttpHeadFn = _default_http_head,
    clock: ClockFn = time.monotonic,
    sleep: SleepFn = time.sleep,
    stream: TextIO = sys.stdout,
) -> int:
    """Gate all 5 platforms, publish agy-companion directly to latest, and verify readiness.

    npm OIDC Trusted Publishing authorizes `npm publish` only and rejects `npm dist-tag`
    mutations (`add` / `rm`) with E401 Unauthorized. Because `latest` moves atomically at
    `npm publish` time and cannot be retracted via OIDC, all 5 platform packages must pass
    both the monotonic SemVer guard and the belt-and-braces `platform_ready` gate BEFORE
    publishing `agy-companion` directly to default `latest`.
    """
    parse_semver(version)
    if not pkg_dir.is_dir():
        raise NpmPublishError(f"Package directory does not exist: {pkg_dir}")

    base_env = os.environ if env is None else env
    norm_registry = normalize_registry(registry or base_env.get("NPM_REGISTRY"))
    poll_interval, wait_budget = _parse_poll_config(base_env)
    platform_packages = [f"@agy-companion/{t}" for t in SUPPORTED_TARGETS]
    all_packages = [*platform_packages, META_PACKAGE]

    with npm_auth_env(base_env, registry=norm_registry) as child_env:
        if "NPM_CONFIG_USERCONFIG" in child_env:
            stream.write("Authenticating npm publish with NPM_TOKEN + OIDC provenance\n")
        else:
            stream.write("Authenticating npm publish with OIDC Trusted Publishing (no NPM_TOKEN set)\n")

        # 1. Pre-publish monotonic SemVer guard across all 6 packages.
        if not _check_downgrade_guard(
            all_packages,
            version,
            registry=norm_registry,
            run_cmd=run_cmd,
            env=child_env,
            stream=stream,
        ):
            return 1

        # 2. Belt-and-braces platform-readiness gate before touching `latest`.
        #    Even though `needs: [publish-npm-platform]` enforces job ordering, this catches
        #    a platform tarball that became unavailable or has not reached this runner's CDN POP.
        deadline = clock() + wait_budget
        pending_platforms = list(platform_packages)
        gate_round = 0
        while pending_platforms:
            gate_round += 1
            still_pending: list[str] = []
            for plat_pkg in pending_platforms:
                if not platform_ready(
                    plat_pkg,
                    version,
                    registry=norm_registry,
                    run_cmd=run_cmd,
                    env=child_env,
                    http_head=http_head,
                    sleep=sleep,
                ):
                    still_pending.append(plat_pkg)
            pending_platforms = still_pending
            if not pending_platforms:
                stream.write(
                    f"Platform gate round {gate_round}: all {len(platform_packages)} "
                    f"@agy-companion/*@{version} packages resolve with servable tarballs.\n"
                )
                break
            if clock() >= deadline:
                _print_meta_table(
                    version,
                    registry=norm_registry,
                    run_cmd=run_cmd,
                    env=child_env,
                    http_head=http_head,
                    sleep=sleep,
                    stream=stream,
                )
                stream.write(
                    f"::error::Platform package(s) {', '.join(pending_platforms)}@{version} "
                    f"not fetchable within {wait_budget}s; aborting before publishing {META_PACKAGE}.\n"
                )
                return 1
            stream.write(
                f"Platform gate round {gate_round}: waiting on {', '.join(pending_platforms)}; "
                f"retrying in {poll_interval}s.\n"
            )
            sleep(poll_interval)

        # 3. Publish agy-companion directly to default `latest` (no --tag, no dist-tag writes).
        rc, pending_publishes = _publish_pending(
            META_PACKAGE,
            pkg_dir,
            version,
            extra_args=[],
            registry=norm_registry,
            run_cmd=run_cmd,
            env=child_env,
            stream=stream,
        )
        if rc != 0:
            return rc

        # 4. Poll meta-package until both version resolution and tarball HEAD succeed.
        meta_round = 0
        while not platform_ready(
            META_PACKAGE,
            version,
            registry=norm_registry,
            run_cmd=run_cmd,
            env=child_env,
            http_head=http_head,
            sleep=sleep,
        ):
            meta_round += 1
            if clock() >= deadline:
                _print_meta_table(
                    version,
                    registry=norm_registry,
                    run_cmd=run_cmd,
                    env=child_env,
                    http_head=http_head,
                    sleep=sleep,
                    stream=stream,
                )
                stream.write(
                    f"::error::{META_PACKAGE}@{version} tarball was not servable within "
                    f"{wait_budget}s after publishing to latest.\n"
                )
                return 1
            stream.write(
                f"Meta round {meta_round}: {META_PACKAGE}@{version} not fetchable yet; "
                f"retrying in {poll_interval}s.\n"
            )
            sleep(poll_interval)

        _print_meta_table(
            version,
            registry=norm_registry,
            run_cmd=run_cmd,
            env=child_env,
            http_head=http_head,
            sleep=sleep,
            stream=stream,
        )

        # 5. Assert `latest` points to this version (or a concurrent strictly newer release).
        meta_latest = dist_tag(
            META_PACKAGE, "latest", registry=norm_registry, run_cmd=run_cmd, env=child_env
        )
        if not meta_latest:
            stream.write(
                f"::error::{META_PACKAGE} has no latest dist-tag at all after this run.\n"
            )
            return 1
        if meta_latest == version:
            stream.write(
                f"{META_PACKAGE}@{version} is live on the latest dist-tag "
                f"({pending_publishes} publish(es) were already published or staged when attempted).\n"
            )
            return 0
        if _is_newer_semver(meta_latest, version):
            stream.write(
                f"::warning::{META_PACKAGE} latest is {meta_latest}, not {version} "
                "(a newer release owns it); nothing to fix.\n"
            )
            return 0
        stream.write(
            f"::error::{META_PACKAGE} latest is {meta_latest}, expected {version} after publish.\n"
        )
        return 1


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="npm release staging, publishing, and availability-gate helpers."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_ver = sub.add_parser(
        "check-npm-version",
        help="Verify bundled npm satisfies minimum version for OIDC Trusted Publishing.",
    )
    p_ver.add_argument("--min", dest="min_version", default=DEFAULT_MIN_NPM_VERSION)

    p_sp = sub.add_parser(
        "stage-platform",
        help="Generate platform package manifests and stage one target binary.",
    )
    p_sp.add_argument("--target", choices=SUPPORTED_TARGETS, required=True)
    p_sp.add_argument("--bin-dir", type=pathlib.Path, required=True)
    p_sp.add_argument("--out-dir", type=pathlib.Path, required=True)

    p_sm = sub.add_parser(
        "stage-meta",
        help="Stage the agy-companion meta-package.",
    )
    p_sm.add_argument("--out-dir", type=pathlib.Path, required=True)

    p_pp = sub.add_parser(
        "publish-platform",
        help="Publish one @agy-companion/<target> package and poll until fetchable.",
    )
    p_pp.add_argument("--target", choices=SUPPORTED_TARGETS, required=True)
    p_pp.add_argument("--pkg-dir", type=pathlib.Path, required=True)
    p_pp.add_argument("--version", required=True)
    p_pp.add_argument("--registry", default=None)

    p_pm = sub.add_parser(
        "publish-meta",
        help="Verify platforms, publish agy-companion to latest, and poll tarball readiness.",
    )
    p_pm.add_argument("--pkg-dir", type=pathlib.Path, required=True)
    p_pm.add_argument("--version", required=True)
    p_pm.add_argument("--registry", default=None)

    return parser.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    try:
        if args.command == "check-npm-version":
            check_npm_version(args.min_version)
            return 0
        if args.command == "stage-platform":
            staged = stage_platform(
                target=args.target,
                bin_dir=args.bin_dir,
                out_dir=args.out_dir,
            )
            print(f"Staged @agy-companion/{args.target} -> {staged}")
            return 0
        if args.command == "stage-meta":
            staged = stage_meta(out_dir=args.out_dir)
            print(f"Staged {META_PACKAGE} -> {staged}")
            return 0
        if args.command == "publish-platform":
            return publish_platform(
                target=args.target,
                pkg_dir=args.pkg_dir,
                version=args.version,
                registry=args.registry,
            )
        if args.command == "publish-meta":
            return publish_meta(
                pkg_dir=args.pkg_dir,
                version=args.version,
                registry=args.registry,
            )
        return 1
    except (NpmPublishError, ValueError, OSError) as exc:
        print(f"::error::{exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Cross-platform local dev builder and installer for agy-companion."""

from __future__ import annotations

import json
import os
import pathlib
import shlex
import shutil
import subprocess
import sys
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from typing import TextIO

sys.dont_write_bytecode = True

USAGE_TEXT = """\
Usage: scripts/dev_install.py [OPTIONS]

Build agy-companion locally (UI + Rust binary) and deploy the compiled binary
and embedded plugin bundle via `agy-companion install` (real files, no repo
symlinks) without modifying user Antigravity settings.

Options:
  --no-build            Skip UI and Cargo builds; deploy existing compiled binary
  --skip-ui             Skip npm UI build; still run cargo build unless --no-build
  --release             Build/deploy release binary (cargo build --release -p companion-cli)
  --dry-run             Print planned build and install commands (or delegate uninstall --dry-run)
  --uninstall           Uninstall via `agy-companion uninstall`
  --config <path>       Pass --config <path> to agy-companion install/uninstall
  --plugins-dir <dir>   Override target plugins directory
                        (default: $AGY_PLUGINS_DIR or ~/.gemini/config/plugins)
  --no-launcher-hook    Skip configuring the Dock/Launcher shell hook
  --no-start-proxy      Skip starting or restarting the background local proxy
  --force               Pass --force to `agy-companion install`
  --purge               Pass --purge to `agy-companion uninstall` (with --uninstall)
  --json                Emit machine-readable JSON report from install/uninstall
  -h, --help            Show this help message and exit

Environment:
  AGY_COMPANION_BIN     Override binary used with --no-build or --uninstall (fails if invalid)
  AGY_PLUGINS_DIR       Default plugins directory override (forwarded via --plugins-dir)
  CARGO_TARGET_DIR      Cargo target directory override (default: <repo>/target)
"""


@dataclass
class _Options:
    no_build: bool = False
    skip_ui: bool = False
    release: bool = False
    dry_run: bool = False
    uninstall: bool = False
    no_launcher_hook: bool = False
    no_start_proxy: bool = False
    force: bool = False
    purge: bool = False
    json_out: bool = False
    config_arg: str = ""
    config_set: bool = False
    plugins_dir_arg: str = ""
    plugins_dir_explicit: bool = False
    help_requested: bool = False


class _CliError(Exception):
    def __init__(self, message: str, code: int = 1, *, show_usage: bool = False) -> None:
        super().__init__(message)
        self.message = message
        self.code = code
        self.show_usage = show_usage


def _is_blank(val: str) -> bool:
    return not val.strip()


def _is_junction(path: pathlib.Path) -> bool:
    fn = getattr(os.path, "isjunction", None)
    if fn is None:
        return False
    try:
        return bool(fn(path))
    except OSError:
        return False


def _is_reparse_or_symlink(path: pathlib.Path) -> bool:
    return path.is_symlink() or _is_junction(path)


def _strip_trailing_slashes(val: str, os_name: str) -> str:
    if os_name == "nt":
        while len(val) > 1 and val[-1] in ("/", "\\"):
            if len(val) == 3 and val[1] == ":":
                break
            val = val[:-1]
        return val
    while len(val) > 1 and val.endswith("/"):
        val = val[:-1]
    return val


def _safe_rel_arg(val: str) -> str:
    return f"./{val}" if val.startswith("-") else val


def _format_dry_run_arg(arg: str, os_name: str) -> str:
    if os_name == "nt":
        if arg and not any(ch.isspace() or ch == '"' for ch in arg):
            return arg
        return subprocess.list2cmdline([arg])
    return shlex.quote(arg)


def _format_dry_run_cmd(cmd: Sequence[str], os_name: str) -> str:
    return " ".join(_format_dry_run_arg(part, os_name) for part in cmd)


def _parse_args(argv: Sequence[str]) -> _Options:
    opts = _Options()
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--no-build":
            opts.no_build = True
            i += 1
        elif arg == "--skip-ui":
            opts.skip_ui = True
            i += 1
        elif arg == "--release":
            opts.release = True
            i += 1
        elif arg == "--dry-run":
            opts.dry_run = True
            i += 1
        elif arg == "--uninstall":
            opts.uninstall = True
            i += 1
        elif arg == "--no-launcher-hook":
            opts.no_launcher_hook = True
            i += 1
        elif arg == "--no-start-proxy":
            opts.no_start_proxy = True
            i += 1
        elif arg == "--force":
            opts.force = True
            i += 1
        elif arg == "--purge":
            opts.purge = True
            i += 1
        elif arg == "--json":
            opts.json_out = True
            i += 1
        elif arg == "--config":
            if i + 1 >= len(argv):
                raise _CliError("missing value for --config")
            val = argv[i + 1]
            if _is_blank(val) or val.startswith("-"):
                raise _CliError(f"invalid value for --config: '{val}'")
            opts.config_arg = val
            opts.config_set = True
            i += 2
        elif arg.startswith("--config="):
            val = arg[len("--config=") :]
            if _is_blank(val) or val.startswith("-"):
                raise _CliError(f"invalid value for --config: '{val}'")
            opts.config_arg = val
            opts.config_set = True
            i += 1
        elif arg == "--plugins-dir":
            if i + 1 >= len(argv):
                raise _CliError("missing value for --plugins-dir")
            val = argv[i + 1]
            if _is_blank(val) or val.startswith("-"):
                raise _CliError(f"invalid value for --plugins-dir: '{val}'")
            opts.plugins_dir_arg = val
            opts.plugins_dir_explicit = True
            i += 2
        elif arg.startswith("--plugins-dir="):
            val = arg[len("--plugins-dir=") :]
            if _is_blank(val):
                raise _CliError("missing value for --plugins-dir=")
            opts.plugins_dir_arg = val
            opts.plugins_dir_explicit = True
            i += 1
        elif arg in ("-h", "--help"):
            opts.help_requested = True
            return opts
        else:
            raise _CliError(f"unknown argument: {arg}", show_usage=True)
    return opts


def _is_usable_bin(
    cand: pathlib.Path,
    self_paths: Sequence[pathlib.Path],
    os_name: str,
) -> bool:
    try:
        if not cand.is_file():
            return False
        if os_name != "nt" and not os.access(cand, os.X_OK):
            return False
        cand_resolved = cand.resolve()
        for sp in self_paths:
            if sp.exists() and cand_resolved == sp.resolve():
                return False
        return True
    except OSError:
        return False


def _is_legacy_repo_symlink(link_path: pathlib.Path, plugin_src: pathlib.Path) -> bool:
    if not link_path.is_symlink():
        return False
    try:
        return link_path.resolve(strict=True) == plugin_src.resolve(strict=True)
    except OSError:
        return False


def _has_valid_companion_manifest(plugin_target: pathlib.Path) -> bool:
    manifest = plugin_target / "plugin.json"
    if _is_reparse_or_symlink(manifest) or not manifest.is_file():
        return False
    try:
        text = manifest.read_text(encoding="utf-8")
        data = json.loads(text)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        return False
    return isinstance(data, dict) and data.get("name") == "agy-companion"


def _default_home_dir(env: Mapping[str, str], os_name: str) -> str:
    if os_name == "nt":
        for key in ("USERPROFILE", "HOME"):
            val = env.get(key, "")
            if not _is_blank(val):
                return val
        return ""
    return env.get("HOME", "")


def _resolve_uninstall_bin(
    *,
    override_bin: pathlib.Path | None,
    built_bin: pathlib.Path,
    alt_built_bin: pathlib.Path,
    env: Mapping[str, str],
    os_name: str,
    bin_name: str,
    self_paths: Sequence[pathlib.Path],
    which: Callable[[str], str | None],
) -> pathlib.Path | None:
    if override_bin is not None:
        return override_bin
    for cand in (built_bin, alt_built_bin):
        if _is_usable_bin(cand, self_paths, os_name):
            return cand

    data_bin: pathlib.Path | None = None
    if os_name == "nt":
        local_app = env.get("LOCALAPPDATA", "")
        if _is_blank(local_app):
            home = _default_home_dir(env, os_name)
            if home:
                data_bin = pathlib.Path(home) / "AppData" / "Local" / "agy-companion" / "bin" / bin_name
        else:
            data_bin = pathlib.Path(local_app) / "agy-companion" / "bin" / bin_name
    else:
        xdg_data = env.get("XDG_DATA_HOME", "")
        if xdg_data and xdg_data.startswith("/"):
            data_bin = pathlib.Path(xdg_data.rstrip("/")) / "agy-companion" / "bin" / bin_name
        else:
            home = env.get("HOME", "")
            if home:
                data_bin = pathlib.Path(home.rstrip("/")) / ".local" / "share" / "agy-companion" / "bin" / bin_name

    if data_bin is not None and _is_usable_bin(data_bin, self_paths, os_name):
        return data_bin

    path_bin = which("agy-companion")
    if path_bin:
        cand = pathlib.Path(path_bin)
        if _is_usable_bin(cand, self_paths, os_name):
            return cand
    return None


def _default_runner(cmd: Sequence[str], *, to_stderr: bool = False) -> int:
    if to_stderr:
        try:
            sys.stderr.fileno()
        except (OSError, ValueError, AttributeError):
            proc = subprocess.run(list(cmd), stdout=subprocess.PIPE, text=True, check=False)
            if proc.stdout:
                sys.stderr.write(proc.stdout)
            return proc.returncode
        return subprocess.run(list(cmd), stdout=sys.stderr, check=False).returncode
    return subprocess.run(list(cmd), check=False).returncode


def main(
    argv: Sequence[str] | None = None,
    *,
    repo_root: pathlib.Path | None = None,
    env: Mapping[str, str] | None = None,
    os_name: str | None = None,
    which: Callable[[str], str | None] | None = None,
    runner: Callable[..., int] | None = None,
    stdout: TextIO | None = None,
    stderr: TextIO | None = None,
) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    env_map = os.environ if env is None else env
    cur_os = os.name if os_name is None else os_name
    which_fn = shutil.which if which is None else which
    run_fn = _default_runner if runner is None else runner
    out_stream = sys.stdout if stdout is None else stdout
    err_stream = sys.stderr if stderr is None else stderr

    scripts_dir = pathlib.Path(__file__).resolve().parent
    root = (scripts_dir.parent if repo_root is None else repo_root).resolve()
    plugin_src = root / "plugin"
    self_paths = (
        pathlib.Path(__file__).resolve(),
        scripts_dir / "dev-install.ps1",
        scripts_dir / "dev-install.sh",
    )

    try:
        opts = _parse_args(args)
        if opts.help_requested:
            out_stream.write(USAGE_TEXT)
            return 0

        if opts.uninstall:
            if opts.no_launcher_hook or opts.no_start_proxy or opts.force or opts.skip_ui:
                raise _CliError(
                    "--no-launcher-hook, --no-start-proxy, --force, and --skip-ui cannot be combined with --uninstall"
                )
        else:
            if opts.purge:
                raise _CliError("--purge can only be used with --uninstall")
            if opts.dry_run and opts.json_out:
                raise _CliError(
                    "--dry-run cannot be combined with --json on install (agy-companion install has no --dry-run mode)",
                    code=2,
                )

        if not plugin_src.is_dir() or not (plugin_src / "plugin.json").is_file():
            raise _CliError(f"plugin bundle not found at {plugin_src}")

        if opts.plugins_dir_explicit:
            plugins_dir_raw = opts.plugins_dir_arg
        elif "AGY_PLUGINS_DIR" in env_map:
            agy_plugins_dir = env_map["AGY_PLUGINS_DIR"]
            if _is_blank(agy_plugins_dir):
                raise _CliError("AGY_PLUGINS_DIR is set but empty")
            plugins_dir_raw = agy_plugins_dir
            opts.plugins_dir_explicit = True
        else:
            home = _default_home_dir(env_map, cur_os)
            if _is_blank(home):
                raise _CliError("HOME/USERPROFILE is not set; pass --plugins-dir <dir> explicitly")
            plugins_dir_raw = str(pathlib.Path(_strip_trailing_slashes(home, cur_os)) / ".gemini" / "config" / "plugins")

        if _is_blank(plugins_dir_raw):
            raise _CliError("plugins directory must not be empty")
        plugins_dir_str = _safe_rel_arg(_strip_trailing_slashes(plugins_dir_raw, cur_os))
        plugins_dir = pathlib.Path(plugins_dir_str)

        if not opts.uninstall and _is_reparse_or_symlink(plugins_dir):
            raise _CliError(f"refusing to traverse symlinked plugins directory: {plugins_dir}")
        if plugins_dir.exists() and not plugins_dir.is_dir():
            raise _CliError(f"plugins directory path exists and is not a directory: {plugins_dir}")
        plugin_target = plugins_dir / "agy-companion"

        if "CARGO_TARGET_DIR" in env_map:
            raw_target = env_map["CARGO_TARGET_DIR"]
            if _is_blank(raw_target):
                raise _CliError("CARGO_TARGET_DIR is set but empty")
            target_dir_str = _safe_rel_arg(_strip_trailing_slashes(raw_target, cur_os))
            target_dir = pathlib.Path(target_dir_str)
        else:
            target_dir = root / "target"

        bin_name = "agy-companion.exe" if cur_os == "nt" else "agy-companion"
        if opts.release:
            built_bin = target_dir / "release" / bin_name
            alt_built_bin = target_dir / "debug" / bin_name
        else:
            built_bin = target_dir / "debug" / bin_name
            alt_built_bin = target_dir / "release" / bin_name

        override_bin: pathlib.Path | None = None
        if "AGY_COMPANION_BIN" in env_map:
            raw_bin = env_map["AGY_COMPANION_BIN"]
            if _is_blank(raw_bin):
                raise _CliError("AGY_COMPANION_BIN is set but empty")
            cand_bin = (
                pathlib.Path(raw_bin)
                if ("/" in raw_bin or "\\" in raw_bin)
                else pathlib.Path(".") / raw_bin
            )
            if not _is_usable_bin(cand_bin, self_paths, cur_os):
                raise _CliError(f"AGY_COMPANION_BIN is not a usable executable binary: {raw_bin}")
            override_bin = cand_bin
            if opts.uninstall or opts.no_build:
                built_bin = override_bin

        xdg_data = env_map.get("XDG_DATA_HOME", "")
        if xdg_data:
            parts = pathlib.PurePosixPath(xdg_data.replace("\\", "/")).parts
            if ".." in parts:
                raise _CliError(f"XDG_DATA_HOME must not contain '..' traversal: {xdg_data}")

        if opts.uninstall:
            uninstall_args = ["uninstall"]
            if opts.config_set:
                uninstall_args.extend(["--config", opts.config_arg])
            if opts.plugins_dir_explicit:
                uninstall_args.extend(["--plugins-dir", plugins_dir_str])
            if opts.purge:
                uninstall_args.append("--purge")
            if opts.dry_run:
                uninstall_args.append("--dry-run")
            if opts.json_out:
                uninstall_args.append("--json")

            uninstall_bin = _resolve_uninstall_bin(
                override_bin=override_bin,
                built_bin=built_bin,
                alt_built_bin=alt_built_bin,
                env=env_map,
                os_name=cur_os,
                bin_name=bin_name,
                self_paths=self_paths,
                which=which_fn,
            )
            if uninstall_bin is not None:
                return run_fn([str(uninstall_bin), *uninstall_args], to_stderr=False)

            if (
                not opts.purge
                and not opts.json_out
                and not _is_reparse_or_symlink(plugins_dir)
                and _is_legacy_repo_symlink(plugin_target, plugin_src)
            ):
                if opts.dry_run:
                    out_stream.write(f"[dry-run] rm -- {_format_dry_run_arg(str(plugin_target), cur_os)}\n")
                    return 0
                plugin_target.unlink()
                err_stream.write(f"dev_install.py: removed legacy repo symlink {plugin_target}\n")
                return 0

            raise _CliError(
                "no agy-companion binary found to run uninstall; build companion-cli first (cargo build -p companion-cli)"
            )

        # Fail fast before builds on non-dir files, foreign symlinks/junctions, or non-companion dirs.
        if _is_reparse_or_symlink(plugin_target):
            if not opts.force and not _is_legacy_repo_symlink(plugin_target, plugin_src):
                raise _CliError(
                    f"plugin path '{plugin_target}' is a symlink to another target; re-run with --force to replace it"
                )
        elif plugin_target.exists():
            if not plugin_target.is_dir():
                raise _CliError(f"plugin path '{plugin_target}' exists and is not a directory")
            if not opts.force and not _has_valid_companion_manifest(plugin_target):
                raise _CliError(
                    f"refusing to overwrite '{plugin_target}' without a valid agy-companion plugin.json; re-run with --force to override"
                )

        def run_build_step(tool: str, step_args: Sequence[str]) -> None:
            if opts.dry_run:
                out_stream.write(f"[dry-run] {_format_dry_run_cmd([tool, *step_args], cur_os)}\n")
                return
            resolved_tool = which_fn(tool)
            if not resolved_tool:
                hint = (
                    f"{tool} not found on PATH (re-run with --no-build or --skip-ui)"
                    if tool == "npm"
                    else f"{tool} not found on PATH (re-run with --no-build)"
                )
                raise _CliError(hint)
            rc = run_fn([resolved_tool, *step_args], to_stderr=opts.json_out)
            if rc != 0:
                raise _CliError(f"{tool} failed with exit code {rc}", code=rc)

        if not opts.no_build:
            if not opts.skip_ui:
                if not (root / "ui" / "node_modules").is_dir():
                    run_build_step("npm", ["--prefix", str(root / "ui"), "ci"])
                ui_build_args = ["--prefix", str(root / "ui"), "run", "build"]
                if not opts.release:
                    ui_build_args.extend(["--", "--mode", "dev-debug"])
                run_build_step("npm", ui_build_args)
            cargo_args = ["build", "--manifest-path", str(root / "Cargo.toml")]
            if opts.release:
                cargo_args.append("--release")
            else:
                cargo_args.extend(["--features", "dev-debug"])
            cargo_args.extend(["-p", "companion-cli"])
            run_build_step("cargo", cargo_args)

        auto_migrate_symlink = _is_legacy_repo_symlink(plugin_target, plugin_src)

        install_args = ["install", "--channel", "local"]
        if opts.config_set:
            install_args.extend(["--config", opts.config_arg])
        if opts.plugins_dir_explicit:
            install_args.extend(["--plugins-dir", plugins_dir_str])
        if opts.no_launcher_hook:
            install_args.append("--no-launcher-hook")
        if opts.no_start_proxy:
            install_args.append("--no-start-proxy")
        if opts.force or auto_migrate_symlink:
            install_args.append("--force")
        if opts.json_out:
            install_args.append("--json")

        if opts.dry_run:
            if auto_migrate_symlink:
                out_stream.write(
                    f"[dry-run] migrating legacy repo symlink {plugin_target} -> {plugin_src} to deployed plugin directory\n"
                )
            out_stream.write(f"[dry-run] {_format_dry_run_cmd([str(built_bin), *install_args], cur_os)}\n")
            return 0

        if not _is_usable_bin(built_bin, self_paths, cur_os):
            raise _CliError(
                f"compiled binary not found or not executable at {built_bin}; run without --no-build or build companion-cli first"
            )

        if auto_migrate_symlink:
            err_stream.write(
                f"dev_install.py: migrating legacy repo symlink {plugin_target} to deployed plugin directory\n"
            )

        return run_fn([str(built_bin), *install_args], to_stderr=False)
    except _CliError as exc:
        err_stream.write(f"dev_install.py: error: {exc.message}\n")
        if exc.show_usage:
            err_stream.write("\n" + USAGE_TEXT)
        return exc.code


if __name__ == "__main__":
    raise SystemExit(main())

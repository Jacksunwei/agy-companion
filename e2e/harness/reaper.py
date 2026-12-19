"""Detached daemon, pidfile, and process-group reaping helpers for E2E tests."""

from __future__ import annotations

import atexit
import contextlib
import csv
import io
import json
import os
import signal
import stat
import subprocess
import threading
import time
from pathlib import Path

_ACTIVE_COMPANION_PIDS: set[int] = set()
_ACTIVE_COMPANION_LOCK = threading.Lock()
_WATCHED_PIDFILES: dict[int, tuple[Path, Path | None, str | None]] = {}
_WATCHED_PIDFILES_NEXT_ID = 0
_WATCHED_PIDFILES_LOCK = threading.Lock()


def _cleanup_active_companion_pids() -> None:
    with _ACTIVE_COMPANION_LOCK:
        pids = list(_ACTIVE_COMPANION_PIDS)
    for pid in pids:
        try:
            os.killpg(pid, signal.SIGKILL)
        except (OSError, AttributeError):
            try:
                os.kill(pid, signal.SIGKILL)
            except (OSError, ValueError):
                pass


def _read_process_cmdline(pid: int) -> str | None:
    """Read live OS process command line for `pid` (POSIX only; None on Windows/failure)."""
    if os.name == "nt":
        return None
    proc_cmdline = Path(f"/proc/{pid}/cmdline")
    if proc_cmdline.exists():
        try:
            raw = proc_cmdline.read_bytes()
        except OSError:
            return None
        text = raw.replace(b"\x00", b" ").decode("utf-8", errors="replace").strip()
        return text or None
    try:
        completed = subprocess.run(
            ["/bin/ps", "-p", str(pid), "-o", "command="],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=2.0,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    text = completed.stdout.decode("utf-8", errors="replace").strip()
    return text or None


def _matches_expected_daemon(
    cmdline: str,
    *,
    expected_binary: Path | None,
    expected_cmdline_substr: str | None,
) -> bool:
    """Verify OS command line matches either an explicit test token or `agy-companion serve`."""
    if expected_cmdline_substr is not None:
        if not expected_cmdline_substr.strip():
            return False
        return expected_cmdline_substr in cmdline
    if "agy-companion" not in cmdline or "serve" not in cmdline:
        return False
    if expected_binary is not None:
        return str(expected_binary) in cmdline or expected_binary.name in cmdline
    return True


def _signal_pid_safely(pid: int, sig: int) -> None:
    """Signal PGID only when `pid` is its own process-group leader and not our own PGID."""
    use_pgid = False
    if hasattr(os, "getpgid") and hasattr(os, "getpgrp") and hasattr(os, "killpg"):
        try:
            pgid = os.getpgid(pid)
            if pgid == pid and pgid != os.getpgrp():
                use_pgid = True
        except (OSError, OverflowError, ValueError):
            use_pgid = False
    try:
        if use_pgid:
            os.killpg(pid, sig)
        else:
            os.kill(pid, sig)
    except (ProcessLookupError, PermissionError, OSError, OverflowError, ValueError):
        pass


def _is_pid_alive(pid: int) -> bool:
    """Check whether `pid` is still alive, reaping it cleanly if it is our direct child."""
    if hasattr(os, "waitpid") and hasattr(os, "WNOHANG"):
        try:
            wpid, _ = os.waitpid(pid, os.WNOHANG)
            if wpid == pid:
                return False
        except ChildProcessError:
            pass
        except (OSError, OverflowError, ValueError):
            pass
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except (OSError, OverflowError, ValueError):
        return False


def _windows_process_image_name(pid: int) -> str | None:
    """Return the Windows image name (e.g. `agy-companion.exe`) for `pid`, or None if gone."""
    try:
        completed = subprocess.run(
            ["tasklist", "/FI", f"PID eq {pid}", "/FO", "CSV", "/NH"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=5.0,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    text = completed.stdout.decode("utf-8", errors="replace")
    for row in csv.reader(io.StringIO(text)):
        if len(row) >= 2 and row[1].strip() == str(pid):
            image = row[0].strip()
            return image or None
    return None


def _windows_is_pid_alive(pid: int) -> bool:
    """Return True if Windows `pid` still has a live process entry."""
    return _windows_process_image_name(pid) is not None


def _windows_matches_expected_daemon(
    image_name: str,
    *,
    expected_binary: Path | None,
    expected_cmdline_substr: str | None,
) -> bool:
    """Verify Windows image name matches the expected companion binary."""
    img = image_name.strip().lower()
    if not img:
        return False
    if expected_cmdline_substr is not None:
        tok = expected_cmdline_substr.strip().lower()
        return bool(tok) and tok in img
    if expected_binary is not None:
        exp = expected_binary.name.lower()
        exp_exe = exp if exp.endswith(".exe") else f"{exp}.exe"
        return img in (exp, exp_exe)
    return "agy-companion" in img


def _windows_terminate_pid(pid: int) -> bool:
    """Terminate a verified Windows PID via `taskkill /F /PID`, falling back to `os.kill`."""
    try:
        completed = subprocess.run(
            ["taskkill", "/F", "/PID", str(pid)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=5.0,
            check=False,
        )
        if completed.returncode == 0:
            return True
    except (OSError, subprocess.SubprocessError):
        pass
    try:
        os.kill(pid, signal.SIGTERM)
        return True
    except (OSError, ValueError):
        return False


def _list_windows_companion_processes() -> list[tuple[int, str]]:
    """Return `(pid, cmdline)` pairs for running Windows `agy-companion*` processes."""
    if os.name != "nt":
        return []
    ps_cmd = (
        "Get-CimInstance Win32_Process -Filter \"Name LIKE 'agy-companion%'\" | "
        "ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }"
    )
    try:
        completed = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-Command", ps_cmd],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=5.0,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return []
    if completed.returncode != 0:
        return []
    results: list[tuple[int, str]] = []
    for line in completed.stdout.decode("utf-8", errors="replace").splitlines():
        if "\t" not in line:
            continue
        pid_str, cmdline = line.split("\t", 1)
        pid_str = pid_str.strip()
        cmdline = cmdline.strip()
        if pid_str.isdigit() and cmdline:
            results.append((int(pid_str), cmdline))
    return results


def _read_safe_pidfile_pid(path: Path) -> int | None:
    """Safely open a regular non-symlink `proxy.pid` (<= 64 KiB) and return a valid PID."""
    if os.name == "nt" and path.is_symlink():
        return None
    open_flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(path, open_flags)
    except OSError:
        return None
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_size > 65536:
            return None
        chunks: list[bytes] = []
        total = 0
        while True:
            chunk = os.read(fd, 8192)
            if not chunk:
                break
            total += len(chunk)
            if total > 65536:
                return None
            chunks.append(chunk)
        raw_bytes = b"".join(chunks)
    except OSError:
        return None
    finally:
        try:
            os.close(fd)
        except OSError:
            pass

    try:
        payload = json.loads(raw_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return None
    if not isinstance(payload, dict):
        return None

    pid = payload.get("pid")
    if not isinstance(pid, int) or isinstance(pid, bool):
        return None
    if pid <= 1 or pid > 0x7FFFFFFF or pid == os.getpid() or pid == os.getppid():
        return None
    return pid


def reap_pidfile_daemon(
    pid_path: Path,
    *,
    expected_binary: str | Path | None = None,
    expected_cmdline_substr: str | None = None,
    timeout: float = 3.0,
) -> bool:
    """Safely terminate a detached daemon referenced by a JSON `proxy.pid` file.

    Enforces 5 safety layers before signalling:
      1. `pid_path` must open with `O_NOFOLLOW | O_NONBLOCK` (symlink-checked on Windows) and `fstat` as a regular file (<= 64 KiB).
      2. JSON `"pid"` must be a strict int in `2..=0x7FFFFFFF` and neither current PID nor parent PID.
      3. Process must be alive and accessible.
      4. Live OS identity (`/proc/<pid>/cmdline` or `/bin/ps` on POSIX; `tasklist` image name on Windows) must match expected daemon.
      5. Safe PGID-or-PID `SIGTERM` -> poll -> re-verify cmdline -> `SIGKILL` (POSIX) or `taskkill /F /PID` + stale `proxy.pid` cleanup (Windows).
    """
    path = Path(pid_path)
    pid = _read_safe_pidfile_pid(path)
    if pid is None:
        return False

    exp_bin = Path(expected_binary) if expected_binary is not None else None
    if os.name == "nt":
        image_name = _windows_process_image_name(pid)
        if not image_name:
            with contextlib.suppress(OSError):
                path.unlink()
            return False
        if not _windows_matches_expected_daemon(
            image_name,
            expected_binary=exp_bin,
            expected_cmdline_substr=expected_cmdline_substr,
        ):
            return False
        _windows_terminate_pid(pid)
        deadline = time.monotonic() + max(0.05, timeout)
        while time.monotonic() < deadline:
            if _windows_process_image_name(pid) is None:
                with contextlib.suppress(OSError):
                    path.unlink()
                return True
            time.sleep(0.05)
        gone = _windows_process_image_name(pid) is None
        if gone:
            with contextlib.suppress(OSError):
                path.unlink()
        return gone

    try:
        os.kill(pid, 0)
    except (ProcessLookupError, PermissionError, OSError, OverflowError, ValueError):
        return False

    cmdline = _read_process_cmdline(pid)
    if not cmdline or not _matches_expected_daemon(
        cmdline,
        expected_binary=exp_bin,
        expected_cmdline_substr=expected_cmdline_substr,
    ):
        return False

    _signal_pid_safely(pid, signal.SIGTERM)
    deadline = time.monotonic() + max(0.05, timeout)
    while time.monotonic() < deadline:
        if not _is_pid_alive(pid):
            return True
        time.sleep(0.015)

    # Re-verify identity before SIGKILL escalation to prevent killing a recycled PID.
    recheck_cmdline = _read_process_cmdline(pid)
    if recheck_cmdline and _matches_expected_daemon(
        recheck_cmdline,
        expected_binary=exp_bin,
        expected_cmdline_substr=expected_cmdline_substr,
    ):
        _signal_pid_safely(pid, signal.SIGKILL)
        kill_deadline = time.monotonic() + 1.0
        while time.monotonic() < kill_deadline:
            if not _is_pid_alive(pid):
                break
            time.sleep(0.015)
    return not _is_pid_alive(pid)


def _list_posix_processes() -> list[tuple[int, str]]:
    """Return `(pid, cmdline)` pairs for visible POSIX processes without raising."""
    if os.name == "nt":
        return []
    proc_root = Path("/proc")
    if proc_root.is_dir():
        results: list[tuple[int, str]] = []
        try:
            entries = list(proc_root.iterdir())
        except OSError:
            entries = []
        for entry in entries:
            if not entry.name.isdigit():
                continue
            pid = int(entry.name)
            try:
                raw = (entry / "cmdline").read_bytes()
            except OSError:
                continue
            text = raw.replace(b"\x00", b" ").decode("utf-8", errors="replace").strip()
            if text:
                results.append((pid, text))
        if results:
            return results
    try:
        completed = subprocess.run(
            ["/bin/ps", "-axo", "pid=,command="],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=2.0,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return []
    if completed.returncode != 0:
        return []
    results = []
    for line in completed.stdout.decode("utf-8", errors="replace").splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        parts = stripped.split(None, 1)
        if len(parts) != 2 or not parts[0].isdigit():
            continue
        results.append((int(parts[0]), parts[1].strip()))
    return results


def reap_env_daemons(
    env_root: Path,
    *,
    expected_binary: str | Path | None = None,
    expected_cmdline_substr: str | None = None,
    timeout: float = 3.0,
) -> int:
    """Safely terminate detached daemons whose command line or `proxy.pid` belongs to `env_root`.

    Catches detached replacement/bootstrap daemons (e.g., `serve --adopt-running` spawning
    `serve --replace-stale --config <env_root>/...` or detached `serve --config <env_root>/...`)
    even if `proxy.pid` was overwritten or not yet written.
    """
    raw_root = str(env_root)
    real_root = os.path.realpath(raw_root)
    root_tokens = tuple(dict.fromkeys(tok for tok in (raw_root, real_root) if len(tok) >= 8))
    if not root_tokens:
        return 0

    self_pid = os.getpid()
    parent_pid = os.getppid()
    exp_bin = Path(expected_binary) if expected_binary is not None else None
    if os.name == "nt":
        reaped = 0
        try:
            pid_files = list(Path(env_root).rglob("proxy.pid"))
        except OSError:
            pid_files = []
        for pid_path in pid_files:
            if not pid_path.is_symlink() and reap_pidfile_daemon(
                pid_path,
                expected_binary=exp_bin,
                expected_cmdline_substr=expected_cmdline_substr,
                timeout=timeout,
            ):
                reaped += 1
        lower_tokens = tuple(tok.lower() for tok in root_tokens)
        matched_pids: list[int] = []
        for pid, cmdline in _list_windows_companion_processes():
            if pid <= 1 or pid > 0x7FFFFFFF or pid == self_pid or pid == parent_pid:
                continue
            cmd_lower = cmdline.lower()
            if not any(tok in cmd_lower for tok in lower_tokens):
                continue
            if not _matches_expected_daemon(
                cmdline,
                expected_binary=exp_bin,
                expected_cmdline_substr=expected_cmdline_substr,
            ):
                continue
            matched_pids.append(pid)
        for pid in matched_pids:
            _windows_terminate_pid(pid)
        if matched_pids:
            deadline = time.monotonic() + max(0.05, timeout)
            remaining = list(matched_pids)
            while remaining:
                remaining = [pid for pid in remaining if _windows_is_pid_alive(pid)]
                if not remaining or time.monotonic() >= deadline:
                    break
                time.sleep(0.05)
            reaped += len(matched_pids) - len(remaining)
        return reaped

    matched_pids: list[int] = []
    matched_set: set[int] = set()
    pidfile_pids: set[int] = set()
    for pid, cmdline in _list_posix_processes():
        if pid <= 1 or pid > 0x7FFFFFFF or pid == self_pid or pid == parent_pid:
            continue
        if not any(tok in cmdline for tok in root_tokens):
            continue
        if not _matches_expected_daemon(
            cmdline,
            expected_binary=exp_bin,
            expected_cmdline_substr=expected_cmdline_substr,
        ):
            continue
        if pid not in matched_set:
            matched_set.add(pid)
            matched_pids.append(pid)

    try:
        pid_files = list(Path(env_root).rglob("proxy.pid"))
    except OSError:
        pid_files = []
    for pid_path in pid_files:
        if pid_path.is_symlink():
            continue
        pid = _read_safe_pidfile_pid(pid_path)
        if pid is None or pid in matched_set or not _is_pid_alive(pid):
            continue
        cmdline = _read_process_cmdline(pid)
        if cmdline and _matches_expected_daemon(
            cmdline,
            expected_binary=exp_bin,
            expected_cmdline_substr=expected_cmdline_substr,
        ):
            matched_set.add(pid)
            pidfile_pids.add(pid)
            matched_pids.append(pid)

    if not matched_pids:
        return 0

    for pid in matched_pids:
        _signal_pid_safely(pid, signal.SIGTERM)

    deadline = time.monotonic() + max(0.05, timeout)
    remaining = list(matched_pids)
    while remaining and time.monotonic() < deadline:
        remaining = [pid for pid in remaining if _is_pid_alive(pid)]
        if remaining:
            time.sleep(0.015)

    for pid in remaining:
        recheck_cmdline = _read_process_cmdline(pid)
        if (
            recheck_cmdline
            and (pid in pidfile_pids or any(tok in recheck_cmdline for tok in root_tokens))
            and _matches_expected_daemon(
                recheck_cmdline,
                expected_binary=exp_bin,
                expected_cmdline_substr=expected_cmdline_substr,
            )
        ):
            _signal_pid_safely(pid, signal.SIGKILL)

    if remaining:
        kill_deadline = time.monotonic() + 1.0
        while remaining and time.monotonic() < kill_deadline:
            remaining = [pid for pid in remaining if _is_pid_alive(pid)]
            if remaining:
                time.sleep(0.015)

    return sum(1 for pid in matched_pids if not _is_pid_alive(pid))


def reap_port_daemons(
    port: int,
    *,
    expected_binary: str | Path | None = None,
    timeout: float = 3.0,
) -> int:
    """Safely terminate detached `agy-companion serve` daemons started with `--port <port>`."""
    port_str = str(int(port))
    self_pid = os.getpid()
    parent_pid = os.getppid()
    exp_bin = Path(expected_binary) if expected_binary is not None else None

    if os.name == "nt":
        matched_pids: list[int] = []
        for pid, cmdline in _list_windows_companion_processes():
            if pid <= 1 or pid > 0x7FFFFFFF or pid == self_pid or pid == parent_pid:
                continue
            cmd_lower = cmdline.lower()
            if "--port" not in cmd_lower or port_str not in cmd_lower:
                continue
            if not _matches_expected_daemon(
                cmdline,
                expected_binary=exp_bin,
                expected_cmdline_substr=None,
            ):
                continue
            matched_pids.append(pid)
        for pid in matched_pids:
            _windows_terminate_pid(pid)
        if not matched_pids:
            return 0
        deadline = time.monotonic() + max(0.05, timeout)
        remaining = list(matched_pids)
        while remaining:
            remaining = [pid for pid in remaining if _windows_is_pid_alive(pid)]
            if not remaining or time.monotonic() >= deadline:
                break
            time.sleep(0.05)
        return len(matched_pids) - len(remaining)

    matched_pids: list[int] = []
    for pid, cmdline in _list_posix_processes():
        if pid <= 1 or pid > 0x7FFFFFFF or pid == self_pid or pid == parent_pid:
            continue
        if "--port" not in cmdline or port_str not in cmdline:
            continue
        if not _matches_expected_daemon(
            cmdline,
            expected_binary=exp_bin,
            expected_cmdline_substr=None,
        ):
            continue
        matched_pids.append(pid)

    if not matched_pids:
        return 0
    for pid in matched_pids:
        _signal_pid_safely(pid, signal.SIGTERM)
    deadline = time.monotonic() + max(0.05, timeout)
    remaining = list(matched_pids)
    while remaining and time.monotonic() < deadline:
        remaining = [pid for pid in remaining if _is_pid_alive(pid)]
        if remaining:
            time.sleep(0.015)
    for pid in remaining:
        recheck_cmdline = _read_process_cmdline(pid)
        if (
            recheck_cmdline
            and "--port" in recheck_cmdline
            and port_str in recheck_cmdline
            and _matches_expected_daemon(
                recheck_cmdline,
                expected_binary=exp_bin,
                expected_cmdline_substr=None,
            )
        ):
            _signal_pid_safely(pid, signal.SIGKILL)
    return sum(1 for pid in matched_pids if not _is_pid_alive(pid))


def _cleanup_watched_pidfiles() -> None:
    with _WATCHED_PIDFILES_LOCK:
        entries = list(_WATCHED_PIDFILES.values())
        _WATCHED_PIDFILES.clear()
    for pid_path, exp_bin, exp_substr in entries:
        try:
            reap_pidfile_daemon(
                pid_path,
                expected_binary=exp_bin,
                expected_cmdline_substr=exp_substr,
                timeout=1.5,
            )
        except Exception:
            pass


def register_pidfile_cleanup(
    stack: contextlib.ExitStack,
    pid_path: Path,
    *,
    expected_binary: str | Path | None = None,
    expected_cmdline_substr: str | None = None,
    timeout: float = 3.0,
) -> Path:
    """Register a detached-daemon `proxy.pid` reaper on `stack` and `atexit`."""
    global _WATCHED_PIDFILES_NEXT_ID
    # Anchor relative paths without dereferencing symlinks so Layer 1 symlink rejection stays intact.
    resolved = Path(os.path.abspath(pid_path))
    exp_bin = Path(expected_binary) if expected_binary is not None else None
    with _WATCHED_PIDFILES_LOCK:
        _WATCHED_PIDFILES_NEXT_ID += 1
        reg_id = _WATCHED_PIDFILES_NEXT_ID
        _WATCHED_PIDFILES[reg_id] = (resolved, exp_bin, expected_cmdline_substr)

    def _teardown() -> None:
        try:
            reap_pidfile_daemon(
                resolved,
                expected_binary=exp_bin,
                expected_cmdline_substr=expected_cmdline_substr,
                timeout=timeout,
            )
        finally:
            with _WATCHED_PIDFILES_LOCK:
                _WATCHED_PIDFILES.pop(reg_id, None)

    stack.callback(_teardown)
    return resolved


atexit.register(_cleanup_active_companion_pids)
atexit.register(_cleanup_watched_pidfiles)

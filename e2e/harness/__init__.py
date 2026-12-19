"""Core opaque-box E2E harness primitives (pure Python 3 stdlib).

Provides:
- TestRuntimeConfig & global runtime config accessors
- E2ETestCase(unittest.TestCase) base class with deterministic ExitStack cleanup
- IsolatedEnv (sanitized env, 0600 atomic config writes, mtime offset/bump helpers)
- CompanionProcess (`agy-companion serve` + `custom_cmd` for self-tests, process-group cleanup)
- run_cli (one-shot CLI execution with captured stdout/stderr/duration)
- http_raw_request (unnormalized raw paths + 413 early socket close resilience)
- http_stream_request (unbuffered read1() incremental SSE arrival measurement)
- poll_usage_events (Guard A13 async SQLite polling)
- usage_storage_files / read_usage_raw_bytes / open_usage_db_readonly
- find_key_recursive / extract_models_list / resolve_binary / find_free_port
"""

from __future__ import annotations

from .env import (
    DEFAULT_REPO_ROOT,
    E2E_DIR,
    RESERVED_PORT_RANGE,
    SAFE_HOST_ENV_VARS,
    STRIPPED_ENV_VARS,
    USAGE_DB_FILENAME,
    USAGE_SQLITE_FILENAMES,
    IsolatedEnv,
    TestRuntimeConfig,
    extract_models_list,
    find_all_values_recursive,
    find_free_port,
    find_key_recursive,
    get_runtime_config,
    open_usage_db_readonly,
    poll_stats,
    poll_usage_events,
    read_usage_raw_bytes,
    resolve_binary,
    set_runtime_config,
    usage_files,
    usage_storage_files,
)
from .http_client import (
    CliResult,
    HttpResponse,
    StreamResponse,
    http_raw_request,
    http_request,
    http_stream_request,
    run_cli,
)
from .process import (
    CompanionProcess,
    CompanionStartError,
    MockConnectProxy,
    _is_addr_in_use_text,
)
from .reaper import (
    reap_env_daemons,
    reap_pidfile_daemon,
    reap_port_daemons,
    register_pidfile_cleanup,
)
from .ui_client import E2ETestCase, SidecarUiClient

__all__ = [
    "CliResult",
    "CompanionProcess",
    "CompanionStartError",
    "DEFAULT_REPO_ROOT",
    "E2ETestCase",
    "E2E_DIR",
    "HttpResponse",
    "IsolatedEnv",
    "MockConnectProxy",
    "RESERVED_PORT_RANGE",
    "SAFE_HOST_ENV_VARS",
    "STRIPPED_ENV_VARS",
    "SidecarUiClient",
    "StreamResponse",
    "TestRuntimeConfig",
    "USAGE_DB_FILENAME",
    "USAGE_SQLITE_FILENAMES",
    "_is_addr_in_use_text",
    "extract_models_list",
    "find_all_values_recursive",
    "find_free_port",
    "find_key_recursive",
    "get_runtime_config",
    "http_raw_request",
    "http_request",
    "http_stream_request",
    "open_usage_db_readonly",
    "poll_stats",
    "poll_usage_events",
    "read_usage_raw_bytes",
    "reap_env_daemons",
    "reap_pidfile_daemon",
    "reap_port_daemons",
    "register_pidfile_cleanup",
    "resolve_binary",
    "run_cli",
    "set_runtime_config",
    "usage_files",
    "usage_storage_files",
]

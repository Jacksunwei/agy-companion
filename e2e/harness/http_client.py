"""Subprocess CLI execution and raw/streaming HTTP/1.1 client helpers."""

from __future__ import annotations

import contextlib
import dataclasses
import errno
import http.client
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any, Iterator


@dataclasses.dataclass(frozen=True)
class CliResult:
    """Result of a one-shot CLI subprocess execution."""

    returncode: int
    stdout: str
    stderr: str
    duration_s: float
    cmd: list[str]

    def json_stdout(self) -> Any:
        return json.loads(self.stdout)


def run_cli(
    cmd: list[str],
    *,
    env: dict[str, str],
    cwd: str | Path | None = None,
    timeout: float = 15.0,
    stdin_bytes: bytes | None = None,
) -> CliResult:
    """Run a CLI command to completion with timeout and captured stdout/stderr."""
    if env is None:
        raise ValueError("run_cli requires an explicit isolated env= dict (ISO-10)")
    start = time.monotonic()
    cwd_str = str(cwd) if cwd is not None else None
    if os.name == "nt":
        # On Windows, Rust's Command::spawn() passes bInheritHandles=TRUE, so a
        # detached grandchild daemon (e.g., spawned by `install` or `hook-env`)
        # inherits stdout/stderr pipe handles and blocks subprocess.run()'s
        # communicate() forever. Capturing to TemporaryFile lets proc.wait()
        # return as soon as the direct child exits without blocking on pipe EOF.
        in_file = tempfile.TemporaryFile() if stdin_bytes is not None else None
        out_file = tempfile.TemporaryFile()
        err_file = tempfile.TemporaryFile()
        try:
            if in_file is not None and stdin_bytes is not None:
                in_file.write(stdin_bytes)
                in_file.seek(0)
            proc = subprocess.Popen(
                cmd,
                stdin=in_file if in_file is not None else subprocess.DEVNULL,
                stdout=out_file,
                stderr=err_file,
                env=env,
                cwd=cwd_str,
            )
            try:
                rc = proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5.0)
                raise
            out_file.seek(0)
            err_file.seek(0)
            out_bytes = out_file.read()
            err_bytes = err_file.read()
        finally:
            if in_file is not None:
                in_file.close()
            out_file.close()
            err_file.close()
        duration = time.monotonic() - start
        return CliResult(
            returncode=rc,
            stdout=out_bytes.decode("utf-8", errors="replace"),
            stderr=err_bytes.decode("utf-8", errors="replace"),
            duration_s=duration,
            cmd=list(cmd),
        )

    completed = subprocess.run(
        cmd,
        input=stdin_bytes,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        cwd=cwd_str,
        timeout=timeout,
        check=False,
    )
    duration = time.monotonic() - start
    return CliResult(
        returncode=completed.returncode,
        stdout=completed.stdout.decode("utf-8", errors="replace"),
        stderr=completed.stderr.decode("utf-8", errors="replace"),
        duration_s=duration,
        cmd=list(cmd),
    )


@dataclasses.dataclass(frozen=True)
class HttpResponse:
    """Raw HTTP response returned by `http_raw_request`."""

    status: int
    reason: str
    headers: dict[str, str]
    raw_headers: list[tuple[str, str]]
    body: bytes

    def header(self, name: str) -> str | None:
        target = name.lower()
        for k, v in self.raw_headers:
            if k.lower() == target:
                return v
        return None

    def headers_all(self, name: str) -> list[str]:
        target = name.lower()
        return [v for k, v in self.raw_headers if k.lower() == target]

    @property
    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def json(self) -> Any:
        return json.loads(self.body.decode("utf-8"))


_TRANSIENT_SEND_ERRNOS: frozenset[int] = frozenset(
    getattr(errno, name)
    for name in ("ENOBUFS", "EAGAIN", "EWOULDBLOCK", "EINTR")
    if hasattr(errno, name)
)
_PEER_CLOSE_SEND_ERRNOS: frozenset[int] = frozenset(
    getattr(errno, name)
    for name in ("EPIPE", "ECONNRESET", "ECONNABORTED", "ESHUTDOWN")
    if hasattr(errno, name)
)


def http_raw_request(
    host: str,
    port: int,
    method: str,
    path: str,
    *,
    body: bytes = b"",
    headers: dict[str, str] | None = None,
    timeout: float = 15.0,
    chunk_size: int = 65536,
) -> HttpResponse:
    """Issue a raw HTTP/1.1 request without normalizing `..` paths.

    Gracefully handles early socket close on oversized bodies (e.g. HTTP 413
    Payload Too Large) by catching peer-close errors during body transmission
    while retrying transient ENOBUFS/EAGAIN/EWOULDBLOCK/EINTR socket errors
    with bounded backoff and exact partial-write byte offset tracking.
    """
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        conn.connect()
        conn.putrequest(method, path, skip_host=False, skip_accept_encoding=True)
        req_headers = dict(headers) if headers else {}
        lower_keys = {k.lower() for k in req_headers}
        if body and "content-length" not in lower_keys and "transfer-encoding" not in lower_keys:
            req_headers["Content-Length"] = str(len(body))
        elif method in ("POST", "PUT", "PATCH") and "content-length" not in lower_keys and "transfer-encoding" not in lower_keys:
            req_headers["Content-Length"] = "0"
        if "connection" not in lower_keys:
            req_headers["Connection"] = "close"
        for k, v in req_headers.items():
            conn.putheader(k, v)
        conn.endheaders()

        send_aborted = False
        if body:
            sock = conn.sock
            if sock is None:
                raise OSError("HTTP connection socket closed before body transmission")
            view = memoryview(body)
            offset = 0
            total = len(body)
            deadline = time.monotonic() + timeout
            backoff = 0.005
            while offset < total:
                end = min(offset + chunk_size, total)
                try:
                    sent = sock.send(view[offset:end])
                    if sent == 0:
                        send_aborted = True
                        break
                    offset += sent
                    backoff = 0.005
                except TimeoutError:
                    raise
                except (BrokenPipeError, ConnectionResetError):
                    # Server may respond early (e.g. 413 Payload Too Large) and close write side.
                    send_aborted = True
                    break
                except OSError as exc:
                    if exc.errno in _TRANSIENT_SEND_ERRNOS:
                        remaining = deadline - time.monotonic()
                        if remaining <= 0:
                            raise TimeoutError(
                                f"timed out retrying transient send errno={exc.errno} "
                                f"after {offset}/{total} bytes"
                            ) from exc
                        time.sleep(min(backoff, remaining))
                        backoff = min(backoff * 2.0, 0.05)
                        continue
                    if exc.errno in _PEER_CLOSE_SEND_ERRNOS:
                        send_aborted = True
                        break
                    raise

        resp = conn.getresponse()
        if send_aborted:
            chunks: list[bytes] = []
            try:
                while True:
                    part = resp.read1(65536)
                    if not part:
                        break
                    chunks.append(part)
            except http.client.IncompleteRead as exc:
                if exc.partial:
                    chunks.append(exc.partial)
            except (ConnectionResetError, BrokenPipeError):
                pass
            resp_body = b"".join(chunks)
        else:
            resp_body = resp.read()
        raw_hdrs = list(resp.getheaders())
        return HttpResponse(
            status=resp.status,
            reason=resp.reason,
            headers=dict(raw_hdrs),
            raw_headers=raw_hdrs,
            body=resp_body,
        )
    finally:
        try:
            conn.close()
        except OSError:
            pass


# Convenient alias matching explorer_1 naming
http_request = http_raw_request


class StreamResponse:
    """Streaming HTTP response exposing unbuffered read1() chunk arrival timestamps."""

    def __init__(self, resp: http.client.HTTPResponse) -> None:
        self._resp = resp
        self.status = resp.status
        self.reason = resp.reason
        self.raw_headers = list(resp.getheaders())
        self.headers = dict(self.raw_headers)

    def header(self, name: str) -> str | None:
        target = name.lower()
        for k, v in self.raw_headers:
            if k.lower() == target:
                return v
        return None

    def iter_chunks(self, size: int = 4096) -> Iterator[tuple[bytes, float]]:
        while True:
            chunk = self._resp.read1(size)
            if not chunk:
                break
            yield chunk, time.monotonic()


@contextlib.contextmanager
def http_stream_request(
    host: str,
    port: int,
    method: str,
    path: str,
    *,
    body: bytes = b"",
    headers: dict[str, str] | None = None,
    timeout: float = 15.0,
) -> Iterator[StreamResponse]:
    """Open an HTTP/1.1 streaming connection and yield unbuffered `(chunk, monotonic_ts)` pairs."""
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        conn.connect()
        conn.putrequest(method, path, skip_host=False, skip_accept_encoding=True)
        req_headers = dict(headers) if headers else {}
        lower_keys = {k.lower() for k in req_headers}
        if body and "content-length" not in lower_keys and "transfer-encoding" not in lower_keys:
            req_headers["Content-Length"] = str(len(body))
        elif method in ("POST", "PUT", "PATCH") and "content-length" not in lower_keys and "transfer-encoding" not in lower_keys:
            req_headers["Content-Length"] = "0"
        if "connection" not in lower_keys:
            req_headers["Connection"] = "close"
        for k, v in req_headers.items():
            conn.putheader(k, v)
        conn.endheaders()
        if body:
            conn.send(body)
        resp = conn.getresponse()
        yield StreamResponse(resp)
    finally:
        try:
            conn.close()
        except OSError:
            pass

from __future__ import annotations

import json
import os
from pathlib import Path
import platform
import queue
import signal
import socket
import struct
import subprocess
import sys
import threading
import time


ROOT = Path(__file__).resolve().parents[3]
LAUNCHER = ROOT / "adapters/mesen2/launch.sh"


def campaign_member_path(bundle: Path, output: Path) -> str:
    """Return a portable index entry below the actual output directory."""
    bundle = bundle.resolve(strict=True)
    owner = output.resolve(strict=True)
    # A Windows verbatim path and an ordinary path can name the same directory.
    # Compare the directory identities before taking a lexical relative path.
    for parent in bundle.parents:
        if parent.samefile(owner):
            return bundle.relative_to(parent).as_posix()
    raise ValueError("recording bundle is outside the campaign directory")


def default_binary() -> Path:
    machine = platform.machine().lower()
    if sys.platform == "darwin":
        rid = "osx-arm64" if machine in {"arm64", "aarch64"} else "osx-x64"
        return ROOT / (
            f"adapters/mesen2/work/mesen/bin/{rid}/Release/{rid}/publish/"
            "Mesen.app/Contents/MacOS/Mesen"
        )
    if sys.platform.startswith("linux"):
        rid = "linux-arm64" if machine in {"arm64", "aarch64"} else "linux-x64"
        return ROOT / f"adapters/mesen2/work/mesen/bin/{rid}/Release/{rid}/publish/Mesen"
    return ROOT / "adapters/mesen2/work/mesen/bin/win-x64/Release/Mesen.exe"


def staged_core(session: Path, name: str) -> Path:
    """Locate the runtime pair checked by the Mesen launcher.

    The Windows package may include a second core in Dependencies. Only the
    copy beside the managed assembly belongs to the portable runtime.
    """
    cores = [p for p in session.rglob(name) if p.is_file() and p.with_name("Mesen.dll").is_file()]
    if len(cores) != 1:
        raise ValueError(f"expected a single staged Mesen runtime pair, found {len(cores)}")
    return cores[0]


def _shared_read(path, _flags):
    """Share the observed file for read, write and delete on Windows."""
    import ctypes
    from ctypes import wintypes
    import msvcrt

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                       wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    create.restype = wintypes.HANDLE
    generic_read, open_existing = 0x80000000, 3
    share_read_write_delete = 1 | 2 | 4
    handle = create(os.fspath(path), generic_read, share_read_write_delete, None, open_existing, 0, None)
    if handle == wintypes.HANDLE(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        return msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
    except BaseException:
        kernel.CloseHandle(wintypes.HANDLE(handle))
        raise


def read_runtime_record(path: Path) -> dict:
    """Read one published JSON record while Control may replace it."""
    opener = _shared_read if os.name == "nt" else None
    deadline = time.monotonic() + 0.5
    while True:
        try:
            with open(path, "rb", opener=opener) as stream:
                data = stream.read()
            # MoveFileEx can still refuse to replace an open destination even
            # when it was opened with FILE_SHARE_DELETE. Decode after closing.
            return json.loads(data)
        except OSError as error:
            # MoveFileEx can briefly deny an open while switching generations.
            # Never retry malformed JSON or treat an unreadable record as idle.
            if getattr(error, "winerror", None) not in (5, 32, 33) or time.monotonic() >= deadline:
                raise
            time.sleep(0.005)


class Session:
    def __init__(self, socket_: socket.socket):
        self.socket = socket_
        self.socket.settimeout(30)
        self.file = socket_.makefile("rwb", buffering=0)
        self.next_id = 0

    def request(self, method: str, params: dict | None = None) -> dict:
        request_id = self.next_id
        self.next_id += 1
        request = {"v": 1, "id": request_id, "method": method, "params": params or {}}
        self.file.write(json.dumps(request, separators=(",", ":")).encode() + b"\n")
        while True:
            line = self.file.readline()
            if not line:
                raise RuntimeError(f"connection closed while waiting for {method}")
            response = json.loads(line)
            if response.get("id") != request_id:
                continue
            if response.get("result", {}).get("status") == "working":
                continue
            return response

    def close(self) -> None:
        try:
            self.file.close()
        finally:
            self.socket.close()


def terminate_owned(pid: int) -> None:
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    for _ in range(30):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        time.sleep(0.1)
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        return
    # Signal delivery is asynchronous. Return only after the owned process has
    # disappeared, rather than racing each caller's immediate exit assertion.
    for _ in range(30):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        time.sleep(0.1)
    raise RuntimeError(f"owned process {pid} still exists after SIGKILL")


def require_ok(response: dict, operation: str) -> dict:
    if not response.get("ok"):
        raise RuntimeError(f"{operation} failed: {response}")
    return response.get("result", {})


class RecordingSink:
    def __init__(self, capture_id: str, fail_after_auth: bool = False):
        self.capture_id = capture_id
        self.fail_after_auth = fail_after_auth
        self.token = "mesen-recording-sink-token"
        self.listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen(1)
        self.listener.settimeout(30)
        self.endpoint = f"127.0.0.1:{self.listener.getsockname()[1]}"
        self.events: list[dict] = []
        self.error: Exception | None = None
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> None:
        self.thread.start()

    def _run(self) -> None:
        try:
            connection, _ = self.listener.accept()
            with connection:
                file = connection.makefile("rb")
                auth = json.loads(file.readline())
                if auth != {"capture_id": self.capture_id, "token": self.token}:
                    raise RuntimeError(f"recording sink authentication differs: {auth}")
                if self.fail_after_auth:
                    connection.setsockopt(
                        socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0)
                    )
                    return
                for line in file:
                    self.events.append(json.loads(line))
        except Exception as error:
            self.error = error
        finally:
            self.listener.close()

    def finish(self) -> list[dict]:
        self.thread.join(timeout=35)
        if self.thread.is_alive():
            raise RuntimeError("recording sink did not close")
        if self.error is not None:
            raise self.error
        return self.events


def with_file_roots(env: dict[str, str], run_directory: Path | None = None) -> dict[str, str]:
    """Use the test's run directory without overriding an explicit file policy."""
    home = env.get("EMUCAP_EMU_HOME")
    if home:
        run_directory = Path(home).parent
    if run_directory is None:
        return env
    # Preserve the spelling used for requests. Control accepts both its configured
    # root and the root's canonical path (e.g. a temporary directory on macOS).
    root = str(run_directory.absolute())
    return {
        "EMUCAP_EXPORT_ROOT": root,
        "EMUCAP_MEMORY_IMPORT_ROOT": root,
        **env,
    }


def tool_payload(result: dict, fallback=None):
    """Read object results and the array representation used with MCP 2025-11-25."""
    if "structuredContent" in result:
        return result["structuredContent"]
    # With this protocol version rmcp can only send objects as structuredContent.
    # A top-level list (e.g. SPC disassembly) is JSON in the first text block.
    blocks = result.get("content")
    if not result.get("isError") and isinstance(blocks, list) and blocks:
        first = blocks[0]
        if isinstance(first, dict) and first.get("type") == "text":
            try:
                rows = json.loads(first.get("text"))
            except (TypeError, ValueError):
                return fallback
            if isinstance(rows, list):
                return rows
    return fallback


class McpProcess:
    def __init__(self, binary: Path, env: dict[str, str], stderr_path: Path | None = None,
                 *, run_directory: Path | None = None):
        env = with_file_roots(env, run_directory)
        self.stderr_log = stderr_path.open("w+", encoding="utf-8") if stderr_path else None
        try:
            self.process = subprocess.Popen(
                [str(binary)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=self.stderr_log or subprocess.PIPE,
                text=True,
                encoding="utf-8",
                bufsize=1,
                env=env,
            )
        except Exception:
            if self.stderr_log:
                self.stderr_log.close()
            raise
        self.responses: queue.Queue[str] = queue.Queue()
        self.reader = threading.Thread(target=self._read_stdout, daemon=True)
        self.reader.start()
        self.next_id = 1

    def _read_stdout(self) -> None:
        assert self.process.stdout is not None
        # Only the reader closes this buffered stream. Calling close on another
        # thread can block on its read lock if a detached process kept the pipe.
        with self.process.stdout as stream:
            for line in stream:
                self.responses.put(line)

    def _send(self, message: dict) -> None:
        assert self.process.stdin is not None
        self.process.stdin.write(json.dumps(message, separators=(",", ":")) + "\n")
        self.process.stdin.flush()

    def notify(self, method: str, params: dict) -> None:
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def begin_request(self, method: str, params: dict) -> int:
        """Send without waiting so a live check can interrupt in-flight work."""
        request_id = self.next_id
        self.next_id += 1
        self._send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        return request_id

    def request(self, method: str, params: dict, timeout: float = 90) -> dict:
        request_id = self.begin_request(method, params)
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                response = json.loads(
                    self.responses.get(timeout=max(0.001, deadline - time.monotonic()))
                )
            except queue.Empty as error:
                raise RuntimeError(f"MCP response timed out for {method}") from error
            if response.get("id") == request_id:
                return response
        raise RuntimeError(f"MCP response timed out for {method}")

    def initialize(self) -> None:
        response = self.request(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "mesen-live-test", "version": "1"},
            },
        )
        if "error" in response:
            raise RuntimeError(f"MCP initialize failed: {response}")
        self.notify("notifications/initialized", {})

    def tool(self, name: str, arguments: dict, timeout: float = 90) -> dict | list:
        response = self.request(
            "tools/call", {"name": name, "arguments": arguments}, timeout=timeout
        )
        result = response.get("result", {})
        if "error" in response or result.get("isError"):
            raise RuntimeError(f"MCP {name} failed: {response}")
        structured = tool_payload(result)
        if not isinstance(structured, (dict, list)):
            raise RuntimeError(f"MCP {name} returned no structured content: {response}")
        return structured

    def close(self, *, abrupt: bool = False) -> None:
        """Close this controller and its streams, optionally simulating process loss."""
        expected = 0
        already_exited = abrupt and self.process.poll() is not None
        if abrupt and not already_exited:
            self.process.kill()
            expected = -signal.SIGKILL if os.name == "posix" else 1
        if self.process.stdin is not None:
            self.process.stdin.close()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.reader.join(timeout=2)
        waiting_for_eof = self.reader.is_alive()
        error = ""
        try:
            if self.process.returncode != expected:
                if self.stderr_log:
                    self.stderr_log.seek(0)
                    error = self.stderr_log.read()[-8192:]
                elif self.process.stderr and not waiting_for_eof:
                    error = self.process.stderr.read()[-8192:]
        finally:
            for stream in (self.process.stderr, self.stderr_log):
                if stream:
                    stream.close()
        if self.process.returncode != expected:
            raise RuntimeError(f"MCP process exited with {self.process.returncode}: {error}")
        if waiting_for_eof:
            raise RuntimeError("MCP stdout remained open after the controller exited")
        if already_exited:
            raise RuntimeError("MCP process exited before the requested interruption")

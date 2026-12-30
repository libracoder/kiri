"""kiri box from Python: isolated agent sandboxes on macOS, Linux, and Windows.

No dependencies. Boxes are made and removed with the ``kiri`` command;
on macOS and Linux, commands go straight to the box's own Unix socket (sub-ms
overhead), and on Windows they route automatically through ``kiri box`` (WSL 2).

    from kiri_box import Box

    with Box.create(allow_hosts=["pypi.org", "files.pythonhosted.org"]) as box:
        r = box.exec("python3", "-c", "print(1 + 1)")
        print(r.stdout)            # "2\\n"
        box.write_file("/work/a.txt", b"hello")
        print(box.read_file("/work/a.txt"))

Set ``KIRI`` to the kiri binary when it is not on PATH.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
from dataclasses import dataclass, field
from typing import Iterable, Mapping, Sequence

__all__ = ["Box", "Result", "KiriBoxError", "boxes", "kiri_path"]
__version__ = "0.1.0"


class KiriBoxError(RuntimeError):
    """kiri or the box said no."""


@dataclass
class Result:
    """How a command ended, and what it printed."""

    code: int
    stdout: str = ""
    stderr: str = ""
    stdout_bytes: bytes = field(default=b"", repr=False)
    stderr_bytes: bytes = field(default=b"", repr=False)

    @property
    def ok(self) -> bool:
        return self.code == 0

    def check(self) -> "Result":
        if self.code != 0:
            raise KiriBoxError(f"exited {self.code}: {self.stderr.strip()}")
        return self


def kiri_path() -> str:
    path = os.environ.get("KIRI") or shutil.which("kiri")
    if not path:
        raise KiriBoxError("kiri is not on PATH (set KIRI to the binary)")
    return path


def _use_cli_transport() -> bool:
    return sys.platform == "win32" or not hasattr(socket, "AF_UNIX")


def _kiri(*args: str, env: Mapping[str, str] | None = None) -> str:
    p = subprocess.run([kiri_path(), "box", *args], capture_output=True, text=True, env=env)
    if p.returncode != 0:
        raise KiriBoxError(p.stderr.strip().removeprefix("kiri: ") or f"kiri box {args[0]} failed")
    return p.stdout


def _kiri_exec_cli(
    box_name: str,
    argv: Sequence[str],
    *,
    env: Mapping[str, str] | None = None,
    cwd: str | None = None,
    user: str | None = None,
    stdin: bytes | None = None,
    timeout: float | None = None,
    detach: bool = False,
) -> Result:
    args: list[str] = ["exec"]
    if detach:
        args.append("-d")
    elif stdin is not None:
        args.append("-i")
    for k, v in (env or {}).items():
        args += ["-e", f"{k}={v}"]
    if cwd:
        args += ["-w", cwd]
    if user:
        args += ["-u", user]
    if timeout:
        secs = max(1, int(timeout) if timeout == int(timeout) else int(timeout) + 1)
        args += ["--timeout", f"{secs}s"]
    args.append(box_name)
    args.extend(argv)
    p = subprocess.run(
        [kiri_path(), "box", *args],
        input=stdin if not detach else None,
        capture_output=True,
    )
    return Result(
        p.returncode,
        p.stdout.decode(errors="replace"),
        p.stderr.decode(errors="replace"),
        p.stdout,
        p.stderr,
    )


# The box socket: one JSON request line, then frames of kind u8, length u32
# little-endian, payload. From the box: o stdout, e stderr, x exit (i32), ! error.
# To it: i stdin, c close stdin.

def _frame(kind: bytes, data: bytes) -> bytes:
    return kind + struct.pack("<I", len(data)) + data


def _read_exact(s: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise KiriBoxError("the box stopped")
        buf += chunk
    return bytes(buf)


def _read_frame(s: socket.socket) -> tuple[int, bytes]:
    head = _read_exact(s, 5)
    n = struct.unpack("<I", head[1:])[0]
    return head[0], _read_exact(s, n) if n else b""


class Box:
    """One box. Make it with :meth:`create`, or attach to one with :meth:`get`."""

    def __init__(self, name: str):
        self.name = name
        self._sock: str | None = None

    # --- making and finding boxes ---------------------------------------------------------

    @classmethod
    def create(
        cls,
        name: str | None = None,
        *,
        image: str | None = None,
        cpus: int | None = None,
        memory_mib: int | None = None,
        env: Mapping[str, str] | None = None,
        workdir: str | None = None,
        user: str | None = None,
        hostname: str | None = None,
        labels: Mapping[str, str] | None = None,
        idle_timeout: str | None = None,
        max_duration: str | None = None,
        mounts: Iterable[str] = (),
        volumes: Iterable[str] = (),
        from_snapshot: str | None = None,
        allow_hosts: Iterable[str] = (),
        secrets: Mapping[str, tuple[str, Sequence[str]]] | None = None,
        ports: Iterable[str] = (),
        replace: bool = False,
    ) -> "Box":
        """Starts a box (from the pool when one fits) and returns it.

        ``mounts``: ``"HOST:/BOX[:rw]"``. ``volumes``: ``"NAME:/BOX"``.
        ``allow_hosts``: hosts it may reach (none by default).
        ``secrets``: ``{"NAME": ("real value", ["api.example.com"])}``; the box
        sees a placeholder in ``$NAME``, and only those hosts get the value.
        ``ports``: ``"HOST_PORT:BOX_PORT"`` on this host's 127.0.0.1.
        """
        args: list[str] = []
        opt = lambda flag, v: args.extend([flag, str(v)]) if v is not None else None
        opt("--name", name)
        opt("--image", image)
        opt("--cpus", cpus)
        opt("--memory", memory_mib)
        opt("--workdir", workdir)
        opt("--user", user)
        opt("--hostname", hostname)
        opt("--idle-timeout", idle_timeout)
        opt("--max-duration", max_duration)
        opt("--from", from_snapshot)
        for k, v in (env or {}).items():
            args += ["--env", f"{k}={v}"]
        for k, v in (labels or {}).items():
            args += ["--label", f"{k}={v}"]
        for m in mounts:
            args += ["--mount", m]
        for v in volumes:
            args += ["--volume", v]
        for h in allow_hosts:
            args += ["--allow-host", h]
        for p in ports:
            args += ["--publish", p]
        child_env = None
        if secrets:
            # The value travels to kiri in its environment, never on a command line.
            child_env = dict(os.environ)
            for i, (n, (value, hosts)) in enumerate(secrets.items()):
                var = f"KIRI_BOX_SECRET_{i}"
                child_env[var] = value
                args += ["--secret", f"{n}={var}@{','.join(hosts)}"]
        if replace:
            args.append("--replace")
        return cls(_kiri("create", *args, env=child_env).strip())

    @classmethod
    def get(cls, name: str) -> "Box":
        box = cls(name)
        box.inspect()
        return box

    def __enter__(self) -> "Box":
        return self

    def __exit__(self, *exc) -> None:
        self.remove()

    def __repr__(self) -> str:
        return f"Box({self.name!r})"

    # --- the socket -----------------------------------------------------------------------

    def _connect(self) -> socket.socket:
        if self._sock is None:
            self._sock = os.path.join(self.inspect()["dir"], "sock")
        s = socket.socket(socket.AF_UNIX)
        try:
            s.connect(self._sock)
        except OSError as e:
            s.close()
            self._sock = None
            raise KiriBoxError(f"{self.name} is not running") from e
        return s

    def _call(self, req: dict, stdin: bytes | None = None) -> Result:
        s = self._connect()
        try:
            s.sendall((json.dumps(req) + "\n").encode())
            if stdin is not None:
                for i in range(0, len(stdin), 1 << 16):
                    s.sendall(_frame(b"i", stdin[i:i + (1 << 16)]))
                s.sendall(_frame(b"c", b""))
            out, err = bytearray(), bytearray()
            while True:
                kind, data = _read_frame(s)
                if kind == ord("o"):
                    out += data
                elif kind == ord("e"):
                    err += data
                elif kind == ord("x"):
                    code = struct.unpack("<i", data)[0]
                    return Result(code, out.decode(errors="replace"), err.decode(errors="replace"), bytes(out), bytes(err))
                elif kind == ord("!"):
                    raise KiriBoxError(data.decode(errors="replace"))
        finally:
            s.close()

    # --- commands -------------------------------------------------------------------------

    def exec(
        self,
        *argv: str,
        env: Mapping[str, str] | None = None,
        cwd: str | None = None,
        user: str | None = None,
        stdin: bytes | str | None = None,
        timeout: float | None = None,
    ) -> Result:
        """Runs a command and waits for it. ``timeout`` in seconds kills it."""
        if len(argv) == 1 and isinstance(argv[0], (list, tuple)):
            argv = tuple(argv[0])
        data = stdin.encode() if isinstance(stdin, str) else stdin
        if _use_cli_transport():
            return _kiri_exec_cli(
                self.name,
                list(argv),
                env=env,
                cwd=cwd,
                user=user,
                stdin=data,
                timeout=timeout,
            )
        req = {"op": "exec", "argv": list(argv), "env": [f"{k}={v}" for k, v in (env or {}).items()], "cwd": cwd or "", "user": user or ""}
        if timeout:
            req["timeout_ms"] = int(timeout * 1000)
        if data is not None:
            req["stdin"] = True
        return self._call(req, data)

    def sh(self, script: str, **kw) -> Result:
        """``sh -c script``."""
        return self.exec("sh", "-c", script, **kw)

    def start_job(self, *argv: str, env: Mapping[str, str] | None = None, cwd: str | None = None) -> str:
        """Runs a command in the background; returns its job id."""
        if _use_cli_transport():
            return _kiri_exec_cli(self.name, list(argv), env=env, cwd=cwd, detach=True).check().stdout.strip()
        req = {"op": "exec", "argv": list(argv), "detach": True, "env": [f"{k}={v}" for k, v in (env or {}).items()], "cwd": cwd or ""}
        return self._call(req).check().stdout.strip()

    def jobs(self) -> list[dict]:
        if _use_cli_transport():
            return json.loads(_kiri("jobs", "--json", self.name) or "[]")
        return json.loads(self._call({"op": "jobs"}).stdout or "[]")

    def kill(self, job: str, signal: int = 15) -> None:
        if _use_cli_transport():
            _kiri("kill", "-s", str(signal), self.name, job)
            return
        self._call({"op": "kill", "job": job, "signal": signal}).check()

    # --- files ----------------------------------------------------------------------------

    def write_file(self, path: str, data: bytes | str, mode: str | None = None) -> None:
        """Writes a file in the box, making its folder."""
        script = 'mkdir -p "$(dirname "$1")" && cat > "$1"' + (' && chmod "$2" "$1"' if mode else "")
        argv = ["sh", "-c", script, "sh", path] + ([mode] if mode else [])
        self.exec(*argv, stdin=data.encode() if isinstance(data, str) else data).check()

    def read_file(self, path: str) -> bytes:
        r = self.exec("cat", path)
        if r.code != 0:
            raise FileNotFoundError(f"{self.name}:{path}: {r.stderr.strip()}")
        return r.stdout_bytes

    def copy_in(self, host_path: str, box_path: str) -> None:
        _kiri("cp", host_path, f"{self.name}:{box_path}")

    def copy_out(self, box_path: str, host_path: str) -> None:
        _kiri("cp", f"{self.name}:{box_path}", host_path)

    # --- the box itself -------------------------------------------------------------------

    def inspect(self) -> dict:
        return json.loads(_kiri("inspect", self.name))

    def ping(self) -> float:
        """Round trip to the box's VM, in ms."""
        if _use_cli_transport():
            out = _kiri("ping", self.name).strip()
            m = re.search(r"([0-9]+(?:\.[0-9]+)?)\s*ms", out)
            if not m:
                raise KiriBoxError(f"unexpected ping output: {out!r}")
            return float(m.group(1))
        return float(self._call({"op": "ping"}).check().stdout.strip())

    def stats(self) -> dict:
        if _use_cli_transport():
            return json.loads(_kiri("stats", self.name))
        return json.loads(self._call({"op": "stats"}).check().stdout)

    def touch(self) -> None:
        if _use_cli_transport():
            _kiri("touch", self.name)
            return
        self._call({"op": "touch"}).check()

    def pause(self) -> None:
        if _use_cli_transport():
            _kiri("pause", self.name)
            return
        self._call({"op": "pause"}).check()

    def resume(self) -> None:
        if _use_cli_transport():
            _kiri("resume", self.name)
            return
        self._call({"op": "resume"}).check()

    def publish(self, spec: str) -> None:
        """``"HOST_PORT:BOX_PORT"``: reach a port in the box from this host."""
        _kiri("port", self.name, spec)

    def snapshot(self, name: str) -> str:
        """Saves the box's files as a snapshot; ``Box.create(from_snapshot=name)`` starts from it."""
        return _kiri("snapshot", "create", self.name, name).strip()

    def fork(self, name: str) -> "Box":
        """A new box with this one's settings and a copy of its files."""
        return Box(_kiri("fork", self.name, name).strip())

    def stop(self) -> None:
        """Powers it off, keeping its files; :meth:`start` boots it again."""
        _kiri("stop", self.name)
        self._sock = None

    def start(self) -> None:
        _kiri("start", self.name)

    def remove(self) -> None:
        try:
            _kiri("remove", self.name)
        except KiriBoxError as e:
            msg = str(e).lower()
            if "no box" not in msg and "not found" not in msg:
                raise
        finally:
            self._sock = None


def boxes(label: str | None = None) -> list[dict]:
    """Every box, as ``kiri box ls --json`` lists them."""
    out = _kiri("ls", "--json", *(["--label", label] if label else []))
    return json.loads(out or "[]")

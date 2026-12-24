"""Client for the ZMC command interface (doc/SPEC-zmc-cmd-toolkit.md §3).

Pure Python, standard library only. Commands are generated from the
instance's self-description, so new commands work without updating this
module::

    import zmc
    z = zmc.connect()
    z.Cd("/tmp")
    for path in z.Get("selected"):
        print(path)
    z.git_modified()          # user command "git-modified"

Errors are exceptions: CommandError, BadRequest, Busy, VersionMismatch,
NoInstance.
"""

import os
import re as _re
import socket as _socket

__all__ = [
    "connect", "call", "Client", "ZMCError", "CommandError", "BadRequest",
    "Busy", "VersionMismatch", "NoInstance",
]

VERSION = "zmc/1"


class ZMCError(Exception):
    """Base class for all errors of this module."""


class CommandError(ZMCError):
    """Status 1: the command failed."""


class BadRequest(ZMCError):
    """Status 2: unknown command or wrong arguments."""


class Busy(ZMCError):
    """Status 3: a dialog is open in ZMC."""


class VersionMismatch(ZMCError):
    """Status 4: the instance speaks another protocol version."""


class NoInstance(ZMCError):
    """No running ZMC, or the connection failed."""


_STATUS = {1: CommandError, 2: BadRequest, 3: Busy, 4: VersionMismatch}


_ADDRESS = _re.compile(r"[A-Za-z][A-Za-z0-9+.-]*://")


def _is_address(arg):
    # Адреса місця — схема на самому початку (`sftp://…`, `ops://…`);
    # `://` усередині, як URL у рядку виводу `grep -n`, — ні (R-142).
    return _ADDRESS.match(arg) is not None


def _socket_dir():
    base = os.environ.get("ZMC_TMPDIR")
    if not base or not os.path.isabs(base):
        base = "/tmp/zmc-%d" % os.getuid()
    return os.path.join(base, "cmd")


def _live_sockets():
    directory = _socket_dir()
    try:
        names = sorted(os.listdir(directory))
    except OSError:
        return []
    live = []
    for name in names:
        # Сокет сесії Opsbox — `<pid>-<сесія>.sock`.
        pid = name[:-5].split("-")[0]
        if not name.endswith(".sock") or not pid.isdigit():
            continue
        # Живий — процес є і сокет приймає з'єднання (CI-3.4): pid міг
        # дістатися іншому процесу.
        path = os.path.join(directory, name)
        if os.path.exists("/proc/" + pid) and _accepts(path):
            live.append(path)
    return live


def _accepts(path):
    try:
        with _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM) as sock:
            sock.connect(path)
        return True
    except OSError:
        return False


def _instance_dir(path):
    try:
        status, _, items = _exchange(path, "Get", ["dir"])
    except ZMCError:
        return ""
    return items[0] if status == 0 and items else ""


def _choose_socket(path=None):
    if path:
        return os.fspath(path)
    env = os.environ.get("ZMC_SOCKET")
    if env:
        return env
    live = _live_sockets()
    if len(live) == 1:
        return live[0]
    if not live:
        raise NoInstance("no running ZMC")
    # Як zmc-cmd (TI-1.1): сокет (у ньому pid) і каталог активної панелі.
    raise NoInstance(
        "several ZMC instances are running; choose one with socket=:"
        + "".join("\n  %s  %s" % (path, _instance_dir(path)) for path in live)
    )


def _exchange(path, command, args, data=None):
    frame = bytearray()
    for item in [VERSION, command] + list(args):
        encoded = item.encode("utf-8")
        if b"\0" in encoded:
            raise BadRequest("arguments may not contain NUL")
        frame += encoded + b"\0"
    frame += b"\0"
    if data is not None:
        frame += data
    try:
        with _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM) as sock:
            sock.connect(path)
            sock.sendall(bytes(frame))
            sock.shutdown(_socket.SHUT_WR)
            chunks = []
            while True:
                chunk = sock.recv(65536)
                if not chunk:
                    break
                chunks.append(chunk)
    except OSError as err:
        raise NoInstance("%s: %s" % (path, err)) from None
    reply = b"".join(chunks)
    head, sep, rest = reply.partition(b"\n")
    status, _, message = head.decode("utf-8", "replace").partition(" ")
    if not sep or not status.isdigit():
        raise ZMCError("malformed response")
    items = rest.split(b"\0") if rest else [b""]
    # Кожен елемент закінчується NUL; хвіст без NUL — зіпсована відповідь.
    if items.pop() != b"":
        raise ZMCError("malformed response")
    return int(status), message, [i.decode("utf-8", "replace") for i in items]


class Client:
    """Connection to one ZMC instance. Every call opens its own socket
    connection, so the client is cheap to keep around."""

    def __init__(self, socket=None):
        self.socket = _choose_socket(socket)
        self._types = {}
        for line in self._call("CommandList", []):
            fields = line.split("\t")
            if len(fields) < 2:
                continue
            args = [a.split(":", 1) for a in fields[1].split(",") if a]
            self._types[fields[0]] = [t.rstrip("?") for _, t in args]

    def _call(self, name, args, data=None):
        status, message, items = _exchange(self.socket, name, args, data)
        if status:
            raise _STATUS.get(status, ZMCError)(message or "status %d" % status)
        return items

    def commands(self):
        """Names of all commands of the instance."""
        return sorted(self._types)

    def call(self, name, *args, data=None):
        """Call a command; returns the result lines."""
        types = self._types.get(name, [])
        values = []
        for index, arg in enumerate(args):
            kind = types[index] if index < len(types) else (types[-1] if types else "")
            if kind in ("path", "location", "paths"):
                arg = os.fspath(arg)
                # Адреса (`sftp://…`, `ops://…`) — місце, а не ім'я в
                # каталозі: як є, як у zmc-cmd (TK-1.2).
                if not arg.startswith("/") and not _is_address(arg):
                    arg = os.path.join(os.getcwd(), arg)
            if kind == "data" and data is None:
                data = arg
                continue
            values.append(str(arg))
        if "data" in types and data is None:
            data = b""
        if isinstance(data, str):
            data = data.encode("utf-8")
        return self._call(name, values, data)

    def __getattr__(self, attribute):
        name = attribute
        if name not in self._types:
            name = attribute.replace("_", "-")
        if name not in self._types:
            raise AttributeError(attribute)
        return lambda *args, data=None: self.call(name, *args, data=data)


_default = None


def connect(socket=None):
    """Connect to an instance: the given socket, $ZMC_SOCKET, or the only
    running one."""
    return Client(socket)


def call(name, *args, data=None):
    """Call a command on the default instance."""
    global _default
    if _default is None:
        _default = Client()
    return _default.call(name, *args, data=data)

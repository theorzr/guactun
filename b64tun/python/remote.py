#!/usr/bin/env python3
"""Remote end of the b64tun tunnel: turns text messages into real sockets.

Reads messages from the OS clipboard and writes replies to it, both ends meeting through
whatever syncs it with the other side (such as guactun's tunnel mode). The protocol is
described in src/message.rs. Needs no privileges and no network configuration, besides a
clipboard tool: `wl-copy`/`wl-paste` under Wayland, `xclip` or `xsel` under X11; `clipnotify`,
if there too, is used to read the clipboard right as it changes, rather than on a timer.
Every TCP flow runs in its own asyncio task, so a slow connect or a slow peer on one
flow never delays the others.
"""
import asyncio, base64, os, re, shutil, socket, struct, sys

CHUNK = 600
ICMP_TIMEOUT = 5
# How often the clipboard is read for new messages, and pending replies are written to it.
POLL_EVERY = 0.2

tcp = {}     # flow id -> queue of (op, data) for that flow's task
socks = {}   # flow id -> UDP or ICMP socket
tasks = set()

# The replies waiting for the next write to the clipboard.
outbox = []


def b64(data):
    return base64.b64encode(data).decode()


def emit(*parts):
    outbox.append("@" + " ".join(map(str, parts)))


async def tcp_flow(i, host, port, queue):
    try:
        reader, writer = await asyncio.wait_for(asyncio.open_connection(host, port), 5)
    except (OSError, asyncio.TimeoutError) as e:
        tcp.pop(i, None)
        emit("E", i, (str(e) or "timeout").replace(" ", "_"))
        return

    async def from_peer():
        try:
            while data := await reader.read(CHUNK):
                emit("D", i, b64(data))
        except OSError:
            pass
        emit("X", i)
        queue.put_nowait(("X", b""))

    pump = asyncio.create_task(from_peer())
    try:
        while (op := await queue.get())[0] != "X":
            if op[0] == "D":
                writer.write(op[1])
                await writer.drain()
            else:
                writer.write_eof()
    except OSError:
        pass
    finally:
        pump.cancel()
        writer.close()
        tcp.pop(i, None)


def spawn(coro):
    task = asyncio.create_task(coro)
    tasks.add(task)
    task.add_done_callback(tasks.discard)


def drop(i):
    if s := socks.pop(i, None):
        asyncio.get_running_loop().remove_reader(s)
        s.close()


def on_datagram(i, kind, s):
    try:
        data = s.recv(65535)
    except OSError:
        return drop(i)
    if kind == "udp":
        emit("R", i, b64(data))
    else:
        emit("Q", i, b64(data[8:]))
        drop(i)


def add_socket(i, kind, s):
    s.setblocking(False)
    socks[i] = s
    asyncio.get_running_loop().add_reader(s, on_datagram, i, kind, s)


def icmp_checksum(data):
    data += b"\0" * (len(data) % 2)
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def handle(line):
    kind, i, *rest = line.split(" ", 2)
    kind, i = kind[1:], int(i)
    arg = rest[0].strip() if rest else ""
    if kind == "C":
        host, port = arg.split()
        tcp[i] = queue = asyncio.Queue()
        spawn(tcp_flow(i, host, int(port), queue))
    elif kind == "D" and i in tcp:
        tcp[i].put_nowait(("D", base64.b64decode(arg)))
    elif kind in ("H", "X") and i in tcp:
        tcp[i].put_nowait((kind, b""))
    elif kind == "X":
        drop(i)
    elif kind == "U":
        host, port, data = arg.split(" ", 2)
        if i not in socks:
            add_socket(i, "udp", socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
        socks[i].sendto(base64.b64decode(data), (host, int(port)))
    elif kind == "P":
        host, data = arg.split()
        try:
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM, socket.IPPROTO_ICMP)
        except PermissionError:
            return
        payload = base64.b64decode(data)
        head = struct.pack("!BBHHH", 8, 0, 0, 0, 1)
        head = struct.pack("!BBHHH", 8, 0, icmp_checksum(head + payload), 0, 1)
        add_socket(i, "icmp", s)
        s.sendto(head + payload, (host, 0))
        asyncio.get_running_loop().call_later(ICMP_TIMEOUT, drop, i)


def clipboard_commands():
    """The commands to read and to write the clipboard, for whichever tool is there, and how
    to be told of a change: `("wayland", command)` for a `wl-paste --watch` left running,
    `("clipnotify", command)` for a command that exits once a change happens, or `None` to
    fall back to reading the clipboard every `POLL_EVERY`."""

    if os.environ.get("WAYLAND_DISPLAY") and shutil.which("wl-paste") and shutil.which("wl-copy"):
        get = ["wl-paste", "--no-newline"]
        watch = ("wayland", ["wl-paste", "--watch", "sh", "-c", "cat >/dev/null; echo"])
        return get, ["wl-copy"], watch

    if shutil.which("xclip"):
        get = ["xclip", "-selection", "clipboard", "-o"]
        watch = ("clipnotify", ["clipnotify"]) if shutil.which("clipnotify") else None
        return get, ["xclip", "-selection", "clipboard"], watch

    if shutil.which("xsel"):
        get = ["xsel", "--clipboard", "--output"]
        watch = ("clipnotify", ["clipnotify"]) if shutil.which("clipnotify") else None
        return get, ["xsel", "--clipboard", "--input"], watch

    sys.exit("remote: no clipboard tool found (need wl-clipboard, xclip or xsel)")


async def read_clipboard(get_command):
    process = await asyncio.create_subprocess_exec(
        *get_command, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
    )
    out, _ = await process.communicate()
    return out.decode(errors="replace")


async def write_clipboard(set_command, text):
    process = await asyncio.create_subprocess_exec(
        *set_command, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.DEVNULL,
    )
    await process.communicate(text.encode())


async def changes(watch):
    """Yield once whenever the clipboard changes, forever, or every `POLL_EVERY` without a
    `watch`."""

    if watch is None:
        while True:
            await asyncio.sleep(POLL_EVERY)
            yield
        return

    kind, command = watch

    if kind == "wayland":
        # Left running: a line comes on its stdout each time `wl-paste --watch` triggers it.
        watcher = await asyncio.create_subprocess_exec(
            *command, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
        )
        while await watcher.stdout.readline():
            yield
        return

    # clipnotify: exits once a change happens, so it is started again after every one.
    while True:
        watcher = await asyncio.create_subprocess_exec(
            *command, stdout=asyncio.subprocess.DEVNULL, stderr=asyncio.subprocess.DEVNULL,
        )
        if await watcher.wait() != 0:
            return
        yield


async def poll_incoming(get_command, watch, written):
    """Read the clipboard on every change, and handle the messages of what is new there: not
    what was last read, and not our own last reply, which would otherwise be read back as if
    it were new."""

    seen = None

    async for _ in changes(watch):

        text = await read_clipboard(get_command)

        if text != seen and text != written[0]:
            seen = text
            for line in re.split(r"[\r\n]", text):
                line = line.strip()
                if "@" in line:
                    try:
                        handle(line[line.index("@"):])
                    except (OSError, ValueError) as e:
                        print(f"remote: {e}", file=sys.stderr)


async def flush_outgoing(set_command, written):
    """Write what is waiting in `outbox` to the clipboard, as one block of lines."""

    while True:

        await asyncio.sleep(POLL_EVERY)

        if outbox:
            text = "\n".join(outbox) + "\n"
            outbox.clear()
            written[0] = text
            await write_clipboard(set_command, text)


async def main():
    get_command, set_command, watch = clipboard_commands()
    written = [None]  # in a list, so poll_incoming sees flush_outgoing's updates
    await asyncio.gather(
        poll_incoming(get_command, watch, written),
        flush_outgoing(set_command, written),
    )


if __name__ == "__main__":
    asyncio.run(main())

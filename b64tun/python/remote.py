#!/usr/bin/env python3
"""Remote end of the b64tun tunnel: turns text messages into real sockets.

Reads messages from stdin and writes replies to stdout, one per line. The protocol is
described in src/message.rs. Needs no privileges and no network configuration.
Every TCP flow runs in its own asyncio task, so a slow connect or a slow peer on one
flow never delays the others.
"""
import asyncio, base64, os, re, socket, struct, sys

CHUNK = 600
ICMP_TIMEOUT = 5

tcp = {}     # flow id -> queue of (op, data) for that flow's task
socks = {}   # flow id -> UDP or ICMP socket
tasks = set()


def b64(data):
    return base64.b64encode(data).decode()


def emit(*parts):
    sys.stdout.write("@" + " ".join(map(str, parts)) + "\n")
    sys.stdout.flush()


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


async def main():
    if os.isatty(0):
        import termios
        raw = termios.tcgetattr(0)
        raw[3] &= ~(termios.ECHO | termios.ICANON)
        raw[0] &= ~(termios.ICRNL | termios.INLCR | termios.IGNCR)
        termios.tcsetattr(0, termios.TCSANOW, raw)

    loop = asyncio.get_running_loop()
    eof = asyncio.Event()
    buf = b""

    def on_stdin():
        nonlocal buf
        data = os.read(0, 65536)
        if not data:
            return eof.set()
        *lines, buf = re.split(rb"[\r\n]", buf + data)
        for line in lines:
            line = line.decode(errors="replace").strip()
            if "@" in line:
                try:
                    handle(line[line.index("@"):])
                except (OSError, ValueError) as e:
                    print(f"remote: {e}", file=sys.stderr)

    loop.add_reader(0, on_stdin)
    await eof.wait()


if __name__ == "__main__":
    asyncio.run(main())

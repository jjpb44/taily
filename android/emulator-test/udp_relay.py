#!/usr/bin/env python3
"""UDP relay for emulator E2E: 10.0.2.15:PORT (host alias) -> 127.0.0.1:PORT (adb emu redir)."""
import select
import socket
import sys

listen_ip, listen_port, fwd_port = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
front = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
front.bind((listen_ip, listen_port))
back = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
back.connect(("127.0.0.1", fwd_port))
client = None
idle = 0
while idle < 50:
    r, _, _ = select.select([front, back], [], [], 0.1)
    if not r:
        idle += 1
        continue
    idle = 0
    for s in r:
        data, addr = s.recvfrom(65535)
        if s is front:
            client = addr
            back.send(data)
        elif client is not None:
            front.sendto(data, client)

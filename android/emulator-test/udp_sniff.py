import socket, struct, time, collections
s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.ntohs(3))
s.settimeout(0.2)
end = time.time() + 4
cnt = collections.Counter()
while time.time() < end:
    try:
        pkt = s.recv(65535)
    except socket.timeout:
        continue
    if len(pkt) < 34:
        continue
    eth = pkt[12:14]
    if eth == b'\x08\x00':
        ihl = (pkt[14] & 0x0f) * 4
        proto = pkt[14 + 9]
        if proto == 17 and len(pkt) >= 14 + ihl + 8:
            src = socket.inet_ntoa(pkt[14 + 12:14 + 16])
            dst = socket.inet_ntoa(pkt[14 + 16:14 + 20])
            sport, dport = struct.unpack('!HH', pkt[14 + ihl:14 + ihl + 4])
            ln = struct.unpack('!H', pkt[14 + 4:14 + 6])[0]
            cnt[(src, sport, dst, dport, ln)] += 1
for k, v in cnt.most_common(40):
    print(v, k)

# ADR-001: Protocol wire format

Status: accepted (P1)

## Context
Taily forks TailRemote. Upstream browsers speak a 1-byte-opcode binary framing
over WebRTC data channels (`upstream/web/input-sender.js`). Taily aims for a
zero-bloat Rust core and a future binary codec, but should stay interop-capable
with upstream hosts/viewers.

## Decision
- **Shared opcodes mirror upstream byte-for-byte** (little-endian fields):
  client→host `0x01` mouse-move, `0x02/0x03` mouse-down/up, `0x04` wheel,
  `0x05/0x06` key-down/up, `0x07` text, `0x08` magnify; host→client `0x10`
  cursor-embedded, `0x11` cursor-shape, `0x12` clipboard-text, `0x13`
  clipboard-file, `0x14` sas-result, `0x15` clipboard-rich, `0x16`
  host-update-state.
- **Taily extension opcodes `0x20+`** are reserved for the fork, starting with
  TV D-pad: `0x20` dpad-dir, `0x21` dpad-select. These are intentionally
  upstream-incompatible.
- **postcard** is planned for phase 2 as the structured control-plane codec
  once the message set stabilizes; JSON + this binary framing suffice in P1.
- Known deviation: upstream sends key events as a UTF-8 `KeyboardEvent.code`
  string; Taily's `InputEvent::Key` carries a `u32` key code in the same
  length-prefixed field (4 LE bytes).

## Consequences
- Taily can speak to an upstream host for shared events without translation.
- Opcode space collision risk with upstream is limited to `0x20+`; upstream
  currently uses only `0x00..0x16`.

## Signaling transport and TLS (P4)

- **Plain HTTP/1.1 in-process, std only.** `HttpSignaling` is a minimal
  `std::net::TcpStream` client (`POST <base>/api/offer`, `Content-Length`,
  JSON `{sdp}` → `{sessionID?, sdp}`). `reqwest`/hyper/rustls are gone from
  the tree.
- **TLS is terminated at the edge**, never in-process: signaling runs over LAN
  plain HTTP or through `tailscale serve` (which terminates HTTPS and proxies
  to the host's plain HTTP port — the same deployment model upstream
  TailRemote uses). Caddy or any external tunnel works identically. Passing
  an `https://` URL to `HttpSignaling` returns
  `SignalingError::TlsUnsupported` advising tailscale serve/Caddy/a tunnel.
- **Crypto dependency diet.** str0m uses its `rust-crypto` backend
  (RustCrypto: DTLS via dimpl + SRTP/SHA). Upstream `str0m-rust-crypto 0.7`
  enables dimpl's `rcgen` feature which forces `aws-lc-rs`; Taily vendors a
  one-crate patch (`vendor/str0m-rust-crypto`) that builds the self-signed
  DTLS certificate with rcgen's `ring` provider instead. `ring` is the only
  C crypto dependency; `cargo tree | grep -iE 'openssl|aws-lc'` is empty.

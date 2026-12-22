#!/usr/bin/env bash
# Host-side E2E helper: run a controller command against the emulator host.
# Emulator user-mode networking cannot be dialed from the host directly, so:
#   - signaling: socat TCP proxy on the host LAN IP -> adb forward 127.0.0.1:18080
#     (controller signaling URL uses the LAN IP so its ICE candidate is 192.168.2.9)
#   - media UDP: the guest's ephemeral ICE port is discovered via /proc/net/udp,
#     `adb emu redir add udp:P:P` bridges host 127.0.0.1:P -> guest 10.0.2.15:P,
#     and udp_relay.py exposes it on host 10.0.2.15:P (a loopback alias) so the
#     host candidate 10.0.2.15:P in the answer SDP is reachable from the host.
#
# usage: run_session.sh <logfile> <command...>
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HERE="$ROOT/android/emulator-test"
ADB="$HOME/.local/share/android-sdk/platform-tools/adb"
LAN_IP=192.168.2.9
PROXY_PORT=18081

LOG="$1"; shift

# ensure loopback alias for the emulator guest IP (idempotent)
ip addr show lo | grep -q '10\.0\.2\.15' || sudo -n ip addr add 10.0.2.15/32 dev lo

# TCP signaling proxy (bind LAN IP)
if ! ss -tln | grep -q ":$PROXY_PORT "; then
  socat TCP-LISTEN:$PROXY_PORT,bind=$LAN_IP,reuseaddr,fork TCP:127.0.0.1:18080 >/dev/null 2>&1 &
  sleep 0.3
fi

BASE="$($ADB shell cat /proc/net/udp | awk '$2 ~ /^0F02000A:/ {print $2}' | cut -d: -f2 | tr '\n' ' ')"
"$@" > "$LOG" 2>&1 &
CMD_PID=$!

NEW=""
for _ in $(seq 1 150); do
  for p in $($ADB shell cat /proc/net/udp | awk '$2 ~ /^0F02000A:/ {print $2}' | cut -d: -f2); do
    case " $BASE " in
      *" $p "*) ;;
      *) NEW="$p"; break 2 ;;
    esac
  done
  sleep 0.1
done

RELAY_PID=""
if [ -n "$NEW" ]; then
  DEC=$((16#$NEW))
  echo "udp port $DEC" >&2
  "$ADB" emu redir add udp:$DEC:$DEC >/dev/null 2>&1 || true
  python3 "$HERE/udp_relay.py" 10.0.2.15 "$DEC" "$DEC" &
  RELAY_PID=$!
fi

wait "$CMD_PID"
RC=$?
[ -n "$RELAY_PID" ] && wait "$RELAY_PID" 2>/dev/null
exit $RC

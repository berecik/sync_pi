#!/bin/bash
# Three isolated network namespaces on one Linux host, no root needed:
#
#   a ──(10.1.0.0/24)── b ──(10.2.0.0/24)── c        a and c cannot reach each other
#
# Usage: unshare -Urnm ./netlab.sh SECS "A args" "B args" "C args" [hook]
#   args are passed to zgate (e.g. '--cfg mode="router"'); hook is a shell
#   snippet run in the lab 8 s after start (e.g. taking a link down).
set -e
Z=${LAB_BIN:-$(dirname "$0")/../target/release/zgate}
SECS=$1; A=$2; B=$3; C=$4; HOOK=$5
mount -t tmpfs none /run; mkdir -p /run/netns
for n in a b c; do ip netns add $n; ip -n $n link set lo up; done
ip link add ab0 netns a type veth peer name ab1 netns b
ip link add bc0 netns b type veth peer name bc1 netns c
ip -n a addr add 10.1.0.1/24 dev ab0; ip -n b addr add 10.1.0.2/24 dev ab1
ip -n b addr add 10.2.0.2/24 dev bc0; ip -n c addr add 10.2.0.3/24 dev bc1
for l in a:ab0 b:ab1 b:bc0 c:bc1; do ip -n ${l%:*} link set ${l#*:} up; done
ip -n a route add 224.0.0.0/4 dev ab0; ip -n c route add 224.0.0.0/4 dev bc1
ip -n b route add 224.0.0.0/4 dev ab1
[ -n "$LAB_SETUP" ] && eval "$LAB_SETUP"
sleep 2   # IPv6 duplicate address detection
ip netns exec a ping -c1 -W1 10.2.0.3 >/dev/null 2>&1 && echo "LAB BROKEN: a reaches c" || true
eval "ip netns exec a $Z A --secs $SECS $A" &
eval "ip netns exec b $Z B --secs $SECS $B" &
eval "ip netns exec c $Z C --secs $SECS $C" &
if [ -n "$HOOK" ]; then sleep 8; echo "--- hook: $HOOK"; eval "$HOOK"; fi
wait

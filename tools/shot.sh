#!/bin/bash
# Usage: shot.sh <exe> <out.png> <wait-seconds> [args...]
EXE=$1; OUT=$2; WAIT=$3; shift 3
export DISPLAY=:99 WINEDEBUG=-all WINEPREFIX=/root/.wine
pgrep -x Xvfb >/dev/null || (Xvfb :99 -screen 0 1680x1050x24 >/dev/null 2>&1 &) 
sleep 0.5
wineserver -k >/dev/null 2>&1
(wine "$EXE" "$@" > /tmp/claude-0/wine-app.log 2>&1 &)
sleep "$WAIT"
import -window root "$OUT"

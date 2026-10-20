#!/bin/bash
# Usage: interact.sh <exe> <prefix> <wait> -- <steps...>
# step syntax: click:X,Y | dbl:X,Y | rclick:X,Y | move:X,Y | key:NAME | type:TEXT | sleep:S | shot:NAME | wheel:up|down
EXE=$1; PFX=$2; WAIT=$3; shift 3
ARGS=()
while [ "$1" != "--" ] && [ $# -gt 0 ]; do ARGS+=("$1"); shift; done
shift
export DISPLAY=:99 WINEDEBUG=-all WINEPREFIX=/root/.wine
pgrep -x Xvfb >/dev/null || (Xvfb :99 -screen 0 1680x1050x24 >/dev/null 2>&1 &)
wineserver -k >/dev/null 2>&1; sleep 0.3
(wine "$EXE" "${ARGS[@]}" > /tmp/claude-0/wine-app.log 2>&1 &)
sleep "$WAIT"
for s in "$@"; do
  cmd=${s%%:*}; arg=${s#*:}
  case $cmd in
    click) xdotool mousemove ${arg%,*} ${arg#*,} click 1;;
    dbl) xdotool mousemove ${arg%,*} ${arg#*,} click --repeat 2 --delay 80 1;;
    rclick) xdotool mousemove ${arg%,*} ${arg#*,} click 3;;
    move) xdotool mousemove ${arg%,*} ${arg#*,};;
    key) xdotool key $arg;;
    type) xdotool type --delay 40 "$arg";;
    wheel) if [ "$arg" = up ]; then xdotool click 4; else xdotool click 5; fi;;
    sleep) sleep $arg;;
    xdo) xdotool $arg;;
    shot) import -window root "${PFX}_$arg.png";;
  esac
  sleep 0.4
done
wineserver -k >/dev/null 2>&1

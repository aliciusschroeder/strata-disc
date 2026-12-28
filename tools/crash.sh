#!/bin/bash
# Usage: crash.sh <exe> [folder for screenshots]
# Checks crash reports under Wine, in a prefix and on displays of its own:
# forced panics (--crash-test), a kill, a sign-out and a window that cannot be
# created. Prints a line per check; exits 1 if one failed.
# Needs wine, Xvfb, xdotool, python3, and import (ImageMagick) for screenshots.
EXE=$1; SHOTS=$2
TMP=$(mktemp -d)
export WINEDEBUG=-all WINEPREFIX=$TMP/wine DISPLAY=:97
Xvfb :97 -screen 0 1400x900x24 >/dev/null 2>&1 & X1=$!
Xvfb :96 -screen 0 1400x900x24 -extension GLX >/dev/null 2>&1 & X2=$!
trap 'wineserver -k >/dev/null 2>&1; kill $X1 $X2 2>/dev/null; rm -rf "$TMP"' EXIT
FAILED=0
check() { if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1: got '$2', expected '$3'"; FAILED=1; fi; }
# until <seconds> <command...>: whether it succeeds within that time
until_ok() { local n=$(($1 * 5)); shift; for _ in $(seq $n); do "$@" >/dev/null 2>&1 && return 0; sleep 0.2; done; return 1; }
yes_no() { "$@" >/dev/null 2>&1 && echo yes || echo no; }
shot() { [ -n "$SHOTS" ] && import -window root "$SHOTS/$1.png"; }

timeout 60 wineboot -i >/dev/null 2>&1; timeout 20 wineserver -w
DATA=$(winepath -u "$(wine cmd /c 'echo %LOCALAPPDATA%' 2>/dev/null | tr -d '\r')")/Strata
# a user folder that is not the one Wine runs as, for the names in the reports
FOLDER="$WINEPREFIX/drive_c/users/jane/code"
mkdir -p "$FOLDER"; for i in 1 2 3; do head -c 100000 /dev/urandom > "$FOLDER/$i.bin"; done

start() { wine "$EXE" "$@" >/dev/null 2>&1 & P=$!; }
not_running() { ! kill -0 $P; }
# waits for the app to end and returns its exit code; one that does not is ended
ended() { until_ok 15 not_running || kill -9 $P; wait $P 2>/dev/null; }
event() { grep -qF "$1" "$DATA"/running-*.json; }
reports() { ls "$DATA"/strata-crash-*.json 2>/dev/null | wc -l; }
markers() { ls "$DATA"/running-*.json 2>/dev/null | wc -l; }
one_report() { [ "$(reports)" = 1 ]; }
# field <python expression on r>: of the newest report
field() { python3 -c 'import json, sys; r = json.load(open(sys.argv[1], encoding="utf-8")); print(eval(sys.argv[2]))' "$(ls -t "$DATA"/strata-crash-*.json | head -1)" "$1"; }
fresh() { wineserver -k; timeout 10 wineserver -w; rm -f "$DATA"/running-* "$DATA"/strata-crash-*; }
# presses a key in Strata's window
key() { xdotool search --name '^Strata$' windowfocus --sync key "$1"; }
close() { key alt+F4; ended; }

# ---- a scan
start --no-elevate --crash-test=scan 'C:\'
check "a panic in a scan leaves a report" "$(yes_no until_ok 40 one_report)" yes
check "with where and on which thread" "$(field '(r["kind"], r["thread"][:5], r["location"]["file"].replace("\\", "/"))')" "('panic', 'scan-', 'crates/app/src/crash.rs')"
check "and what was running" "$(field 'any(j.startswith("scan of ") for j in r["running"])')" True
check "and a backtrace in strata.exe" "$(field 'len([f for f in r["backtrace"] if f["module"] == "strata.exe"]) > 5')" True
check "the app goes on" "$(yes_no until_ok 10 event ': broke off')" yes
sleep 1; shot scan-failed
check "nothing was scanned" "$(yes_no event ' entries in ')" no
key F5
check "F5 scans again" "$(yes_no until_ok 20 event ' entries in ')" yes
close
check "closed: the report waits to be offered" "$(markers)" 1
start --no-elevate --no-scan
check "the next start offers it" "$(yes_no until_ok 30 event 'crash reports offered: 1')" yes
sleep 1; shot offer
close
check "once" "$(markers)" 0
start --no-elevate --no-scan
until_ok 30 event 'window: open"'
check "not at the start after" "$(yes_no event offered)" no
close

# ---- the analysis
fresh
start --no-elevate --crash-test=analysis 'C:\users\jane\code'
check "a panic in the analysis leaves a report" "$(yes_no until_ok 40 one_report)" yes
check "and does not end the app" "$(yes_no until_ok 10 event ': broke off')$(sleep 2; yes_no kill -0 $P)" yesyes
check "the message has placeholders for the user and the account" "$(field '"<user1>" in r["message"] and "<sid1>" in r["message"]')" True
check "and so has a folder in the events" "$(yes_no until_ok 10 event 'users\\<user')" yes
check "no user name or SID anywhere" "$(yes_no grep -qiE "S-1-5-21|\b$(id -un)\b|jane" "$DATA"/strata-crash-* "$DATA"/running-*)" no
[ -n "$SHOTS" ] && cp "$DATA"/strata-crash-* "$SHOTS/analysis.json"
shot analysis-failed
kill -9 $P; wait $P 2>/dev/null
start --no-elevate --no-scan
check "a kill after it gets a report of its own" "$(yes_no until_ok 30 event 'crash reports offered: 2')$(field 'r["kind"]')" yesno-exit

# ---- the duplicate search
fresh
start --demo --crash-test=duplicates
check "a panic in the duplicate search leaves a report" "$(yes_no until_ok 60 one_report)" yes
sleep 1; key F5
check "F5 scans again after it" "$(yes_no until_ok 20 event 'scan of the demo: ')" yes

# ---- the window's thread
fresh
start --demo --crash-test=window
ended
check "a panic on the window's thread ends the app" "$?" 101
check "and leaves a report" "$(field '(r["kind"], r["thread"])')" "('panic', 'main')"
start --demo
check "the next start offers it" "$(yes_no until_ok 30 event 'crash reports offered: 1')" yes

# ---- a kill
rm -f "$DATA"/strata-crash-*
kill -9 $P; wait $P 2>/dev/null
check "a kill leaves the marker and no report" "$(markers) $(reports)" "1 0"
start --demo
check "the next start writes a report" "$(yes_no until_ok 30 one_report)" yes
check "of a run that ended without closing" "$(field '(r["kind"], r["events"][0]["what"])')" "('no-exit', 'window: opening')"

# ---- a sign-out
check "and offers it" "$(yes_no until_ok 10 event 'crash reports offered: 1')" yes
timeout 20 wineboot -e >/dev/null 2>&1; ended
check "a sign-out is no crash" "$(markers)" 0

# ---- no window
fresh
DISPLAY=:96 start --demo
# the window that fails has the same title as the box, which comes after the report
check "without OpenGL a report is saved" "$(until_ok 30 one_report; field 'r["kind"]')" start
sleep 1
check "and a message box says so" "$(yes_no until_ok 10 env DISPLAY=:96 xdotool search --name '^Strata$')" yes
DISPLAY=:96 shot no-window
DISPLAY=:96 xdotool search --name '^Strata$' windowfocus --sync key Return
ended
check "the start ends" "$?" 1
check "and is not offered again" "$(markers)" 0
exit $FAILED

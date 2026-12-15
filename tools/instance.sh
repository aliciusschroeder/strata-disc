#!/bin/bash
# Usage: instance.sh <exe>
# Checks under Wine, where no elevation prompt comes: the Explorer menu
# entries in the registry, and that starts of Strata hand their folders to
# the one that runs. Prints a line per check; exits 1 if one failed.
EXE=$1
export DISPLAY=:99 WINEDEBUG=-all WINEPREFIX=/root/.wine
pgrep -x Xvfb >/dev/null || (Xvfb :99 -screen 0 1680x1050x24 >/dev/null 2>&1 &)
sleep 0.5
NAME=$(basename "$EXE")
TMP=$(mktemp -d)
FAILED=0
check() { if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1: got '$2', expected '$3'"; FAILED=1; fi; }
running() { pgrep -af "$NAME" | grep -v "instance.sh" | grep -vc pgrep; }
entries() {
  local n=0
  for c in 'Directory' 'Directory\Background' 'Drive'; do
    wine reg query "HKCU\\Software\\Classes\\$c\\shell\\Strata.Analyze\\command" /ve 2>/dev/null | grep -qi "$NAME" && n=$((n + 1))
  done
  echo $n
}

wineserver -k >/dev/null 2>&1; sleep 0.5
wine "$EXE" --register-shell >/dev/null 2>&1
check "the menu entries are written for folders, folder backgrounds and drives" "$(entries)" 3
wine "$EXE" --unregister-shell >/dev/null 2>&1
check "and removed" "$(entries)" 0

for d in a b c d e f g h; do mkdir -p "$TMP/$d"; head -c 100000 /dev/urandom > "$TMP/$d/file.bin"; done
(wine "$EXE" "$(winepath -w "$TMP/a")" >/dev/null 2>&1 &)
sleep 15
check "a start with a folder becomes the instance" "$(running)" 1
timeout 20 wine "$EXE" "$(winepath -w "$TMP/b")" >/dev/null 2>&1
check "a second start hands its folder over and exits" "$?" 0
timeout 20 wine "$EXE" >/dev/null 2>&1
check "so does a plain start" "$?" 0
sleep 1
check "one instance runs" "$(running)" 1

wineserver -k >/dev/null 2>&1; sleep 1
wine cmd /c exit >/dev/null 2>&1
for d in a b c d e f g h; do (wine "$EXE" "$(winepath -w "$TMP/$d")" >/dev/null 2>&1 &); done
sleep 25
check "eight starts at once leave one instance" "$(running)" 1
[ -n "$2" ] && import -window root "$2"
wineserver -k >/dev/null 2>&1
rm -rf "$TMP"
exit $FAILED

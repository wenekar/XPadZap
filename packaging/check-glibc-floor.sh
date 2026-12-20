#!/bin/sh
# Proves how old a system the built app can run on. Reads the list of bundled files that the spec writes
# (app/dist/bundle-binaries.txt: "name<TAB>source path") and finds the newest glibc and C++ runtime version any of them needs.
# Usage: packaging/check-glibc-floor.sh app/dist/bundle-binaries.txt [max glibc, default 2.34] [max GLIBCXX, default 3.4.29]
# Exits 1 when something needs more than allowed (build-gui.sh stops there).
set -eu
LIST="${1:?usage: $0 bundle-binaries.txt [max-glibc] [max-glibcxx]}"
MAXG="${2:-2.34}"
MAXX="${3:-3.4.29}"
newest() { sort -V | tail -1; }
over() { [ -n "$1" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -1)" != "$2" ]; }
BAD=0; ALLG=""; ALLX=""
while IFS="$(printf '\t')" read -r name src; do
  [ -f "$src" ] || continue
  head -c4 "$src" 2>/dev/null | grep -q 'ELF' || continue
  g=$(objdump -p "$src" 2>/dev/null | grep -oE 'GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?' | sed 's/GLIBC_//' | newest || true)
  x=$(objdump -p "$src" 2>/dev/null | grep -oE 'GLIBCXX_[0-9]+\.[0-9]+\.[0-9]+' | sed 's/GLIBCXX_//' | newest || true)
  [ -n "$g" ] && ALLG="$ALLG $g"
  [ -n "$x" ] && ALLX="$ALLX $x"
  if over "$g" "$MAXG"; then echo "TOO NEW: $name needs glibc $g (limit $MAXG)  [$src]"; BAD=1; fi
  if over "$x" "$MAXX"; then echo "TOO NEW: $name needs GLIBCXX $x (limit $MAXX)  [$src]"; BAD=1; fi
done < "$LIST"
# libraries that must be bundled together or not at all (the x11 part uses the core's internals)
if cut -f1 "$LIST" | grep -q '^libxkbcommon-x11\.so' && ! cut -f1 "$LIST" | grep -q '^libxkbcommon\.so'; then
  echo "BAD PAIR: libxkbcommon-x11 is bundled without libxkbcommon: it would crash with a newer system libxkbcommon."; BAD=1
fi
G=$(printf '%s\n' $ALLG | newest); X=$(printf '%s\n' $ALLX | newest)
echo "Newest glibc needed by anything in the app: ${G:-none}   (limit $MAXG)"
echo "Newest C++ runtime (GLIBCXX) needed:        ${X:-none}   (limit $MAXX)"
[ "$BAD" = 0 ] || { echo "FAILED: the app would not start on older systems."; exit 1; }
echo "OK: the app should start on any x86-64 Linux with glibc $MAXG or newer."

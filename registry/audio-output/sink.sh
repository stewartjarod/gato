#!/bin/sh
# audio-output: no arguments prints state {"name": short label of the default output}; "act press"
# switches to the next output (wraps around). Reads `wpctl status` (first 64 KiB, stops at the end of the Sinks section) and only ever passes
# a numeric id to `wpctl set-default`.
sinks() {
  # Lines of the Audio > Sinks section as "<star-or-dash> <id> <name>".
  wpctl status 2>/dev/null | head -c 65536 | awk '
    /^Audio/ { a = 1; next }
    /^(Video|Settings)/ { exit }
    a && /Sinks:/ { s = 1; next }
    a && s && /^ *(├|└)─/ { exit }
    a && s {
      line = $0; sub(/^[ │]*/, "", line)
      star = "-"; if (line ~ /^\*/) { star = "*"; sub(/^\* */, "", line) }
      id = line; sub(/\..*/, "", id)
      if (id !~ /^[0-9]+$/) next
      name = line; sub(/^[0-9]+\. */, "", name); sub(/ *\[vol:.*/, "", name)
      print star, id, name
    }'
}
short() {
  # A word that fits a 72 px key: a known kind of device, else the first word; at most 9 characters,
  # only letters, digits and . _ + - so it can never break the JSON.
  case $1 in
    *[Hh]eadset* | *[Hh]eadphone*) echo Headset ;;
    *HDMI* | *DisplayPort* | *"DP Audio"*) echo HDMI ;;
    *[Ss]peaker*) echo Speakers ;;
    *[Bb]luetooth*) echo Bluetooth ;;
    *) printf '%s\n' "$1" | tr -cd 'A-Za-z0-9 ._+-' | sed 's/^ *//; s/ .*//' | cut -c1-9 ;;
  esac
}
case $1 in
  act)
    list=$(sinks)
    [ -n "$list" ] || exit 0
    cur=$(printf '%s\n' "$list" | awk '$1 == "*" { print $2; exit }')
    next=$(printf '%s\n' "$list" | awk -v cur="$cur" '
      { ids[NR] = $2; if ($2 == cur) at = NR }
      END { if (NR) print ids[(at % NR) + 1] }')
    case $next in '' | *[!0-9]*) exit 0 ;; esac
    wpctl set-default "$next" >/dev/null 2>&1
    ;;
  *)
    name=$(sinks | awk '$1 == "*" { $1 = ""; $2 = ""; sub(/^ +/, ""); print; exit }')
    [ -n "$name" ] || { printf '{"name":"none"}\n'; exit 0; }
    n=$(short "$name")
    [ ${#n} -ge 2 ] || n=Output
    printf '{"name":"%s"}\n' "$n"
    ;;
esac

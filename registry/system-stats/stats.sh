#!/bin/sh
# system-stats: prints {"label","value","text","hot"} for one metric (GATO_INPUT_SHOW: cpu, ram or temp).
# Reads only /proc/stat, /proc/meminfo and a few /sys files; every read is bounded, nothing outside
# the fixed words below is ever echoed. CPU is measured over a 0.3 s window (fractional `sleep` is
# GNU coreutils/busybox, not POSIX).
case $GATO_INPUT_SHOW in
  ram | temp) show=$GATO_INPUT_SHOW ;;
  *) show=cpu ;;
esac
emit() { # label value text hot
  printf '{"label":"%s","value":%s,"text":"%s","hot":%s}\n' "$1" "$2" "$3" "$4"
}
cpu_sample() { # "total idle" from the first line of /proc/stat
  read -r _ u n s i w q sq st _ < /proc/stat 2>/dev/null || return 1
  for v in "$u" "$n" "$s" "$i" "$w" "$q" "$sq" "$st"; do
    case $v in '' | *[!0-9]*) return 1 ;; esac
  done
  echo "$((u + n + s + i + w + q + sq + st)) $((i + w))"
}
case $show in
  cpu)
    # shellcheck disable=SC2015 # any failing step means N/A, which is the intent of A && B || C here
    a=$(cpu_sample) && sleep 0.3 && b=$(cpu_sample) || { emit CPU 0 "N/A" false; exit 0; }
    # shellcheck disable=SC2086 # intentional word splitting: a and b are "total idle" digit pairs
    set -- $a $b
    dt=$(($3 - $1))
    di=$(($4 - $2))
    if [ "$dt" -gt 0 ]; then p=$(((dt - di) * 100 / dt)); else p=0; fi
    [ "$p" -lt 0 ] && p=0
    [ "$p" -gt 100 ] && p=100
    emit CPU "$p" "$p%" "$([ "$p" -ge 90 ] && echo true || echo false)"
    ;;
  ram)
    total=; avail=; n=0
    while read -r k v _; do
      n=$((n + 1)); [ "$n" -gt 60 ] && break
      case $k in
        MemTotal:) total=$v ;;
        MemAvailable:) avail=$v ;;
      esac
      [ -n "$total" ] && [ -n "$avail" ] && break
    done < /proc/meminfo
    case $total$avail in '' | *[!0-9]*) emit RAM 0 "N/A" false; exit 0 ;; esac
    [ "$total" -gt 0 ] || { emit RAM 0 "N/A" false; exit 0; }
    p=$(((total - avail) * 100 / total))
    [ "$p" -lt 0 ] && p=0
    [ "$p" -gt 100 ] && p=100
    emit RAM "$p" "$p%" "$([ "$p" -ge 90 ] && echo true || echo false)"
    ;;
  temp)
    milli=
    # A CPU sensor first, then the first thermal zone that reads.
    for d in /sys/class/hwmon/hwmon*; do
      read -r name < "$d/name" 2>/dev/null || continue
      case $name in
        coretemp | k10temp | zenpower | cpu_thermal | cpu-thermal)
          read -r milli < "$d/temp1_input" 2>/dev/null && break
          milli=
          ;;
      esac
    done
    if [ -z "$milli" ]; then
      for z in /sys/class/thermal/thermal_zone*/temp; do
        read -r milli < "$z" 2>/dev/null && break
        milli=
      done
    fi
    case $milli in '' | *[!0-9]*) emit Temp 0 "N/A" false; exit 0 ;; esac
    c=$((milli / 1000))
    [ "$c" -gt 150 ] && c=150
    emit Temp "$c" "$c°C" "$([ "$c" -ge 85 ] && echo true || echo false)"
    ;;
esac

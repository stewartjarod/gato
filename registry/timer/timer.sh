#!/bin/sh
# timer: no arguments streams {"text","status"} once a second (status idle, running, paused or done);
# "act press" starts, pauses or resumes (and clears a finished timer); "act reset" stops and clears it.
# State is one line in $XDG_RUNTIME_DIR/gato-timer-<id> (mode 0600), so it survives a page change:
#   idle | running <end> | paused <seconds left> | done
# <end> is on the /proc/uptime clock (counts suspend, ignores clock changes).
umask 077
dir=${XDG_RUNTIME_DIR:-}
id=$GATO_INPUT_ID
case $id in '' | *[!a-z0-9-]*) id=default ;; esac
[ ${#id} -le 32 ] || id=default
m=${GATO_INPUT_MINUTES%%.*}
case $m in '' | *[!0-9]*) m=25 ;; esac
[ "$m" -ge 1 ] 2>/dev/null || m=25
[ "$m" -le 99 ] || m=99
full=$((m * 60))
file=$dir/gato-timer-$id
[ -d "$dir" ] || file=

now() { read -r up _ < /proc/uptime && echo "${up%%.*}"; }
get() { # sets mode and arg from the file; anything unexpected is idle
  mode=idle; arg=
  [ -n "$file" ] && [ -f "$file" ] && [ ! -L "$file" ] && read -r mode arg _ < "$file" 2>/dev/null
  case $mode in
    running | paused) case $arg in '' | *[!0-9]*) mode=idle ;; esac ;;
    done) ;;
    *) mode=idle ;;
  esac
}
put() { # write the state line atomically
  [ -n "$file" ] || return 0
  printf '%s\n' "$*" > "$file.$$" && mv -f "$file.$$" "$file"
}
fmt() { printf '%02d:%02d' $(($1 / 60)) $(($1 % 60)); }
show() { # text status
  printf '{"text":"%s","status":"%s"}\n' "$1" "$2"
}
tick() {
  get
  case $mode in
    running)
      left=$((arg - $(now)))
      if [ "$left" -le 0 ]; then put done; show done done; else show "$(fmt "$left")" running; fi ;;
    paused) show "$(fmt "$arg")" paused ;;
    done) show done done ;;
    *) show "$(fmt "$full")" idle ;;
  esac
}

case $1 in
  act)
    get
    case $2 in
      reset) put idle ;;
      *)
        case $mode in
          idle | done) put running $(($(now) + full)) ;;
          running)
            left=$((arg - $(now)))
            if [ "$left" -gt 0 ]; then put paused "$left"; else put idle; fi ;;
          paused) put running $(($(now) + arg)) ;;
        esac ;;
    esac
    ;;
  *)
    while :; do
      tick
      sleep 1
    done
    ;;
esac

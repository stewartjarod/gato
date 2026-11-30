#!/bin/sh
# timer: no arguments streams {"text","status"} once a second (status idle, running, paused or done);
# "act press" starts, pauses or resumes (and clears a finished timer); "act reset" stops and clears it.
# State is one line in $XDG_RUNTIME_DIR/gato-timer-<id> (mode 0600), so it survives a page change:
#   idle | running <end> | paused <seconds left> | done
# Without a runtime dir the key shows "No dir" (error) and presses do nothing. Expiry sends one
# notify-send, from the stream: sources run only while the key is on screen, so the alarm fires only
# then. A timer that ran out while the page was away just shows Done when you come back, and one that
# is more than 10 s overdue never notifies (a stale flip hours later is noise).
# <end> is on the /proc/uptime clock (counts suspend, ignores clock changes).
umask 077
dir=${XDG_RUNTIME_DIR:-}
id=$GATO_INPUT_ID
case $id in '' | *[!abcdefghijklmnopqrstuvwxyz0123456789-]*) id=default ;; esac
[ ${#id} -le 32 ] || id=default
# Decimal digits only, leading zeros stripped (never read as octal), at most $2 digits; else fails.
num() {
  v=$1
  case $v in '' | *[!0123456789]*) return 1 ;; esac
  while :; do case $v in 0?*) v=${v#0} ;; *) break ;; esac; done
  [ ${#v} -le "$2" ] || return 1
  echo "$v"
}
m=${GATO_INPUT_MINUTES%%.*}
case $m in '' | *[!0123456789]*) m=25 ;; *)
  m=$(num "$m" 2) || m=99 # all digits but 3 or more: too long, so the maximum
  [ "$m" -ge 1 ] || m=25
  ;;
esac
full=$((m * 60))
file=$dir/gato-timer-$id
nodir=
[ -d "$dir" ] || { file=; nodir=1; }
label=$GATO_INPUT_LABEL
case $label in '' | *[!A-Za-z0-9\ ._-]*) label=Timer ;; esac
[ ${#label} -le 24 ] || label=Timer

now() { read -r up _ < /proc/uptime && echo "${up%%.*}"; }
get() { # sets mode and arg from the file; anything unexpected is idle
  mode=idle; arg=
  [ -n "$file" ] && [ -f "$file" ] && [ ! -L "$file" ] && read -r mode arg _ < "$file" 2>/dev/null
  case $mode in
    running | paused) arg=$(num "$arg" 10) || mode=idle ;;
    done) ;;
    *) mode=idle ;;
  esac
}
put() { # write the state line atomically
  [ -n "$file" ] || return 0
  if printf '%s\n' "$*" > "$file.$$" && mv -f "$file.$$" "$file"; then return 0; fi
  rm -f "$file.$$"
  return 1
}
fmt() { printf '%02d:%02d' $(($1 / 60)) $(($1 % 60)); }
show() { # text status
  printf '{"text":"%s","status":"%s"}\n' "$1" "$2"
}
tick() {
  if [ -n "$nodir" ]; then show "No dir" error; return; fi
  get
  case $mode in
    running)
      left=$((arg - $(now)))
      if [ "$left" -le 0 ]; then
        # Notify once per run, and only when the flip to done was saved (else every tick would
        # notify again) and the timer ended just now. Fixed words plus a label that passed the
        # character check; after -- so it can never be read as an option.
        if put 'done' && [ "$left" -ge -10 ]; then
          timeout 5 notify-send -a Gato -- Timer "$label done" > /dev/null 2>&1 &
        fi
        show Done 'done'
      else
        [ "$left" -le "$full" ] || left=$full
        show "$(fmt "$left")" running
      fi ;;
    paused)
      [ "$arg" -le "$full" ] || arg=$full
      show "$(fmt "$arg")" paused ;;
    done) show Done 'done' ;;
    *) show "$(fmt "$full")" idle ;;
  esac
}

case $1 in
  act)
    [ -z "$nodir" ] || exit 0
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

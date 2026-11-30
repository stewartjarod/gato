#!/bin/sh
# timer: no arguments streams {"text","status"} once a second (status idle, running, paused or done);
# "act press" starts, pauses or resumes (and clears a finished timer); "act reset" stops and clears it.
# State is one line in $XDG_RUNTIME_DIR/gato-timer-<id> (mode 0600), so it survives a page change:
#   idle | running <end> | paused <seconds left> | done
# <id> is the `id` input when it is set and valid (a-z, 0-9, -, at most 32), else $GATO_CONTROL (the
# block's source runs once per key with per_control, so each key has its own clock), else "default".
# Without a runtime dir the key shows "No dir" (error) and presses do nothing. Expiry sends one
# notify-send, from the stream. The block's source is a background one, so it keeps running while the
# key is on any page of a connected deck (at most 8 background sources per daemon; past that it runs
# only while shown). A timer that ran out while its stream was not running just shows Done when it
# runs again, and one that is more than 10 s overdue never notifies (a stale flip hours later is
# noise). Two keys given the same id run two streams; a claim file made with noclobber
# (gato-timer-<id>.end-<end>, removed right after, and by any press) lets only one of them flip to done
# and notify.
# <end> is on the /proc/uptime clock (counts suspend, ignores clock changes).
umask 077
dir=${XDG_RUNTIME_DIR:-}
id=$GATO_INPUT_ID
case $id in '' | *[!abcdefghijklmnopqrstuvwxyz0123456789-]*) id= ;; esac
[ ${#id} -le 32 ] || id=
if [ -z "$id" ]; then
  # <serial>:<page>:<kind>:<index>; the daemon already makes the serial file-name safe.
  id=$GATO_CONTROL
  case $id in '' | .* | *[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._:-]*) id=default ;; esac
  [ ${#id} -le 100 ] || id=default
fi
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
# Flip a run that ended at $1 ($2 seconds ago, as a negative number) to done and notify once. The
# claim file is made with noclobber, so of two streams on one id only one gets past it; the other
# shows Done and leaves the flip to it. Notify only when the run is still the one that ended (the
# other stream may have flipped it already), the flip to done was saved (else every tick would
# notify again) and the timer ended just now. Fixed words plus a label that passed the character
# check; after -- so it can never be read as an option.
finish() {
  claim=$file.end-$1
  (set -C && : > "$claim") 2> /dev/null || return 0
  end=$1
  get
  if [ "$mode" = running ] && [ "$arg" = "$end" ] && put 'done' && [ "$2" -ge -10 ]; then
    timeout 5 notify-send -a Gato -- Timer "$label done" > /dev/null 2>&1 &
  fi
  rm -f "$claim"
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
        finish "$arg" "$left"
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
    # A new state: claims left by a stream killed mid-flip are for runs that are over.
    rm -f -- "$file".end-*
    ;;
  *)
    while :; do
      tick
      sleep 1
    done
    ;;
esac

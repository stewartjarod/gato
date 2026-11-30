#!/bin/sh
# Act script for the launch block: focus the app's window when open, else start it.
# Called as: launch.sh act press. Inputs arrive in GATO_INPUT_*. omarchy-launch-or-focus evals its
# launch command, so every value is checked against a small safe character set first and anything
# else is refused (exit 2, nothing runs).
[ "$1" = act ] || exit 0
cmd=${GATO_INPUT_COMMAND-}
args=${GATO_INPUT_ARGS-}
class=${GATO_INPUT_CLASS-}
case $cmd in '' | -* | *[!A-Za-z0-9._/+-]*) echo "launch: bad command" >&2; exit 2 ;; esac
case $class in -* | *[!A-Za-z0-9._-]*) echo "launch: bad class" >&2; exit 2 ;; esac
case $args in *[!A-Za-z0-9._/:=+,@%\ -]*) echo "launch: bad args" >&2; exit 2 ;; esac
[ -n "$class" ] || class=${cmd##*/}
[ -n "$class" ] || exit 2
exec omarchy-launch-or-focus "$class" "uwsm-app -- $cmd $args"

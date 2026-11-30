#!/bin/sh
# Act script for the media-control block. Called as: media.sh act press|cw|ccw. press runs
# GATO_INPUT_ACTION (play-pause, next, previous or stop; anything else is refused), a dial turn
# is next or previous. GATO_INPUT_PLAYER is "active" (or empty) or a name of [A-Za-z0-9._-], never
# starting with "-", passed as --player=<name>.
[ "$1" = act ] || exit 0
case $2 in
  cw) action=next ;;
  ccw) action=previous ;;
  press) action=${GATO_INPUT_ACTION:-play-pause} ;;
  *) exit 0 ;;
esac
case $action in play-pause | next | previous | stop) ;; *) echo "media-control: bad action" >&2; exit 2 ;; esac
player=${GATO_INPUT_PLAYER-}
case $player in
  '' | active) exec playerctl "$action" ;;
  -* | *[!A-Za-z0-9._-]*) echo "media-control: bad player" >&2; exit 2 ;;
esac
exec playerctl "--player=$player" "$action"

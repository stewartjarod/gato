#!/bin/sh
# Act script for the sound block. Called as: play.sh act play | play.sh act stop. The file is
# GATO_INPUT_FILE. It must resolve (symlinks followed) to a regular file inside $HOME or
# $XDG_RUNTIME_DIR, outside the private folders, the same scope the daemon applies to `file` sources.
# The player runs in the background (a key's action has a 10 s deadline) and its pid is kept so a
# hold can stop it. GATO_INPUT_TARGET (optional) is a sink id or node name of [A-Za-z0-9._:-],
# never starting with "-", passed as --target=<value>. A sound plays until it ends; hold stops it.
[ "$1" = act ] || exit 0
# One pid file per configured file, so one key never stops another key's sound.
key=$(printf '%s' "${GATO_INPUT_FILE-}" | cksum | cut -d' ' -f1)
pidfile=${XDG_RUNTIME_DIR:-/tmp}/gato-sound-$(id -u)-$key.pid
stop() {
  pid=$(cat "$pidfile" 2>/dev/null)
  case $pid in '' | *[!0-9]*) ;; *)
    [ "$(cat "/proc/$pid/comm" 2>/dev/null)" = pw-play ] && kill "$pid" 2>/dev/null ;;
  esac
  rm -f "$pidfile"
}
case $2 in
  stop) stop; exit 0 ;;
  play) ;;
  *) exit 0 ;;
esac
f=${GATO_INPUT_FILE-}
case $f in '~/'*) f=$HOME/${f#'~/'} ;; esac
case $f in /*) ;; *) echo "sound: absolute path or ~/ required" >&2; exit 2 ;; esac
real=$(readlink -e -- "$f") || { echo "sound: no such file" >&2; exit 2; }
[ -f "$real" ] || { echo "sound: not a regular file" >&2; exit 2; }
home=$(readlink -e -- "$HOME") || exit 2
inside=
for root in "$home" "$(readlink -e -- "${XDG_RUNTIME_DIR:-/nonexistent}" 2>/dev/null)"; do
  [ -n "$root" ] || continue
  case $real in "$root"/*) inside=1 ;; esac
done
[ -n "$inside" ] || { echo "sound: outside your home folder" >&2; exit 2; }
cfg=${XDG_CONFIG_HOME:-$HOME/.config}
for bad in "$home/.ssh" "$home/.gnupg" "$home/.local/share/keyrings" "$home/.password-store" "$cfg/omarchy/gato/blocks" "$home/.config/omarchy/gato/blocks"; do
  b=$(readlink -m -- "$bad")
  case $real in "$b" | "$b"/*) echo "sound: private folder" >&2; exit 2 ;; esac
done
target=${GATO_INPUT_TARGET-}
case $target in
  '') ;;
  -* | *[!A-Za-z0-9._:-]*) echo "sound: bad target" >&2; exit 2 ;;
esac
stop
if [ -n "$target" ]; then
  setsid pw-play "--target=$target" -- "$real" </dev/null >/dev/null 2>&1 &
else
  setsid pw-play -- "$real" </dev/null >/dev/null 2>&1 &
fi
echo $! > "$pidfile"
exit 0

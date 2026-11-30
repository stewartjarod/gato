#!/bin/sh
# Act script for the open-url block. Called as: open.sh act press; the link is GATO_INPUT_URL.
# Only http:// and https:// links with no spaces or control characters are opened, so the value can
# never start with "-" and be read as an option.
[ "$1" = act ] || exit 0
url=${GATO_INPUT_URL-}
case $url in
  [Hh][Tt][Tt][Pp]://?* | [Hh][Tt][Tt][Pp][Ss]://?*) ;;
  *) echo "open-url: only http:// and https:// links" >&2; exit 2 ;;
esac
case $url in
  *[[:space:][:cntrl:]]*) echo "open-url: bad character in link" >&2; exit 2 ;;
esac
[ ${#url} -le 2048 ] || exit 2
exec xdg-open "$url"

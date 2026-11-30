#!/bin/sh
# Append a line to $1 and print a state line every 100 ms, until killed.
while :; do
  echo "$2" >> "$1"
  printf '{"text":"%s"}\n' "$2"
  sleep 0.1
done

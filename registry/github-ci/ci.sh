#!/bin/sh
# State for the github-ci block: the newest GitHub Actions run of a branch.
# Usage: ci.sh <owner/name> <branch>. Prints one JSON object: {"status": ..., "text": ...}
# status is success, failure, running, none or unknown; text is a word short enough for a 72 px key
# (pass, fail, run, stop, skip, wait, none). Needs the gh CLI, logged in.
repo=$1
branch=${2:-main}
if ! out=$(gh run list --repo "$repo" --branch "$branch" --limit 1 --json status,conclusion 2>/dev/null); then
  printf '{"status":"unknown","text":"error"}\n'
  exit 0
fi
field() { printf '%s' "$out" | sed -n "s/.*\"$1\":\"\\([^\"]*\\)\".*/\\1/p"; }
status=$(field status)
conclusion=$(field conclusion)
case "$status" in
  "") printf '{"status":"none","text":"none"}\n' ;;
  completed)
    case "$conclusion" in
      success) printf '{"status":"success","text":"pass"}\n' ;;
      failure | timed_out | startup_failure) printf '{"status":"failure","text":"fail"}\n' ;;
      cancelled) printf '{"status":"cancelled","text":"stop"}\n' ;;
      neutral) printf '{"status":"unknown","text":"done"}\n' ;;
      skipped) printf '{"status":"unknown","text":"skip"}\n' ;;
      stale) printf '{"status":"unknown","text":"stale"}\n' ;;
      action_required) printf '{"status":"unknown","text":"wait"}\n' ;;
      # Never echo an unknown value: it could break the JSON.
      *) printf '{"status":"unknown","text":"?"}\n' ;;
    esac
    ;;
  *) printf '{"status":"running","text":"run"}\n' ;;
esac

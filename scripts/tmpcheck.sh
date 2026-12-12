#!/usr/bin/env bash
# Run a command with an empty temp directory of its own, and fail if it leaves
# anything there: `scripts/tmpcheck.sh cargo test --workspace`. The same script
# is in cut, daw and libs.
set -uo pipefail

dir=$(mktemp -d "${TMPDIR:-/tmp}/tmpcheck.XXXXXX") || exit 1
trap 'rm -rf -- "$dir"' EXIT

# Node's compile cache is meant to outlive a run, so it is switched off.
TMPDIR="$dir" NODE_DISABLE_COMPILE_CACHE=1 "$@"
status=$?

left=$(ls -A -- "$dir")
if [ -n "$left" ]; then
    echo "tmpcheck: left behind in the temp directory ($(wc -l <<<"$left") entries):" >&2
    head -n 20 <<<"$left" >&2
    [ "$status" -ne 0 ] || status=1
fi
exit "$status"

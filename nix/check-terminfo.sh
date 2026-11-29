#!/usr/bin/env bash
# Fail when the committed compiled entry the daemon embeds no longer
# matches what felis.terminfo compiles to. Compared by capability, not
# by bytes: an ncurses update may lay out an identical entry
# differently. `infocmp -d` cannot serve here, since it prints its
# comparison headers and exits 0 whether or not the entries differ.
#
# Usage: check-terminfo.sh <felis.terminfo> <compiled xterm-felis>
set -euo pipefail

src=$1
committed=$2
here=$(dirname "$0")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

caps() {
	infocmp -x -1 -A "$1" xterm-felis | grep -v '^#'
}

# Both leaf spellings, as the daemon writes them: an ncurses built for a
# case-insensitive filesystem reads only the hex one.
for leaf in x 78; do
	mkdir -p "$work/committed/$leaf"
	cp "$committed" "$work/committed/$leaf/xterm-felis"
done
bash "$here/compile-terminfo.sh" "$src" "$work/fresh"

# A comparison that cannot see a one-capability change would pass every
# stale entry.
awk '/^\tuse=/ { print "\tXfelischeck," } { print }' "$src" >"$work/changed.terminfo"
bash "$here/compile-terminfo.sh" "$work/changed.terminfo" "$work/changed"
if diff -q <(caps "$work/fresh") <(caps "$work/changed") >/dev/null; then
	echo "terminfo: the capability comparison missed an added capability" >&2
	exit 1
fi

if ! diff -u <(caps "$work/committed") <(caps "$work/fresh"); then
	echo "terminfo: $committed is stale; run \`just terminfo\`" >&2
	exit 1
fi

#!/bin/sh
# Fails on a private address or a .lan host in the tree, and on any line matching the file in PADWIRE_DENYLIST.
set -eu

cd "$(dirname "$0")/../"

# RFC 1918 ranges, matched by prefix so that a placeholder in the last octet counts as well.
generic='(^|[^0-9.])(10\.[0-9]{1,3}\.[0-9]{1,3}\.|172\.(1[6-9]|2[0-9]|3[01])\.[0-9]{1,3}\.|192\.168\.[0-9]{1,3})|[A-Za-z0-9-]\.lan([^A-Za-z0-9.-]|\.?$|\.[^A-Za-z0-9])'

files() {
	if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
		git ls-files -z --cached --others --exclude-standard
	else
		find . -path ./target -prune -o -path ./build -prune \
			-o -path ./fuzz/target -prune -o -path ./fuzz/corpus -prune -o -type f -print0
	fi
}

work=$(mktemp -d)
trap 'rm -rf "${work}"' EXIT
files >"${work}/files"

scan() {
	xargs -0 grep -s -n -I -E "$@" -- <"${work}/files" 2>/dev/null || true
}

status=0
hits=$(scan -e "${generic}")
if [ -n "${hits}" ]; then
	echo "check-private: private addresses or .lan hosts in the tree:" >&2
	printf '%s\n' "${hits}" >&2
	status=1
fi

if [ -n "${PADWIRE_DENYLIST:-}" ]; then
	if ! [ -r "${PADWIRE_DENYLIST}" ]; then
		echo "check-private: PADWIRE_DENYLIST names ${PADWIRE_DENYLIST}, which cannot be read" >&2
		exit 2
	fi
	patterns="${work}/patterns"
	grep -v -E '^[[:space:]]*(#|$)' "${PADWIRE_DENYLIST}" >"${patterns}" || true
	if [ -s "${patterns}" ]; then
		hits=$(scan -i -f "${patterns}")
		if [ -n "${hits}" ]; then
			echo "check-private: lines that match ${PADWIRE_DENYLIST}:" >&2
			printf '%s\n' "${hits}" >&2
			status=1
		fi
	fi
fi

if [ "${status}" = 0 ]; then
	echo "check-private: ok"
fi
exit "${status}"

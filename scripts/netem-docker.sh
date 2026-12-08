#!/bin/sh
# Runs scripts/netem.sh in a throwaway privileged container, away from the host's namespaces.
# Arguments before `--` go to docker run, and the rest go to netem.sh.
set -eu
# Ubuntu 24.04's dash has no pipefail, so it runs on without one.
if (set -o pipefail) 2>/dev/null; then set -o pipefail; fi
cd "$(dirname "$0")/../"

image=padwire-netem
docker build -q -t "${image}" scripts/netem >/dev/null

has_sep=0
for a in "$@"; do
	if [ "${a}" = -- ]; then
		has_sep=1
	fi
done
if [ "${has_sep}" = 0 ]; then
	set -- -- "$@"
fi

# Rotates the arguments so docker's options come before the image name.
count=$#
seen=0
while [ "${count}" -gt 0 ]; do
	a=$1
	shift
	count=$((count - 1))
	if [ "${seen}" = 0 ] && [ "${a}" = -- ]; then
		seen=1
		set -- "$@" "${image}" sh -c 'tar -xf - && exec sh scripts/netem.sh "$@"' sh
	else
		set -- "$@" "${a}"
	fi
done

# Streamed rather than mounted, because a remote docker host cannot see this filesystem.
repo=$(pwd)
tar -cf - scripts |
	docker run -i --rm --privileged --name "padwire-netem-$$" -w "${repo}" "$@"

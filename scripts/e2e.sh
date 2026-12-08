#!/bin/sh
# Runs padwire-e2e from docs/testing.md on this host's docker, whose kernel gets the uinput devices.
# BIN_DIR holds the binaries scripts/check.sh builds, and any further arguments pick the runs.
set -eu

if [ "$#" -lt 1 ]; then
	echo "usage: scripts/e2e.sh BIN_DIR [direct|lan|wifi|wifi-bad|spikes|outage|latency]..." >&2
	exit 2
fi
bins=$(cd "$1" && pwd)
shift
cd "$(dirname "$0")/../"

image=padwire-netem
docker build -q -t "${image}" scripts/netem >/dev/null
repo=$(pwd)
name="padwire-e2e-$$"
trap 'docker rm -f "${name}" >/dev/null 2>&1 || true' EXIT INT TERM
# The runs keep their FIFO and logs in /tmp, where a busy disk's journal would stall a write for seconds.
docker run --rm --privileged --device /dev/uinput --name "${name}" --tmpfs /tmp:rw,dev,nosuid,size=256m \
	-v "${repo}:${repo}:ro" -v "${bins}:/e2e:ro" -w "${repo}" "${image}" \
	/e2e/padwire-e2e --bins /e2e --rig scripts/netem.sh "$@"

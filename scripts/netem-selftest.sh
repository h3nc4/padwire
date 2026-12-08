#!/bin/sh
# Proves each netem preset with plain UDP, see "Impaired network" in docs/testing.md.
set -eu
exec "$(dirname "$0")/netem-docker.sh" -- selftest "$@"

#!/bin/sh
# Runs the sender's live uinput test as root in a throwaway container on this host.
# The test creates its own DS4-like devices and opens only the nodes it makes for them with mknod.
set -eu
# Ubuntu 24.04's dash has no pipefail, so it runs on without one.
if (set -o pipefail) 2>/dev/null; then set -o pipefail; fi
cd "$(dirname "$0")/../"
image="rust:1.100.0-trixie@sha256:e84068000361bf3d4a5ba2b7647f62893528b1eb9f847d7a23b493f5ce8ea254"
tar --exclude=./target --exclude=./.git -cf - . | docker run --rm -i --name padwire-uinput-test \
  --device /dev/uinput --device-cgroup-rule 'c 13:* rw' \
  -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" "${image}" \
  sh -c 'mkdir -p /src && tar -xf - -C /src && cd /src && cargo test -p padwire-sender --test live_uinput -- --ignored'

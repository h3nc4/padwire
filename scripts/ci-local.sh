#!/bin/sh
# Runs a job of .github/workflows/ci.yml in an ubuntu-24.04 container on whatever DOCKER_HOST names.
set -eu
# Ubuntu 24.04's dash has no pipefail, so it runs on without one.
if (set -o pipefail) 2>/dev/null; then set -o pipefail; fi

jobs="${CARGO_BUILD_JOBS:-8}"
volumes="${PADWIRE_VOLUME_PREFIX:-padwire}"
image=padwire-ci-local

case "${1:-}" in
host | webos | windows) job="$1" ;;
*)
	echo "usage: scripts/ci-local.sh host|webos|windows" >&2
	exit 2
	;;
esac
cd "$(dirname "$0")/../"

tar -cf - scripts/ci.sh scripts/ci-image/Dockerfile |
	docker build -q -t "${image}" -f scripts/ci-image/Dockerfile - >/dev/null

name="padwire-ci-${job}-$$"
trap 'docker rm -f "${name}" >/dev/null 2>&1 || true' EXIT INT TERM

# The stream leaves out .git, where scripts/package-ipk.sh reads the commit time.
epoch=$(git log -1 --format=%ct)

# Streamed rather than mounted, because a remote docker host cannot see this filesystem.
status=0
git ls-files -z --cached --others --exclude-standard --deduplicate |
	tar --null --no-recursion --ignore-failed-read -T - -cf - |
	docker run -i --name "${name}" --cpus "${jobs}" \
		-e CARGO_BUILD_JOBS="${jobs}" -e RUST_TEST_THREADS="${jobs}" -e CARGO_TERM_COLOR=always \
		-e SOURCE_DATE_EPOCH="${epoch}" \
		-v "${volumes}-ci-registry:/usr/local/cargo/registry" \
		-v "${volumes}-ci-rustup:/usr/local/rustup" \
		-v "${volumes}-ci-npm:/root/.npm" \
		-v "${volumes}-ci-target-${job}:/src/target" \
		"${image}" sh -c 'tar -xf - && exec scripts/ci.sh "$1"' sh "${job}" || status=$?

out="build/ci-local/${job}"
rm -rf "${out}"
mkdir -p "${out}"
case "${job}" in
webos) docker cp "${name}:/src/build/." "${out}" >/dev/null 2>&1 || true ;;
windows)
	for exe in padwire-receiver.exe padwire-xprobe.exe; do
		docker cp "${name}:/src/target/x86_64-pc-windows-gnu/release/${exe}" "${out}" >/dev/null 2>&1 || true
	done
	;;
*) ;;
esac
echo "${job}: exit ${status}, artifacts in ${out}"
exit "${status}"

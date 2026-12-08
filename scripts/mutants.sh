#!/bin/sh
# Runs cargo-mutants on padwire-proto before a release, in check.sh's container on whatever DOCKER_HOST names.
set -eu
# Ubuntu 24.04's dash has no pipefail, so it runs on without one.
if (set -o pipefail) 2>/dev/null; then set -o pipefail; fi

cargo_mutants_version="27.1.0"
jobs="${CARGO_BUILD_JOBS:-8}"
volumes="${PADWIRE_VOLUME_PREFIX:-padwire}"

if [ "${1:-}" = --inside ]; then
	case "$(/opt/tools/bin/cargo-mutants --version 2>/dev/null || true)" in
	*" ${cargo_mutants_version}") ;;
	*) cargo install --locked --root /opt/tools "cargo-mutants@${cargo_mutants_version}" ;;
	esac
	status=0
	PATH="/opt/tools/bin:${PATH}" cargo mutants -p padwire-proto --jobs 2 --output /tmp || status=$?
	echo "== missed mutants"
	cat /tmp/mutants.out/missed.txt
	exit "${status}"
fi

cd "$(dirname "$0")/../"
image="$(sed -n 's/^image="\(.*\)"$/\1/p' scripts/check.sh)"
name="padwire-mutants-$$"
trap 'docker rm -f "${name}" >/dev/null 2>&1 || true' EXIT INT TERM

git ls-files -z --cached --others --exclude-standard --deduplicate |
	tar --null --no-recursion --ignore-failed-read -T - -cf - |
	docker run -i --name "${name}" --cpus "${jobs}" \
		-e CARGO_BUILD_JOBS="${jobs}" -e CARGO_TERM_COLOR=always \
		-v "${volumes}-registry:/usr/local/cargo/registry" \
		-v "${volumes}-rustup:/usr/local/rustup" \
		-v "${volumes}-tools:/opt/tools" \
		-w /src "${image}" \
		sh -c 'tar -xf - && exec sh scripts/mutants.sh --inside'

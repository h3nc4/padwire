#!/bin/sh
# The gate from docs/testing.md, run in a rust container on whatever DOCKER_HOST names.
set -eu
# Ubuntu 24.04's dash has no pipefail, so it runs on without one.
if (set -o pipefail) 2>/dev/null; then set -o pipefail; fi

image="rust:1.100.0-trixie@sha256:e84068000361bf3d4a5ba2b7647f62893528b1eb9f847d7a23b493f5ce8ea254"
shellcheck_image="koalaman/shellcheck-alpine:v0.12.0@sha256:6c27438a73fe4eefccc8ec6043f212f3fa13c29d7588abc24338ecd11c4245dd"
cargo_fuzz_version="0.13.2"
cargo_llvm_cov_version="0.9.1"
jobs="${CARGO_BUILD_JOBS:-8}"
volumes="${PADWIRE_VOLUME_PREFIX:-padwire}"
fuzz_seconds="${PADWIRE_FUZZ_SECONDS:-60}"
e2e_bins="padwire-e2e padwire-fakepad padwire-sender padwire-receiver"

usage() {
	echo "usage: scripts/check.sh [--quick]" >&2
	exit 2
}

step() {
	printf '\n== %s\n' "$*"
}

skip() {
	printf '\n== skipped: %s\n' "$*"
}

host_features() {
	if [ -f crates/receiver/Cargo.toml ]; then
		echo "--features=padwire-receiver/null"
	fi
}

inside() {
	quick="$1"
	features="$(host_features)"

	step "vectors match scripts/gen-vectors.py"
	python3 -I scripts/gen-vectors.py --check

	step "cargo fmt"
	cargo fmt --all --check
	rustfmt --edition 2024 --check fuzz/fuzz_targets/*.rs

	step "cargo clippy, host"
	# shellcheck disable=SC2086 # features is one flag or nothing
	cargo clippy --workspace --all-targets ${features} -- -D warnings
	if [ -f crates/receiver/Cargo.toml ] && ! command -v x86_64-w64-mingw32-g++-posix >/dev/null; then
		step "installing mingw-w64 for the receiver's build.rs"
		apt-get update -qq
		apt-get install -qq -y --no-install-recommends g++-mingw-w64-x86-64-posix >/dev/null
	fi
	for target in armv7-unknown-linux-musleabi x86_64-pc-windows-gnu; do
		step "cargo clippy, ${target}"
		cargo clippy --workspace --all-targets --target "${target}" -- -D warnings
	done

	step "cargo test"
	# shellcheck disable=SC2086 # features is one flag or nothing
	cargo test --workspace ${features}
	step "sender beside an app outside Developer Mode, as root"
	cargo test -p padwire-sender --test outside_devmode -- --ignored

	if [ "${quick}" = 1 ]; then
		return 0
	fi

	step "cargo deny check"
	CARGO_INSTALL_ROOT=/opt/tools PATH="/opt/tools/bin:${PATH}" sh scripts/ci.sh deny

	coverage
	adversarial "${features}"

	if [ -f crates/proto/Cargo.toml ]; then
		fuzz
	else
		skip "fuzz targets, crates/proto does not exist yet"
	fi

	step "release build for the end-to-end suites, which run after this container"
	# shellcheck disable=SC2086 # features is one flag or nothing
	cargo build --release ${features} -p padwire-e2e -p padwire-fakepad -p padwire-sender -p padwire-receiver
	mkdir -p /e2e-bin
	for bin in ${e2e_bins}; do
		cp "target/release/${bin}" /e2e-bin/
	done
	step "release build, padwire-sender for armv7-unknown-linux-musleabi"
	cargo build --release -p padwire-sender --target armv7-unknown-linux-musleabi
	sender="target/armv7-unknown-linux-musleabi/release/padwire-sender"
	headers="$(readelf -l "${sender}")"
	case "${headers}" in
	*INTERP*)
		echo "${sender} needs a dynamic loader" >&2
		exit 1
		;;
	*) ;;
	esac
	step "release build, padwire-receiver for x86_64-pc-windows-gnu"
	cargo build --release -p padwire-receiver --target x86_64-pc-windows-gnu
	sh scripts/check-dll-imports.sh target/x86_64-pc-windows-gnu/release/padwire-receiver.exe

	step "qemu test for armv7-unknown-linux-musleabi"
	mkdir -p target/qemu
	cargo test -p padwire-sender --test qemu --target armv7-unknown-linux-musleabi --no-run \
		--message-format=json >target/qemu/build.json
	test_bin="$(sed -n '/"kind":\["test"\]/s/.*"executable":"\([^"]*\)".*/\1/p' target/qemu/build.json)"
	cp "${sender}" target/qemu/padwire-sender
	cp "${test_bin}" target/qemu/padwire-qemu-test
}

fuzz() {
	if ! [ -x /opt/tools/bin/cargo-fuzz ]; then
		step "installing cargo-fuzz ${cargo_fuzz_version}"
		cargo install --locked --root /opt/tools "cargo-fuzz@${cargo_fuzz_version}"
	fi
	python3 -I scripts/gen-vectors.py --corpus fuzz/corpus/decode
	cp -R fuzz/seeds/. fuzz/corpus/
	for target in $(/opt/tools/bin/cargo-fuzz list); do
		step "fuzz ${target} for ${fuzz_seconds} s"
		/opt/tools/bin/cargo-fuzz run --sanitizer none "${target}" -- \
			-max_total_time="${fuzz_seconds}" -rss_limit_mb=2048
	done
}

coverage() {
	case "$(/opt/tools/bin/cargo-llvm-cov --version 2>/dev/null || true)" in
	*" ${cargo_llvm_cov_version}") ;;
	*)
		step "installing cargo-llvm-cov ${cargo_llvm_cov_version}"
		cargo install --locked --root /opt/tools "cargo-llvm-cov@${cargo_llvm_cov_version}"
		;;
	esac
	rustup component add llvm-tools
	step "line coverage of padwire-proto, at least 90%"
	PATH="/opt/tools/bin:${PATH}" cargo llvm-cov -p padwire-proto --summary-only --fail-under-lines 90
}

adversarial() {
	step "adversarial suite"
	# shellcheck disable=SC2086 # features is one flag or nothing
	cargo build --release -p padwire-sender -p padwire-receiver $1
	cargo test --release -p padwire-adversarial -- --ignored --test-threads 1 --nocapture
}

quick=0
mode=host
for arg in "$@"; do
	case "${arg}" in
	--quick) quick=1 ;;
	--inside) mode=inside ;;
	*) usage ;;
	esac
done

cd "$(dirname "$0")/../"

if [ "${mode}" = inside ]; then
	inside "${quick}"
	exit 0
fi

name="padwire-check-$$"
bins=""
trap 'docker rm -f "${name}" "${name}-shellcheck" "${name}-qemu" >/dev/null 2>&1 || true; [ -z "${bins}" ] || rm -rf "${bins}"' EXIT INT TERM
flag=""
status=0
if [ "${quick}" = 1 ]; then
	flag="--quick"
fi

step "no private address or host, scripts/check-private.sh"
sh scripts/check-private.sh

step "shellcheck -o all"
tar -cf - scripts tests/install |
	docker run -i --rm --name "${name}-shellcheck" "${shellcheck_image}" \
		sh -c 'cd /tmp && tar -xf - && find scripts tests/install -name "*.sh" -exec shellcheck -o all scripts/qemu/init tests/install/luna-send-pub {} +'

if [ "${quick}" = 0 ]; then
	step "installers against a stand-in screen, tests/install/run.sh"
	sh tests/install/run.sh
fi

# Streamed rather than mounted, because a remote docker host cannot see this filesystem.
git ls-files -z --cached --others --exclude-standard --deduplicate |
	tar --null --no-recursion --ignore-failed-read -T - -cf - |
	docker run -i --name "${name}" --cpus "${jobs}" \
		-e CARGO_BUILD_JOBS="${jobs}" -e RUST_TEST_THREADS="${jobs}" -e CARGO_TERM_COLOR=always \
		-e PADWIRE_FUZZ_SECONDS="${fuzz_seconds}" \
		-v "${volumes}-registry:/usr/local/cargo/registry" \
		-v "${volumes}-rustup:/usr/local/rustup" \
		-v "${volumes}-tools:/opt/tools" \
		-v "${volumes}-target:/src/target" \
		-v "${volumes}-fuzz-target:/src/fuzz/target" \
		-w /src "${image}" \
		sh -c 'tar -xf - && exec sh scripts/check.sh --inside "$@"' sh ${flag:+"${flag}"} ||
	status=$?

# Lockfiles come back out, since cargo writes them inside the container.
for lock in Cargo.lock fuzz/Cargo.lock; do
	if docker cp "${name}:/src/${lock}" "${lock}.new" 2>/dev/null &&
		[ -s "${lock}.new" ]; then
		mv "${lock}.new" "${lock}"
	else
		rm -f "${lock}.new"
	fi
done
# The guest boots from what the check container left in the target volume, on the same docker host.
if [ "${status}" = 0 ] && [ "${quick}" = 0 ]; then
	step "sender under qemu-system-arm"
	docker build -q -t padwire-qemu scripts/qemu >/dev/null
	docker run --rm --name "${name}-qemu" -v "${volumes}-target:/target:ro" padwire-qemu \
		/opt/vm/boot.sh /target/qemu/padwire-sender /target/qemu/padwire-qemu-test || status=$?
fi
if [ "${status}" = 0 ] && [ "${quick}" = 0 ]; then
	bins=$(mktemp -d)
	for bin in ${e2e_bins}; do
		docker cp "${name}:/e2e-bin/${bin}" "${bins}/"
	done
	step "end-to-end and impairment suites, on the local docker for /dev/uinput"
	# uinput devices appear on the kernel that docker runs on, so they must not be created on a shared build host.
	(
		unset DOCKER_HOST
		sh scripts/e2e.sh "${bins}"
	) || status=$?
fi
if [ "${status}" = 0 ]; then
	printf '\n== ok\n'
fi
exit "${status}"

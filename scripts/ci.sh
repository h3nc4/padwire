#!/bin/sh
# Runs one CI job's commands, on the hosted runner or inside scripts/ci-local.sh's container.
set -eu

host_features="--features=padwire-receiver/null"
arm=armv7-unknown-linux-musleabi
win=x86_64-pc-windows-gnu
mingw_version="13.2.0-6ubuntu1+26.1"
binutils_version="2.41.90.20240122-1ubuntu1+11.4"
cargo_deny_version="0.22.2"
# Panic messages carry the registry path, which differs between the hosted runner and ci-local.sh's container.
cargo_home="${CARGO_HOME:-${HOME}/.cargo}"
arm_remap="target.${arm}.rustflags=[\"--remap-path-prefix=${cargo_home}=/cargo\"]"
win_remap="target.${win}.rustflags=[\"--remap-path-prefix=${cargo_home}=/cargo\"]"

no_cargo_home() {
	if grep -aqF "${cargo_home}" "$1"; then
		echo "scripts/ci.sh: $1 holds the builder's cargo home ${cargo_home}" >&2
		exit 1
	fi
}

usage() {
	echo "usage: scripts/ci.sh deps|host|webos|windows|deny|release" >&2
	exit 2
}

deps() {
	sudo=""
	uid=$(id -u)
	if [ "${uid}" != 0 ]; then
		sudo=sudo
	fi
	${sudo} apt-get update
	${sudo} apt-get install -y --no-install-recommends \
		"g++-mingw-w64-x86-64-posix=${mingw_version}" \
		"gcc-mingw-w64-x86-64-posix=${mingw_version}" \
		"binutils-mingw-w64-x86-64=${binutils_version}"
}

host() {
	cargo fmt --all --check
	cargo clippy --locked --workspace --all-targets "${host_features}" -- -D warnings
	cargo test --locked --workspace "${host_features}"
}

webos() {
	rm -f "target/${arm}/release/padwire-sender"
	cargo build --locked --release --config "${arm_remap}" -p padwire-sender --target "${arm}"
	no_cargo_home "target/${arm}/release/padwire-sender"
	scripts/package-ipk.sh "target/${arm}/release/padwire-sender" build
	# A deployment can pin the .ipk by sha256, so a second packaging of the binary has to give the same bytes.
	rm -rf target/repro-ipk
	scripts/package-ipk.sh "target/${arm}/release/padwire-sender" target/repro-ipk
	cmp build/*.ipk target/repro-ipk/*.ipk
	rm -rf target/repro-ipk
}

windows() {
	# A cached target directory would otherwise check an exe this build no longer produces.
	rm -f "target/${win}/release/padwire-receiver.exe" "target/${win}/release/padwire-xprobe.exe"
	cargo build --locked --release --config "${win_remap}" -p padwire-receiver -p padwire-xprobe --target "${win}"
	no_cargo_home "target/${win}/release/padwire-receiver.exe"
	scripts/check-dll-imports.sh "target/${win}/release/padwire-receiver.exe" \
		"target/${win}/release/padwire-xprobe.exe"
	# A deployment can pin the receiver by sha256, so a clean second build has to give the same bytes.
	rm -rf target/repro
	cargo build --locked --release --config "${win_remap}" -p padwire-receiver --target "${win}" --target-dir target/repro
	cmp "target/${win}/release/padwire-receiver.exe" "target/repro/${win}/release/padwire-receiver.exe"
	rm -rf target/repro
}

deny() {
	case "$(cargo deny --version 2>/dev/null || true)" in
	"cargo-deny ${cargo_deny_version}") ;;
	*) cargo install --locked "cargo-deny@${cargo_deny_version}" ;;
	esac
	cargo deny --locked check
}

# Stamps the version into both installers and hashes them with the receiver and the .ipk, so a rebuild of one commit gives the same bytes.
# With PADWIRE_SIGN_PASSPHRASE_FILE set, it also signs that SHA256SUMS, and the signature records when it was made.
release() {
	export LC_ALL=C
	version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)"
	set -- dist/*.ipk
	if [ "$#" != 1 ] || ! [ -s "$1" ] || ! [ -s dist/padwire-receiver.exe ]; then
		echo "release: dist/ needs padwire-receiver.exe and one .ipk" >&2
		exit 1
	fi
	ipk="${1##*/}"
	rm -f dist/install.ps1 dist/install-tv.sh dist/SHA256SUMS dist/SHA256SUMS.asc
	stamp scripts/windows/install.ps1 dist/install.ps1
	stamp scripts/install-tv.sh dist/install-tv.sh
	chmod 644 dist/install.ps1 dist/padwire-receiver.exe "dist/${ipk}"
	chmod 755 dist/install-tv.sh
	(cd dist && sha256sum -- "${ipk}" install-tv.sh install.ps1 padwire-receiver.exe >SHA256SUMS)
	if [ -n "${PADWIRE_SIGN_PASSPHRASE_FILE:-}" ]; then
		sign dist/SHA256SUMS
	fi
	cat dist/SHA256SUMS
}

# Replaces the one placeholder in an installer with the version, so it downloads the release it came with.
stamp() {
	count="$(grep -c '@VERSION@' "$1" || true)"
	if [ "${count}" != 1 ]; then
		echo "release: $1 holds ${count} version placeholders, expected one" >&2
		exit 1
	fi
	sed "s/@VERSION@/${version}/" "$1" >"$2"
}

# Signs with the key in the caller's GNUPGHOME. The signature stores its creation time and differs on every run.
sign() {
	gpg --batch --yes --pinentry-mode loopback --passphrase-file "${PADWIRE_SIGN_PASSPHRASE_FILE}" \
		--detach-sign --armor -o "$1.asc" "$1"
	gpg --batch --verify "$1.asc" "$1"
}

[ "$#" = 1 ] || usage
cd "$(dirname "$0")/../"
case "$1" in
deps | host | webos | windows | deny | release) "$1" ;;
*) usage ;;
esac

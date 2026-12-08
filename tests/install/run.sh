#!/bin/sh
# Runs install-tv.sh under dash and busybox ash, and install.ps1 in pwsh, against a stand-in screen that also serves a release, copying files in so a remote DOCKER_HOST works.
set -eu
# Ubuntu 24.04's dash has no pipefail, so it runs on without one.
if (set -o pipefail) 2>/dev/null; then set -o pipefail; fi
cd "$(dirname "$0")/../../"

subnet=198.51.100.0/24
screen=198.51.100.2
absent=198.51.100.9
pass=Q7X2K9
prefix="padwire-install-$$"
net="${prefix}"
version=9.8.7
release="http://${screen}:9991/release/v${version}"
rel=$(mktemp -d)
# base64 of the passphrase and the key test-install.ps1 writes, one per line, for the argv watchers' grep -f.
patterns=UTdYMks5CmFiYWJhYmFiYWJhYgo=

cleanup() {
	docker rm -f "${prefix}-screen" "${prefix}-client" >/dev/null 2>&1 || true
	docker network rm "${net}" >/dev/null 2>&1 || true
}
trap 'cleanup; rm -rf "${rel}"' EXIT
trap 'exit 1' INT TERM

# The release step runs on a copy of the scripts beside a Cargo.toml of the test version, as it runs on the tree.
mkdir -p "${rel}/scripts/windows" "${rel}/dist" "${rel}/srv/release/bad"
cp scripts/ci.sh scripts/install-tv.sh "${rel}/scripts/"
cp scripts/windows/install.ps1 "${rel}/scripts/windows/"
printf '[workspace.package]\nversion = "%s"\n' "${version}" >"${rel}/Cargo.toml"
printf 'MZ fake receiver\n' >"${rel}/dist/padwire-receiver.exe"
{
	printf '!<arch>\ndebian-binary   '
	head -c 100000 /dev/urandom
} >"${rel}/dist/com.h3nc4.padwire_${version}_arm.ipk"
sh "${rel}/scripts/ci.sh" release >/dev/null
# The rig lacks the release key's private half, so the signature is a stand-in that a real gpg refuses.
echo 'not a signature' >"${rel}/dist/SHA256SUMS.asc"
cp -R "${rel}/dist" "${rel}/srv/release/v${version}"
cp "${rel}/dist"/* "${rel}/srv/release/bad/"
printf '!<arch>\ndebian-binary   other' >"${rel}/srv/release/bad/com.h3nc4.padwire_${version}_arm.ipk"
tar -C "${rel}" -cf "${rel}/srv.tar" srv
tar -cf "${rel}/sh.tar" --transform 's,^scripts/install-tv,it/install-tv-tree,' --transform 's,^tests/install/,it/,' --transform 's,^install,it/install,' \
	-C "${rel}/dist" install-tv.sh -C "${PWD}" scripts/install-tv.sh tests/install/test-install-tv.sh
tar -cf "${rel}/ps.tar" --transform 's,^scripts/windows/install,w/install-tree,' --transform 's,^tests/install/,t/,' --transform 's,^install,w/install,' \
	-C "${rel}/dist" install.ps1 -C "${PWD}" scripts/windows/install.ps1 tests/install/test-install.ps1

for image in screen dash busybox pwsh; do
	tar -C tests/install -cf - . | docker build -q -t "padwire-install-${image}" -f "${image}.Dockerfile" - >/dev/null
done

start_screen() {
	cleanup
	docker network create --internal --subnet "${subnet}" "${net}" >/dev/null
	docker run -d --init --name "${prefix}-screen" --network "${net}" --ip "${screen}" -e PASS="${pass}" padwire-install-screen >/dev/null
	docker cp - "${prefix}-screen:/" <"${rel}/srv.tar"
	for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
		hostkey=$(docker logs "${prefix}-screen" 2>&1 | sed -n 's/^host key //p')
		if [ -n "${hostkey}" ] && docker exec "${prefix}-screen" sh -c 'netstat -ltn | grep -q ":9991 "' 2>/dev/null; then
			return 0
		fi
		sleep 1
	done
	docker logs "${prefix}-screen" >&2
	echo "the stand-in screen did not start" >&2
	return 1
}

status=0
for client in dash busybox; do
	start_screen
	printf '\n-- install-tv.sh under %s\n' "${client}"
	docker create --name "${prefix}-client" --network "${net}" -e SCREEN="${screen}" -e ABSENT="${absent}" -e PASS="${pass}" \
		-e RELEASE="${release}" -e VERSION="${version}" "padwire-install-${client}" sh /it/test-install-tv.sh >/dev/null
	docker cp - "${prefix}-client:/" <"${rel}/sh.tar"
	docker start -a "${prefix}-client" || status=1
done

start_screen
printf '\n-- install.ps1 in pwsh\n'
# shellcheck disable=SC2016 # each container's own shell expands it
watch='n=0 hits=0; while [ ! -e /tmp/stop ]; do for f in /proc/[0-9]*/cmdline; do if { tr "\0" " " <"$f"; } 2>/dev/null | grep -q -f /tmp/pat; then hits=$((hits + 1)); fi; done; n=$((n + 1)); done; echo "$n $hits" >/tmp/watch'
pat="echo ${patterns} | base64 -d >/tmp/pat"
docker exec -d "${prefix}-screen" sh -c "${pat}; ${watch}"
docker create --name "${prefix}-client" --network "${net}" -e SCREEN="${screen}" -e ABSENT="${absent}" -e PASS="${pass}" -e HOSTKEY="${hostkey}" \
	-e RELEASE="${release}" -e VERSION="${version}" \
	padwire-install-pwsh sh -c "${pat}; (${watch}) & pwsh -NoProfile -NonInteractive -File /t/test-install.ps1; rc=\$?; touch /tmp/stop; wait; read -r n hits </tmp/watch; echo \"info client argv watcher: \$n scans and \$hits hits\"; [ \"\$hits\" = 0 ] || rc=1; exit \$rc" >/dev/null
docker cp - "${prefix}-client:/" <"${rel}/ps.tar"
docker start -a "${prefix}-client" || status=1
docker exec "${prefix}-screen" sh -c 'touch /tmp/stop; sleep 1; read -r n hits </tmp/watch; echo "info screen argv watcher: $n scans and $hits hits"; [ "$hits" = 0 ]' || status=1
exit "${status}"

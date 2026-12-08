#!/bin/sh
# Packages a sender binary as the app and the native service of crates/sender/webos/, with its boot hook, into <out>/*.ipk.
set -eu

cli_version="3.2.6"

[ "$#" = 2 ] || {
	echo "usage: scripts/package-ipk.sh <sender binary> <out dir>" >&2
	exit 2
}
bin="$1"
out="$2"
cd "$(dirname "$0")/../"

rm -rf "${out}/ipk"
mkdir -p "${out}/ipk/app" "${out}/ipk/service" "${out}/ipk/boot"
cp crates/sender/webos/appinfo.json crates/sender/webos/icon.png "${out}/ipk/app/"
cp "${bin}" "${out}/ipk/app/padwire-sender"
cp crates/sender/webos/service/services.json "${out}/ipk/service/"
# The sender runs as the service when started under this name.
cp "${bin}" "${out}/ipk/service/padwire-service"
cp crates/sender/webos/boot/services.json crates/sender/webos/boot/package.json crates/sender/webos/boot/service.js "${out}/ipk/boot/"
npx --yes -p "@webos-tools/cli@${cli_version}" ares-package "${out}/ipk/app" "${out}/ipk/service" "${out}/ipk/boot" -o "${out}/ipk/pkg"

# ares-package stamps the build time and the umask on every member, so the package is rebuilt with the commit time,
# sorted entries, numeric owners and a gzip without a timestamp, which lets a deployment pin the .ipk by sha256.
epoch="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"
set -- "${out}"/ipk/pkg/*.ipk
[ "$#" = 1 ] || {
	echo "ares-package wrote $# packages, expected one" >&2
	exit 1
}
ipk="${out}/$(basename "$1")"
repack="${out}/ipk/repack"
mkdir -p "${repack}"
(cd "${repack}" && ar x "../pkg/$(basename "$1")")
for part in control data; do
	mkdir -p "${repack}/${part}"
	tar -xzf "${repack}/${part}.tar.gz" -C "${repack}/${part}"
	chmod -R u=rwX,go=rX "${repack}/${part}"
done
# ares-package lists the services in the order their packaging finished.
for info in "${repack}"/data/usr/palm/packages/*/packageinfo.json; do
	node -e 'const fs = require("fs"); const info = JSON.parse(fs.readFileSync(process.argv[1]));
info.services.sort(); fs.writeFileSync(process.argv[1], JSON.stringify(info, null, 2) + "\n");' "${info}"
done
for part in control:control data:usr; do
	dir="${repack}/${part%%:*}"
	tar -cf "${dir}.tar" -C "${dir}" --format=ustar --sort=name --mtime="@${epoch}" \
		--owner=0 --group=0 --numeric-owner "${part#*:}"
	gzip -9fn "${dir}.tar"
done

member() {
	size=$(wc -c <"$1")
	printf '%-16s%-12s%-6s%-6s%-8s%-10s`\n' "$(basename "$1")" "${epoch}" 0 0 100644 "${size}"
	cat "$1"
	if [ $((size % 2)) = 1 ]; then printf '\n'; fi
}
{
	printf '!<arch>\n'
	member "${repack}/debian-binary"
	member "${repack}/control.tar.gz"
	member "${repack}/data.tar.gz"
} >"${ipk}"

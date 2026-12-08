#!/bin/sh
# Installs, keys, starts and checks the sender on the webOS screen over its Developer Mode SSH, with no LG tools.
set -eu

host="${PADWIRE_TV_HOST:-}"
dir="${PADWIRE_TV_DIR:-${XDG_CONFIG_HOME:-${HOME}/.config}/padwire/tv}"
key="${dir}/key"
known="${dir}/known_hosts"
app="com.h3nc4.padwire"
service="${app}.service"
boot="${app}.boot"
app_dir="/media/developer/apps/usr/palm/applications/${app}"
# The key, the address and the logs, outside app_dir, which the screen's installer leaves root-owned and 0755 until the next boot.
# The sender shares the shell's group, which lets it write its log in this 0770 folder.
data_dir="/media/developer/apps/var/lib/${app}"
make_data="mkdir -p ${data_dir} && chmod 770 ${data_dir}"
stop_file="${data_dir}/stop"
# The boot hook logs in its own folder, the one part of /media/developer its jail mounts.
boot_dir="/media/developer/apps/usr/palm/services/${boot}"
release_key="3BC15CA502A834A6927527DA6B8614EABCBC4AA4"
temp="/media/developer/temp"
# The release step writes the version here, and a copy from the source tree names none.
version="@VERSION@"
release_url="${PADWIRE_RELEASE_URL:-}"
release_dir=""

usage() {
	cat >&2 <<EOF
usage: PADWIRE_TV_HOST=<screen address> install-tv.sh <command>
  all [ipk] <psk file> <PC address>   run setup, install, psk, receiver, boot and start in that order
  setup                   fetch the screen's SSH key, with Key Server on and its passphrase typed or on stdin
  setup --key FILE        use an SSH key already decrypted
  install [ipk]           stop the sender and install an .ipk, checked against a SHA256SUMS beside it,
                          then run boot and start when it is padwire's
  uninstall               remove padwire from the screen, then the key and known_hosts files here
  remove [id]             remove an app installed in Developer Mode, padwire unless an id is given
  boot [on|off]           register the activity that starts the sender at every boot and now, or cancel it
  psk [--psk-file FILE]   write the key from FILE, or from PADWIRE_PSK in the environment
  receiver HOST[:PORT]    write the receiver's address, which the sender reads at start
  start [service|app]     start the sender as the native service, behind HDMI, or by launching the app
  check                   show the input in front, the sender's processes, the key and address files, and the logs of the sender and the boot hook
  stop                    touch the stop file, which ends the service and the app's detached copy
Without an ipk, all and install download padwire ${version} from its GitHub release, or from PADWIRE_RELEASE_URL.
The key and known_hosts files live in PADWIRE_TV_DIR, by default ${dir}.
EOF
	exit 2
}

die() {
	echo "install-tv: $*" >&2
	exit 1
}

case "${1:-}" in
all | setup | install | uninstall | remove | boot | psk | receiver | start | check | stop) ;;
*) usage ;;
esac

on_exit() {
	if [ -n "${release_dir}" ]; then rm -rf "${release_dir}"; fi
	rm -f "${known}.new"
}
trap on_exit EXIT
trap 'exit 1' INT TERM
case "${host}" in
"") die "set PADWIRE_TV_HOST to the screen's address" ;;
-* | *[!0-9A-Za-z.:-]*) die "PADWIRE_TV_HOST must be a host name or an IP address" ;;
*:*) scp_host="[${host}]" ;;
*) scp_host="${host}" ;;
esac

# fetch_tv_key HOST KEY KNOWN_HOSTS reads the Key Server passphrase as one line of stdin.
fetch_tv_key() (
	tv="${1:?usage: fetch_tv_key HOST KEY KNOWN_HOSTS}"
	out="${2:?usage: fetch_tv_key HOST KEY KNOWN_HOSTS}"
	hosts="${3:?usage: fetch_tv_key HOST KEY KNOWN_HOSTS}"
	case "${tv}" in
	*:*) url_host="[${tv}]" ;;
	*) url_host="${tv}" ;;
	esac
	url="http://${url_host}:9991/webos_rsa"
	part="${out}.part"
	askpass="${out}.askpass"
	umask 077
	mkdir -p "$(dirname "${out}")"
	trap 'rm -f "${part}" "${askpass}"' EXIT

	IFS= read -r pass || true
	pass="$(printf '%s' "${pass}" | tr -d '\r')"
	case "${pass}" in
	[0-9A-Za-z][0-9A-Za-z][0-9A-Za-z][0-9A-Za-z][0-9A-Za-z][0-9A-Za-z]) ;;
	*)
		echo "install-tv: the passphrase is the 6 letters and digits the Developer Mode app shows" >&2
		return 1
		;;
	esac

	rm -f "${part}"
	if command -v curl >/dev/null 2>&1; then
		curl -fsS --connect-timeout 5 --max-time 15 -o "${part}" "${url}"
	elif command -v wget >/dev/null 2>&1; then
		wget -q -T 15 -O "${part}" "${url}"
	else
		echo "install-tv: needs curl or wget" >&2
		return 1
	fi || {
		echo "install-tv: no key at ${url}, is Key Server on?" >&2
		return 1
	}
	first="$(head -n 1 "${part}")"
	case "${first}" in
	"-----BEGIN "*" PRIVATE KEY-----") ;;
	*)
		echo "install-tv: ${url} did not serve a PEM private key" >&2
		return 1
		;;
	esac

	# ssh-keygen prefers the terminal over stdin. The askpass helper prints the stdin line to it.
	printf '#!/bin/sh\nexec head -n 1\n' >"${askpass}"
	chmod 700 "${askpass}"
	# The passphrase stays out of argv because printf is a builtin in dash and busybox ash.
	if ! printf '%s\n' "${pass}" | DISPLAY="${DISPLAY:-:0}" SSH_ASKPASS="${askpass}" SSH_ASKPASS_REQUIRE=force \
		ssh-keygen -q -p -N "" -f "${part}" >/dev/null 2>&1; then
		echo "install-tv: wrong passphrase, or ssh-keygen could not read the key" >&2
		return 1
	fi
	pass=""
	mv -f "${part}" "${out}"
	chmod 600 "${out}"

	ssh -n -i "${out}" -p 9922 -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o LogLevel=ERROR \
		-o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="\"${hosts}\"" \
		-o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedKeyTypes=+ssh-rsa \
		"prisoner@${tv}" 'echo "connected as $(id -un)"'
)

on_screen() {
	if ! [ -s "${key}" ] || ! [ -s "${known}" ]; then
		die "no key or known_hosts in ${dir}, run setup first"
	fi
	ssh -i "${key}" -p 9922 -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o LogLevel=ERROR \
		-o StrictHostKeyChecking=yes -o UserKnownHostsFile="\"${known}\"" \
		-o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedKeyTypes=+ssh-rsa \
		"prisoner@${host}" "$1"
}

read_passphrase() {
	if [ -t 0 ]; then
		printf 'Key Server passphrase: ' >&2
		stty -echo
		trap 'stty echo; on_exit' EXIT
		IFS= read -r passphrase || true
		stty echo
		trap on_exit EXIT
		echo >&2
	else
		IFS= read -r passphrase || true
	fi
	if [ -z "${passphrase}" ]; then
		die "no passphrase on stdin"
	fi
}

setup() {
	mkdir -p "${dir}"
	chmod 700 "${dir}"
	rm -f "${known}.new"
	if [ -z "${1:-}" ]; then
		read_passphrase
	fi
	if [ -n "${1:-}" ]; then
		(umask 077 && cp "$1" "${key}.new")
		mv -f "${key}.new" "${key}"
		ssh -n -i "${key}" -p 9922 -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o LogLevel=ERROR \
			-o StrictHostKeyChecking=accept-new -o UserKnownHostsFile="\"${known}.new\"" \
			-o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedKeyTypes=+ssh-rsa \
			"prisoner@${host}" 'echo "connected as $(id -un)"'
	else
		printf '%s\n' "${passphrase}" | fetch_tv_key "${host}" "${key}" "${known}.new"
		passphrase=""
	fi
	mv -f "${known}.new" "${known}"
	echo "the screen's host key, recorded in ${known}:"
	ssh-keygen -l -f "${known}"
}

download() {
	if command -v curl >/dev/null 2>&1; then
		curl -fsSL --connect-timeout 10 --max-time 300 -o "$2" "$1" && return 0
	elif command -v wget >/dev/null 2>&1; then
		wget -q -T 60 -O "$2" "$1" && return 0
	else
		die "needs curl or wget"
	fi
	die "could not download $1"
}

# Downloads the release's SHA256SUMS, its signature and the one .ipk it lists into a folder this user alone may read.
fetch_release() {
	if [ -z "${release_url}" ]; then
		case "${version}" in
		[0-9]*.[0-9]*.[0-9]*) release_url="https://github.com/h3nc4/padwire/releases/download/v${version}" ;;
		*) die "this install-tv.sh names no release, use the one from a release, set PADWIRE_RELEASE_URL or pass an .ipk" ;;
		esac
	fi
	release_url="${release_url%/}"
	release_dir="$(mktemp -d)"
	download "${release_url}/SHA256SUMS" "${release_dir}/SHA256SUMS"
	download "${release_url}/SHA256SUMS.asc" "${release_dir}/SHA256SUMS.asc"
	listed="$(awk '$1 ~ /^[0-9a-fA-F]+$/ && length($1) == 64 { sub(/^\*/, "", $2); if ($2 ~ /^[0-9A-Za-z._+-]+\.ipk$/) print $2 }' "${release_dir}/SHA256SUMS")"
	case "${listed}" in
	"" | *"
"*) die "SHA256SUMS at ${release_url} should list one .ipk" ;;
	*) ;;
	esac
	download "${release_url}/${listed}" "${release_dir}/${listed}"
	echo "downloaded ${listed} from ${release_url}"
	release_ipk="${release_dir}/${listed}"
}

sha256() {
	if command -v sha256sum >/dev/null 2>&1; then
		sum="$(sha256sum <"$1")"
	else
		sum="$(shasum -a 256 <"$1")"
	fi
	printf '%s\n' "${sum%% *}"
}

# Refuses an .ipk that the SHA256SUMS beside it lists with another hash, and checks that file's signature when gpg is here.
# The screen checks the upload against the hash this compares, so a file swapped after the check is never installed.
check_sums() {
	ipk="$1" want="$2"
	sums="$(dirname "$1")/SHA256SUMS"
	leaf="$(basename "$1")"
	if ! [ -f "${sums}" ]; then
		echo "install-tv: warning: no SHA256SUMS beside ${leaf}, it was not checked" >&2
		return 0
	fi
	work="$(mktemp -d)"
	cp "${sums}" "${work}/SHA256SUMS"
	if command -v gpg >/dev/null 2>&1 && [ -f "${sums}.asc" ]; then
		cp "${sums}.asc" "${work}/SHA256SUMS.asc"
		status="$(gpg --batch --status-fd 1 --verify "${work}/SHA256SUMS.asc" "${work}/SHA256SUMS" 2>/dev/null)" || status=""
		signers="$(printf '%s\n' "${status}" | awk '$2 == "VALIDSIG" { print $3; print $NF }')"
		if ! printf '%s\n' "${signers}" | grep -qx "${release_key}"; then
			rm -rf "${work}"
			die "gpg found no good signature by ${release_key} on SHA256SUMS, import the key from https://h3nc4.com/dreamweaver.asc or download the release again"
		fi
		echo "gpg checked the signature on SHA256SUMS"
	else
		echo "install-tv: warning: the signature on SHA256SUMS was not checked, see docs/install.md" >&2
	fi
	listed="$(awk -v leaf="${leaf}" '$1 ~ /^[0-9a-fA-F]+$/ && length($1) == 64 && ($2 == leaf || $2 == "*" leaf) { print tolower($1); exit }' "${work}/SHA256SUMS")"
	rm -rf "${work}"
	[ -n "${listed}" ] || die "SHA256SUMS has no entry for ${leaf}"
	[ "${listed}" = "${want}" ] || die "${ipk} does not match its hash in SHA256SUMS"
	echo "${leaf} matches SHA256SUMS"
}

# Runs on the screen. luna-send-pub -i never exits by itself. Its replies go through a fifo, and the reader kills it at the final state.
appinstall_job="$(
	cat <<'EOF'
set -u
method="$1" id="$2" ipk="${3:-}" want="${4:-}"
data_dir=/media/developer/apps/var/lib/com.h3nc4.padwire
dir="$(mktemp -d /tmp/padwire.XXXXXX)" || exit 1
pid=""
cleanup() {
	if [ -n "${pid}" ]; then kill "${pid}" 2>/dev/null; wait "${pid}" 2>/dev/null; fi
	rm -rf "${dir}"
	if [ -n "${ipk}" ]; then rm -f "${ipk}"; fi
}
trap cleanup EXIT
case "${method}" in
install)
	got="$(sha256sum "${ipk}" | cut -d ' ' -f 1)"
	if [ "${got}" != "${want}" ]; then
		echo "install-tv: the upload's sha256 is ${got}, expected ${want}" >&2
		exit 1
	fi
	payload="{\"id\":\"${id}\",\"ipkUrl\":\"${ipk}\",\"subscribe\":true}"
	;;
remove) payload="{\"id\":\"${id}\",\"subscribe\":true}" ;;
*) exit 2 ;;
esac
# The installer replaces the files but leaves a running sender on the old binary, so it has to exit first.
running() { ps -ef | grep -E '[p]adwire-(service|sender)' | grep -qv defunct; }
if [ "${id}" = com.h3nc4.padwire ] && [ -d "${data_dir}" ] && running; then
	touch "${data_dir}/stop"
	i=0
	while running; do
		i=$((i + 1))
		if [ "${i}" -gt 10 ]; then
			echo "install-tv: the running sender did not exit within 10 s of its stop file" >&2
			exit 1
		fi
		sleep 1
	done
	echo "  sender stopped"
fi
mkfifo "${dir}/replies"
luna-send-pub -i -w 300000 "luna://com.webos.appInstallService/dev/${method}" "${payload}" </dev/zero >"${dir}/replies" 2>&1 &
pid=$!
last=""
while IFS= read -r line; do
	case "${line}" in
	*'"returnValue":false'* | *'"returnValue": false'*)
		echo "install-tv: ${method} refused: ${line}" >&2
		exit 1
		;;
	*) ;;
	esac
	state="$(printf '%s\n' "${line}" | sed -n 's/.*"state":"\([^"]*\)".*/\1/p')"
	if [ -n "${state}" ] && [ "${state}" != "${last}" ]; then
		echo "  ${state}"
		last="${state}"
	fi
	case "${state}" in
	*failed* | *FAILED*)
		echo "install-tv: ${method} failed: $(printf '%s\n' "${line}" | sed -n 's/.*"reason":"\([^"]*\)".*/\1/p')" >&2
		exit 1
		;;
	*installed* | *removed* | SUCCESS*) exit 0 ;;
	*) ;;
	esac
done <"${dir}/replies"
echo "install-tv: luna-send-pub ended before the ${method} finished" >&2
exit 1
EOF
)"

# The installer reads the real id from the package, so the id sent with the call only labels its replies.
install_ipk() {
	ipk="$1"
	[ -f "${ipk}" ] || die "no file ${ipk}"
	name="$(basename "${ipk}")"
	id="${name%%_*}"
	case "${id}" in
	"${name}" | "" | -* | *[!0-9A-Za-z.-]*) id="${app}" ;;
	*) ;;
	esac
	sum="${2:-}"
	if [ -z "${sum}" ]; then
		sum="$(sha256 "${ipk}")"
		check_sums "${ipk}" "${sum}"
	fi
	remote="${temp}/padwire-$$.ipk"
	on_screen "test -d ${temp} || mkdir -p ${temp}" </dev/null
	if ! scp -q -i "${key}" -P 9922 -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o LogLevel=ERROR \
		-o StrictHostKeyChecking=yes -o UserKnownHostsFile="\"${known}\"" \
		-o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedKeyTypes=+ssh-rsa \
		"${ipk}" "prisoner@${scp_host}:${remote}" </dev/null; then
		on_screen "rm -f ${remote}" </dev/null
		die "the upload of ${ipk} failed"
	fi
	echo "installing ${name}, sha256 ${sum}"
	printf '%s\n' "${appinstall_job}" | on_screen "sh -s -- install ${id} ${remote} ${sum}"
	if [ "${id}" = "${app}" ]; then on_screen "${make_data}" </dev/null; fi
}

remove_app() {
	id="${1:-${app}}"
	case "${id}" in
	"" | -* | *[!0-9A-Za-z.-]*) die "${id} is not an app id" ;;
	"${app}") boot_hook unregister ;;
	*) ;;
	esac
	echo "removing ${id}"
	printf '%s\n' "${appinstall_job}" | on_screen "sh -s -- remove ${id}"
}

read_key() {
	if [ "${1:-}" = "--psk-file" ]; then
		file="${2:?usage: psk --psk-file FILE}"
		psk="$(tr -d '[:space:]' <"${file}")"
	elif [ -n "${1:-}" ]; then
		usage
	elif [ -n "${PADWIRE_PSK:-}" ]; then
		psk="$(printf '%s' "${PADWIRE_PSK}" | tr -d '[:space:]')"
	else
		die "pass --psk-file FILE or set PADWIRE_PSK, see docs/install.md"
	fi
	case "${psk}" in
	*[!0-9a-fA-F]*) bad=1 ;;
	*) bad=0 ;;
	esac
	if [ "${bad}" = 1 ] || [ "${#psk}" != 64 ]; then
		die "the key must be 64 hex characters"
	fi
	printf '%s\n' "${psk}"
}

write_psk() {
	new="${data_dir}/psk.new"
	# The key goes over stdin alone, so no command line on either end holds it.
	# webOS's devmode.sh makes it 0777 again at every boot.
	printf '%s\n' "$1" | on_screen "umask 077 && ${make_data} && cat >${new} && test -s ${new} && chmod 640 ${new} && mv -f ${new} ${data_dir}/psk && ls -l ${data_dir}/psk"
}

check_address() {
	# A loose check here, since the sender parses the address strictly and logs why it refuses one.
	newline='
'
	case "$1" in
	*"${newline}"*) false ;;
	*) printf '%s\n' "$1" | grep -Eqx '[0-9A-Za-z.-]+(:[0-9]+)?|[0-9A-Fa-f:]+|\[[0-9A-Fa-f:]+\](:[0-9]+)?' ;;
	esac || die "the address must be HOST[:PORT], with brackets around an IPv6 address followed by a port"
}

write_receiver() {
	new="${data_dir}/receiver.new"
	printf '%s\n' "$1" | on_screen "umask 022 && ${make_data} && cat >${new} && test -s ${new} && mv -f ${new} ${data_dir}/receiver && cat ${data_dir}/receiver"
}

# luna-send-pub exits without a reply when its stdin is closed, so /dev/zero holds it open.
luna_once() {
	on_screen "luna-send-pub -n 1 -w $1 luna://$2 '$3' </dev/zero; echo" </dev/null
}

# ls-hubd starts the service on the first call and leaves one copy running after it.
start_service() {
	luna_once 3000 "${service}/start" '{}'
}

# The boot hook's own bus identity may create the activity, which luna-send-pub may not.
boot_hook() {
	luna_once 6000 "${boot}/$1" '{}'
}

wait_running() {
	running="$(on_screen "for i in 1 2 3 4 5; do ps -ef | grep '[p]adwire-service' | grep -qv defunct && echo yes && exit 0; sleep 1; done; echo no" </dev/null)"
	[ "${running}" = yes ] || die "the sender is not running on the screen, run install-tv.sh check"
	echo "the sender is running on the screen"
}

# The fallback, which takes the screen off HDMI while the app is in front.
start_app() {
	luna_once 6000 com.webos.applicationManager/launch "{\"id\":\"${app}\",\"params\":{}}"
}

case "$1" in
all)
	case "$#" in
	3) ipk="" ;;
	4)
		ipk="$2"
		shift
		[ -f "${ipk}" ] || die "no file ${ipk}"
		;;
	*) usage ;;
	esac
	psk="$(read_key --psk-file "$2")"
	check_address "$3"
	if [ -z "${ipk}" ]; then
		fetch_release
		ipk="${release_ipk}"
	fi
	sum="$(sha256 "${ipk}")"
	check_sums "${ipk}" "${sum}"
	setup
	install_ipk "${ipk}" "${sum}"
	write_psk "${psk}"
	write_receiver "$3"
	boot_hook register
	start_service
	wait_running
	;;
setup)
	if [ "${2:-}" = "--key" ]; then
		setup "${3:?usage: setup --key FILE}"
	elif [ -n "${2:-}" ]; then
		usage
	else
		setup
	fi
	;;
install)
	ipk="${2:-}"
	if [ -z "${ipk}" ]; then
		fetch_release
		ipk="${release_ipk}"
	fi
	install_ipk "${ipk}"
	[ "${id}" = "${app}" ] || exit 0
	boot_hook register
	ready="$(on_screen "test -f ${data_dir}/psk && test -f ${data_dir}/receiver && echo yes || echo no" </dev/null)"
	if [ "${ready}" = yes ]; then
		start_service
		wait_running
	else
		echo "the key or the receiver address is missing on the screen, run install-tv.sh psk and receiver, then start"
	fi
	;;
uninstall)
	installed="$(on_screen "test -d ${app_dir} && echo yes || echo no" </dev/null)"
	if [ "${installed}" = yes ]; then
		remove_app
	else
		echo "padwire is not installed on the screen"
	fi
	on_screen "rm -rf ${data_dir}; ! test -e ${data_dir}" </dev/null
	rm -f "${key}" "${known}"
	rmdir "${dir}" 2>/dev/null || true
	echo "removed padwire from the screen and its key from ${dir}"
	;;
remove) remove_app "${2:-}" ;;
boot)
	case "${2:-on}" in
	on) boot_hook register ;;
	off) boot_hook unregister ;;
	*) usage ;;
	esac
	;;
psk)
	shift
	# Read first, since a failure inside a pipe would still send an empty key.
	psk="$(read_key "$@")"
	write_psk "${psk}"
	;;
receiver)
	address="${2:?usage: receiver HOST[:PORT]}"
	check_address "${address}"
	write_receiver "${address}"
	;;
start)
	method="${2:-service}"
	case "${method}" in
	service | app) "start_${method}" ;;
	*) usage ;;
	esac
	;;
check)
	on_screen "cat /var/luna/preferences/last_foreground_app_id.json; echo; ps -ef | grep '[p]adwire-s'; ls -l ${data_dir}/psk; cat ${data_dir}/receiver; for f in ${data_dir}/sender-*.log ${boot_dir}/boot-*.log; do [ -f \"\$f\" ] || continue; echo \"== \$f\"; tail -n 20 \"\$f\"; done; true" </dev/null
	;;
stop)
	on_screen "touch ${stop_file}" </dev/null
	;;
*) usage ;;
esac

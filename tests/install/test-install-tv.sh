#!/bin/sh
# Runs in a client container on the rig network with the screen at SCREEN, and with /it/install-tv.sh stamped VERSION by the release at RELEASE.
set -u -o pipefail
export PADWIRE_TV_HOST="${SCREEN:?}"
export PADWIRE_TV_DIR=/tmp/state
absent="${ABSENT:?}"
release="${RELEASE:?}"
rel_version="${VERSION:?}"
it="sh /it/install-tv.sh"
pass="${PASS:?}"
app=/media/developer/apps/usr/palm/applications/com.h3nc4.padwire
data=/media/developer/apps/var/lib/com.h3nc4.padwire
hook=/media/developer/apps/usr/palm/services/com.h3nc4.padwire.boot
release_key=3BC15CA502A834A6927527DA6B8614EABCBC4AA4
fail=0
n=0
check() {
	n=$((n + 1))
	if [ "$1" = "$2" ]; then
		echo "ok   $3"
	else
		echo "FAIL $3: got '$1', want '$2'"
		fail=1
	fi
}
has() {
	case "$1" in
	*"$2"*) echo yes ;;
	*) echo no ;;
	esac
}
fetch() {
	if command -v curl >/dev/null; then
		curl -fsS "$1"
	else
		wget -qO- "$1"
	fi
}
tv() {
	ssh -n -i "${PADWIRE_TV_DIR}/key" -p 9922 -o BatchMode=yes -o LogLevel=ERROR -o UserKnownHostsFile="${PADWIRE_TV_DIR}/known_hosts" \
		-o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedKeyTypes=+ssh-rsa "prisoner@${PADWIRE_TV_HOST}" "$1"
}
calls() { tv 'cat /var/log/luna/calls 2>/dev/null'; }
# The service the fake installs sleeps in fractions of a second, which this leaves out.
leftovers() {
	sleep 1
	tv 'ls -A /media/developer/temp; ls -d /tmp/padwire.* 2>/dev/null; ps -o pid,ppid,args | grep -E "luna-send-pub|sleep [0-9]+$" | grep -v grep' | tr '\n' ' '
}
now() { date +%s; }
# A package the fake accepts starts with the ar header of an .ipk.
ipk_file() {
	printf '!<arch>\ndebian-binary   ' >"$1"
	head -c 200000 /dev/urandom >>"$1"
}
host_fp=$(fetch "http://${PADWIRE_TV_HOST}:9991/hostkey.pub" | ssh-keygen -l -f - | awk '{print $2}')
client_fp=$(fetch "http://${PADWIRE_TV_HOST}:9991/client.pub" | ssh-keygen -l -f - | awk '{print $2}')
shell=$(readlink -f /bin/sh)
version=$(ssh -V 2>&1)
echo "info shell: ${shell}, ${version}"

out=$(${it} 2>&1)
check "$?" 2 "no command prints usage and exits 2"
out=$(PADWIRE_TV_HOST=-oProxyCommand=x ${it} check 2>&1)
check "$?" 1 "option-like host refused"
out=$(${it} check 2>&1)
check "$?" 1 "check before setup exits 1"
got=$(has "${out}" "run setup first")
check "${got}" yes "check before setup says to run setup"

# A watcher scans every argv for the passphrase while setup runs.
watch_start() {
	rm -f /tmp/stop /tmp/watch
	(
		s=0 h=0
		while [ ! -e /tmp/stop ]; do
			for f in /proc/[0-9]*/cmdline; do
				args=$(tr '\0' ' ' 2>/dev/null <"${f}")
				case "${args}" in *"${pass}"*) h=$((h + 1)) ;; *) ;; esac
			done
			s=$((s + 1))
		done
		echo "${s} ${h}" >/tmp/watch
	) &
	watcher=$!
}
watch_stop() {
	touch /tmp/stop
	wait "${watcher}"
	read -r scans hits </tmp/watch
}

watch_start
out=$(printf '%s\n' "${pass}" | ${it} setup 2>&1)
rc=$?
watch_stop
check "${rc}" 0 "setup with passphrase on stdin exits 0"
got=$(has "${out}" "connected as prisoner")
check "${got}" yes "setup logs in as prisoner"
got=$(has "${out}" "${host_fp}")
check "${got}" yes "setup shows the host key fingerprint ${host_fp}"
got=$(ssh-keygen -l -f "${PADWIRE_TV_DIR}/known_hosts" | awk '{print $2}')
check "${got}" "${host_fp}" "known_hosts holds the screen's host key"
got=$(wc -l <"${PADWIRE_TV_DIR}/known_hosts" | tr -d ' ')
check "${got}" 1 "known_hosts has one line"
got=$(stat -c %a "${PADWIRE_TV_DIR}/key")
check "${got}" 600 "key mode 600"
got=$(stat -c %a "${PADWIRE_TV_DIR}")
check "${got}" 700 "state dir mode 700"
got=$(head -n 1 "${PADWIRE_TV_DIR}/key")
check "${got}" "-----BEGIN OPENSSH PRIVATE KEY-----" "key rewritten unencrypted"
got=$(ssh-keygen -y -P '' -f "${PADWIRE_TV_DIR}/key" >/dev/null 2>&1 && echo opens)
check "${got}" opens "key opens with no passphrase"
got=$(ssh-keygen -l -f "${PADWIRE_TV_DIR}/key" | awk '{print $2}')
check "${got}" "${client_fp}" "key is the screen's authorized key"
got=$(cd "${PADWIRE_TV_DIR}" && find . -mindepth 1 | sort | tr '\n' ' ')
check "${got}" "./key ./known_hosts " "no part, askpass or .new file left"
got=$(has "${out}" "${pass}")
check "${got}" no "setup output holds no passphrase"
check "${hits}" 0 "passphrase in no argv over ${scans} scans"
watch_start
sh -c 'sleep 1; :' "${pass}"
watch_stop
got=$(test "${hits}" -ge 1 && echo seen)
check "${got}" seen "watcher catches a control argv, ${hits} hits in ${scans} scans"
got=$(ssh -n -i "${PADWIRE_TV_DIR}/key" -p 9922 -o IdentitiesOnly=yes -o BatchMode=yes -o UserKnownHostsFile="${PADWIRE_TV_DIR}/known_hosts" \
	"prisoner@${PADWIRE_TV_HOST}" true >/dev/null 2>&1
echo $?)
check "${got}" 255 "screen refuses a client without +ssh-rsa"

cp "${PADWIRE_TV_DIR}/known_hosts" /tmp/known.saved
out=$(printf 'AAAAAA\n' | ${it} setup 2>&1)
check "$?" 1 "wrong passphrase exits 1"
got=$(cmp -s /tmp/known.saved "${PADWIRE_TV_DIR}/known_hosts" && echo same)
check "${got}" same "wrong passphrase keeps the old known_hosts"
got=$(cd "${PADWIRE_TV_DIR}" && find . -mindepth 1 | sort | tr '\n' ' ')
check "${got}" "./key ./known_hosts " "wrong passphrase leaves no stray file"
out=$(printf 'abc\n' | ${it} setup 2>&1)
check "$?" 1 "malformed passphrase exits 1"
got=$(has "${out}" "6 letters and digits")
check "${got}" yes "malformed passphrase says what it should be"
out=$(${it} setup </dev/null 2>&1)
check "$?" 1 "empty stdin exits 1"
out=$(printf '%s\n' "${pass}" | PADWIRE_TV_HOST="${absent}" ${it} setup 2>&1)
check "$?" 1 "no Key Server exits 1"
got=$(has "${out}" "is Key Server on?")
check "${got}" yes "no Key Server is named"

# Under a controlling tty the passphrase is typed after the prompt, with echo off.
rm -rf /tmp/ttystate
{
	sleep 3
	printf '%s\n' "${pass}"
	sleep 5
} | script -qec "PADWIRE_TV_DIR=/tmp/ttystate sh /it/install-tv.sh setup" /dev/null >/tmp/tty.out 2>&1
check "$?" 0 "setup under a tty exits 0"
tty_out=$(cat /tmp/tty.out)
got=$(has "${tty_out}" "Key Server passphrase:")
check "${got}" yes "setup under a tty prompts"
got=$(grep -c "${pass}" /tmp/tty.out)
check "${got}" 0 "typed passphrase not echoed"
got=$(test -s /tmp/ttystate/key && echo yes)
check "${got}" yes "key written under a tty"

out=$(${it} setup --key "${PADWIRE_TV_DIR}/key" 2>&1)
check "$?" 0 "setup --key exits 0"
got=$(has "${out}" "${host_fp}")
check "${got}" yes "setup --key shows the fingerprint"

ipk=/tmp/com.example.demo_1.0.0_all.ipk
ipk_file "${ipk}"
sum=$(sha256sum "${ipk}" | cut -d ' ' -f 1)
t0=$(now)
out=$(${it} install "${ipk}" 2>&1)
rc=$?
t1=$(now)
check "${rc}" 0 "install exits 0"
echo "${out}" | sed 's/^/     | /'
got=$(has "${out}" "  installed")
check "${got}" yes "install reports installed"
got=$(has "${out}" "sha256 ${sum}")
check "${got}" yes "install shows the package's sha256"
got=$(has "${out}" "no SHA256SUMS beside")
check "${got}" yes "install without SHA256SUMS warns"
got=$(test $((t1 - t0)) -lt 10 && echo fast)
check "${got}" fast "install returns without waiting for luna-send-pub's timeout, $((t1 - t0)) s"
got=$(tv 'sha256sum /media/developer/apps/usr/palm/applications/com.example.demo/installed.ipk' | cut -d ' ' -f 1)
check "${got}" "${sum}" "the installer got the whole upload"
got=$(leftovers)
check "${got}" "" "no upload, fifo dir or luna-send-pub left on the screen"
c=$(calls)
got=$(has "${c}" "i=1 n=0 w=300000 luna://com.webos.appInstallService/dev/install {\"id\":\"com.example.demo\",\"ipkUrl\":\"/media/developer/temp/padwire-")
check "${got}" yes "install call carries the id and the upload path"
got=$(printf '%s\n' "${c}" | tail -n 1 | grep -c dev/install)
check "${got}" 1 "install of another package leaves padwire's boot hook alone"

renamed=/tmp/my\ package.ipk
cp "${ipk}" "${renamed}"
out=$(${it} install "${renamed}" 2>&1)
check "$?" 0 "install of a renamed file exits 0"
got=$(calls | grep dev/install | tail -n 1 | grep -c '"id":"com.h3nc4.padwire"')
check "${got}" 1 "a renamed file is labelled with padwire's id"
got=$(calls | tail -n 1)
check "${got}" 'i=0 n=1 w=6000 luna://com.h3nc4.padwire.boot/register {}' "padwire's package registers the boot hook with stdin open"
got=$(has "${out}" "the key or the receiver address is missing on the screen")
check "${got}" yes "install of padwire without a key says to write it"
got=$(calls | grep -c padwire.service/start)
check "${got}" 0 "install of padwire without a key leaves the sender off"
got=$(tv "stat -c '%U %a' ${app}")
check "${got}" "root 755" "the installer leaves the app folder root-owned and 0755, as the screen's does"
got=$(tv "stat -c '%U %G %a' ${data}")
check "${got}" "prisoner devmode 770" "install of padwire makes the key's folder for the shell's group"

mkdir -p /tmp/shim
printf '#!/bin/sh\necho 0000000000000000000000000000000000000000000000000000000000000000  -\n' >/tmp/shim/sha256sum
chmod 755 /tmp/shim/sha256sum
out=$(PATH="/tmp/shim:${PATH}" ${it} install "${ipk}" 2>&1)
check "$?" 1 "sha256 mismatch on the screen exits 1"
got=$(has "${out}" "the upload's sha256 is ${sum}")
check "${got}" yes "mismatch names the upload's sha256"
got=$(leftovers)
check "${got}" "" "mismatch leaves nothing on the screen"

bad=/tmp/com.example.bad_1.0.0_all.ipk
printf 'not an ar archive\n' >"${bad}"
out=$(${it} install "${bad}" 2>&1)
check "$?" 1 "install failed exits 1"
got=$(has "${out}" "install failed: IPK Extraction Failure")
check "${got}" yes "install failed reports the reason"
got=$(leftovers)
check "${got}" "" "install failed leaves nothing on the screen"

den=/tmp/com.example.denied_1.0.0_all.ipk
cp "${ipk}" "${den}"
out=$(${it} install "${den}" 2>&1)
check "$?" 1 "returnValue false exits 1"
got=$(has "${out}" "install refused")
check "${got}" yes "returnValue false is reported"
got=$(leftovers)
check "${got}" "" "returnValue false leaves nothing on the screen"

early=/tmp/com.example.early_1.0.0_all.ipk
cp "${ipk}" "${early}"
out=$(${it} install "${early}" 2>&1)
check "$?" 1 "luna-send-pub ending early exits 1"
got=$(has "${out}" "ended before the install finished")
check "${got}" yes "early end is reported"
got=$(leftovers)
check "${got}" "" "early end leaves nothing on the screen"

out=$(${it} install /tmp/nothing.ipk 2>&1)
check "$?" 1 "missing ipk exits 1"

# A release folder holds the .ipk beside a SHA256SUMS of it and, when signed, its SHA256SUMS.asc.
rel=/tmp/release
mkdir -p "${rel}"
rel_ipk="${rel}/com.example.signed_1.0.0_all.ipk"
cp "${ipk}" "${rel_ipk}"
installs() { tv 'grep -c . /var/log/luna/installs'; }
printf '%s  %s\n' "${sum}" "$(basename "${rel_ipk}")" >"${rel}/SHA256SUMS"
out=$(${it} install "${rel_ipk}" 2>&1)
check "$?" 0 "install listed in SHA256SUMS exits 0"
got=$(has "${out}" "matches SHA256SUMS")
check "${got}" yes "install says the package matches SHA256SUMS"
got=$(has "${out}" "signature on SHA256SUMS was not checked")
check "${got}" yes "install without SHA256SUMS.asc warns"
before=$(installs)
printf '%s  %s\n' "$(printf '%064d' 0)" "$(basename "${rel_ipk}")" >"${rel}/SHA256SUMS"
out=$(${it} install "${rel_ipk}" 2>&1)
check "$?" 1 "install with another hash in SHA256SUMS exits 1"
got=$(has "${out}" "does not match its hash in SHA256SUMS")
check "${got}" yes "hash mismatch is named"
printf '%s  other.ipk\n' "${sum}" >"${rel}/SHA256SUMS"
out=$(${it} install "${rel_ipk}" 2>&1)
check "$?" 1 "install missing from SHA256SUMS exits 1"
got=$(has "${out}" "SHA256SUMS has no entry for")
check "${got}" yes "missing entry is named"
got=$(installs)
check "${got}" "${before}" "a refused package never reaches the installer"
got=$(leftovers)
check "${got}" "" "a refused package is never uploaded"

printf '%s  %s\n' "${sum}" "$(basename "${rel_ipk}")" >"${rel}/SHA256SUMS"
export GNUPGHOME=/tmp/gnupg
mkdir -m 700 "${GNUPGHOME}"
gpg --batch --quiet --passphrase '' --quick-gen-key 'rig <rig@example.invalid>' default default never 2>/dev/null
gpg --batch --quiet --armor --detach-sign -o "${rel}/SHA256SUMS.asc" "${rel}/SHA256SUMS"
out=$(${it} install "${rel_ipk}" 2>&1)
check "$?" 1 "a good signature by another key exits 1"
got=$(has "${out}" "no good signature by ${release_key}")
check "${got}" yes "a signature by another key is refused"
printf '%s  %s\n' "${sum}" "$(basename "${rel_ipk}")" >"${rel}/SHA256SUMS"
echo tampered >>"${rel}/SHA256SUMS"
out=$(${it} install "${rel_ipk}" 2>&1)
check "$?" 1 "a SHA256SUMS changed after signing exits 1"
got=$(installs)
check "${got}" "${before}" "a refused signature never reaches the installer"
# A gpg shim reports a good signature by the release key, whose private half the rig lacks.
printf '%s  %s\n' "${sum}" "$(basename "${rel_ipk}")" >"${rel}/SHA256SUMS"
mkdir -p /tmp/gpgshim
printf '#!/bin/sh\necho "[GNUPG:] VALIDSIG 0123 2026-01-01 0 4 0 1 10 00 %s"\n' "${release_key}" >/tmp/gpgshim/gpg
chmod 755 /tmp/gpgshim/gpg
out=$(PATH="/tmp/gpgshim:${PATH}" ${it} install "${rel_ipk}" 2>&1)
check "$?" 0 "a good signature by the release key exits 0"
got=$(has "${out}" "gpg checked the signature on SHA256SUMS")
check "${got}" yes "a good signature is reported"
printf '#!/bin/sh\necho "[GNUPG:] VALIDSIG 0123 2026-01-01 0 4 0 1 10 00 %s"\nexit 1\n' "${release_key}" >/tmp/gpgshim/gpg
out=$(PATH="/tmp/gpgshim:${PATH}" ${it} install "${rel_ipk}" 2>&1)
check "$?" 1 "a failed gpg run exits 1 whatever it printed"
unset GNUPGHOME
rm -f "${rel}/SHA256SUMS.asc"
printf '#!/bin/sh\necho "[GNUPG:] VALIDSIG 0123 2026-01-01 0 4 0 1 10 00 %s"\n' "${release_key}" >/tmp/gpgshim/gpg

# Without an .ipk, install takes the one the release lists. These all fail before anything reaches the screen.
before=$(installs)
out=$(sh /it/install-tv-tree.sh install 2>&1)
check "$?" 1 "install from a copy of the tree that names no release exits 1"
got=$(has "${out}" "names no release")
check "${got}" yes "a copy of the tree says it names no release"
out=$(${it} install 2>&1)
check "$?" 1 "install from GitHub, which the rig cannot reach, exits 1"
got=$(has "${out}" "could not download https://github.com/h3nc4/padwire/releases/download/v${rel_version}/SHA256SUMS")
check "${got}" yes "the stamped script downloads from the release of its own version"
out=$(PADWIRE_RELEASE_URL="${release}" ${it} install 2>&1)
check "$?" 1 "a release whose signature gpg refuses exits 1"
got=$(has "${out}" "no good signature by ${release_key}")
check "${got}" yes "the release's signature is checked"
out=$(PADWIRE_RELEASE_URL="${release%/*}/bad" PATH="/tmp/gpgshim:${PATH}" ${it} install 2>&1)
check "$?" 1 "a release .ipk that does not match SHA256SUMS exits 1"
got=$(has "${out}" "does not match its hash in SHA256SUMS")
check "${got}" yes "the downloaded .ipk is checked against SHA256SUMS"
out=$(PADWIRE_RELEASE_URL="${release%/*}/v0.0.0" ${it} install 2>&1)
check "$?" 1 "a release URL with nothing there exits 1"
got=$(installs)
check "${got}" "${before}" "a refused download never reaches the installer"
got=$(leftovers)
check "${got}" "" "a refused download is never uploaded"
got=$(find /tmp -maxdepth 1 -name 'tmp.*')
check "${got}" "" "a refused download leaves no temp folder"

t0=$(now)
out=$(${it} remove com.example.demo 2>&1)
rc=$?
t1=$(now)
check "${rc}" 0 "remove exits 0"
got=$(has "${out}" "  removed")
check "${got}" yes "remove reports removed"
got=$(test $((t1 - t0)) -lt 10 && echo fast)
check "${got}" fast "remove returns at once, $((t1 - t0)) s"
got=$(tv 'test -d /media/developer/apps/usr/palm/applications/com.example.demo && echo still || echo gone')
check "${got}" gone "remove took the app away"
got=$(calls | grep -c boot/unregister)
check "${got}" 0 "remove of another app leaves the boot hook alone"
got=$(leftovers)
check "${got}" "" "remove leaves nothing on the screen"
out=$(${it} remove 'x;id' 2>&1)
check "$?" 1 "remove refuses a bad id"

k=$(printf '%064d' 7)
printf '%s\n' "${k}" >/tmp/psk
out=$(${it} psk --psk-file /tmp/psk 2>&1)
check "$?" 0 "psk exits 0"
got=$(tv "stat -c %a ${data}/psk")
check "${got}" 640 "psk mode 640"
got=$(tv "cat ${data}/psk")
check "${got}" "${k}" "psk content"
printf 'abc\n' >/tmp/badpsk
out=$(${it} psk --psk-file /tmp/badpsk 2>&1)
check "$?" 1 "bad psk exits 1"
out=$(PADWIRE_PSK="${k}" ${it} psk 2>&1)
check "$?" 0 "psk from PADWIRE_PSK exits 0"
out=$(${it} receiver 192.0.2.10:47400 2>&1)
check "$?" 0 "receiver exits 0"
check "${out}" "192.0.2.10:47400" "receiver echoes the address"
out=$(${it} receiver 'a b' 2>&1)
check "$?" 1 "bad address exits 1"
for c in "start" "start app" "boot" "boot off"; do
	# shellcheck disable=SC2086 # each entry is a command and its argument
	out=$(${it} ${c} 2>&1)
	check "$?" 0 "${c} exits 0"
	got=$(has "${out}" '"returnValue":true')
	check "${got}" yes "${c} gets a reply, stdin held open"
done
c=$(calls | tail -n 4)
got=$(has "${c}" 'luna://com.h3nc4.padwire.service/start {}')
check "${got}" yes "start calls the service"
got=$(has "${c}" 'luna://com.webos.applicationManager/launch {"id":"com.h3nc4.padwire","params":{}}')
check "${got}" yes "start app calls launch"
got=$(has "${c}" 'luna://com.h3nc4.padwire.boot/unregister {}')
check "${got}" yes "boot off unregisters"
got=$(calls | grep -c closed-stdin)
check "${got}" 0 "no call ran with stdin closed"
got=$(tv "ls ${hook}/boot-*.log 2>/dev/null | wc -l" | tr -d ' ')
check "${got}" 0 "the screen has no boot log yet"
got=$(tv "touch ${hook}/boot-6227.log 2>/dev/null && echo written || echo refused")
check "${got}" refused "the boot hook's folder stays closed to the shell until a boot"
out=$(${it} check 2>&1)
check "$?" 0 "check without a boot log exits 0"
got=$(has "${out}" "com.webos.app.hdmi2")
check "${got}" yes "check shows the input in front"
got=$(has "${out}" "sender started")
check "${got}" yes "check shows the sender log"
got=$(has "${out}" "boot-*.log")
check "${got}" no "check names no unmatched boot log"
tv "doas -n /usr/bin/luna-send-pub --root boot com.h3nc4.padwire"
out=$(${it} check 2>&1)
check "$?" 0 "check with a boot log exits 0"
got=$(has "${out}" "start from com.h3nc4.padwire.boot")
check "${got}" yes "check shows the boot log from the hook's folder"
out=$(PADWIRE_TV_HOST="${absent}" ${it} check 2>&1)
got=$(test "$?" -ne 0 && echo failed)
check "${got}" failed "check of a screen it cannot reach fails"
out=$(${it} stop 2>&1)
check "$?" 0 "stop exits 0"
got=$(tv "test -f ${data}/stop && echo yes")
check "${got}" yes "stop touched the stop file"

# The screen's installer leaves a running sender on the old binary, so install has to stop it and start the new one.
running() { tv "ps -eo pid,args | grep '[p]adwire-service' | grep -v defunct | awk '{ printf \"%s \", \$1 }'"; }
started() { tv "grep '^started' ${data}/sender-runs | tail -n 1 | cut -d ' ' -f $1"; }
out=$(PADWIRE_RELEASE_URL="${release}/" PATH="/tmp/gpgshim:${PATH}" ${it} install 2>&1)
check "$?" 0 "install from the release exits 0"
echo "${out}" | sed 's/^/     | /'
got=$(has "${out}" "downloaded com.h3nc4.padwire_${rel_version}_arm.ipk from ${release}")
check "${got}" yes "install names the package it downloaded"
got=$(has "${out}" "com.h3nc4.padwire_${rel_version}_arm.ipk matches SHA256SUMS")
check "${got}" yes "the downloaded .ipk matches SHA256SUMS"
got=$(has "${out}" "the sender is running on the screen")
check "${got}" yes "install with the key and address in place starts the sender"
fetch "${release}/SHA256SUMS" >/tmp/release.sums
release_sum=$(awk '/\.ipk$/ { print $1 }' /tmp/release.sums)
got=$(started 3)
check "${got}" "${release_sum}" "the running sender came from the release's .ipk"
old=$(started 2)
got=$(running)
check "${got}" "${old} " "one sender running, pid ${old}"
got=$(find /tmp -maxdepth 1 -name 'tmp.*')
check "${got}" "" "install removes the downloaded release"

newer=/tmp/com.h3nc4.padwire_9.9.9_arm.ipk
ipk_file "${newer}"
newer_sum=$(sha256sum "${newer}")
newer_sum="${newer_sum%% *}"
out=$(${it} install "${newer}" 2>&1)
check "$?" 0 "install over a running sender exits 0"
echo "${out}" | sed 's/^/     | /'
got=$(has "${out}" "sender stopped")
check "${got}" yes "install stopped the running sender"
got=$(tv "grep -c '^stopped ${old} ${release_sum}\$' ${data}/sender-runs")
check "${got}" 1 "the old sender, pid ${old}, exited before the install"
got=$(started 3)
check "${got}" "${newer_sum}" "the sender started last came from the new .ipk"
new=$(started 2)
got=$(running)
check "${got}" "${new} " "the new sender, pid ${new}, is the only one running"
got=$(test "${new}" != "${old}" && echo replaced)
check "${got}" replaced "the old sender process was replaced"

tv "nohup python3 -c 'import time; time.sleep(30)' padwire-sender </dev/null >/dev/null 2>&1 &"
before=$(installs)
out=$(${it} install "${newer}" 2>&1)
check "$?" 1 "install beside a sender that ignores its stop file exits 1"
got=$(has "${out}" "did not exit within 10 s")
check "${got}" yes "a sender that will not stop is named"
got=$(installs)
check "${got}" "${before}" "a sender that will not stop keeps the installer from running"
tv "pkill -f 'padwire-sender' || true; pkill -f padwire-service || true"

cp "${PADWIRE_TV_DIR}/known_hosts" /tmp/known.good
ssh-keygen -q -t rsa -N '' -f /tmp/other >/dev/null
other=$(cut -d ' ' -f 1,2 /tmp/other.pub)
printf '[%s]:9922 %s\n' "${PADWIRE_TV_HOST}" "${other}" >"${PADWIRE_TV_DIR}/known_hosts"
out=$(${it} check 2>&1)
check "$?" 255 "a changed host key is refused"
cp /tmp/known.good "${PADWIRE_TV_DIR}/known_hosts"

# all, with a fresh state dir that has spaces in its path.
tv_dir_calls=$(calls | wc -l)
export PADWIRE_TV_DIR="/tmp/a b/tv"
out=$(printf '%s\n' "${pass}" | ${it} all "${ipk}" /tmp/badpsk 192.0.2.10 2>&1)
check "$?" 1 "all with a bad psk exits 1"
got=$(test -e "${PADWIRE_TV_DIR}" && echo made || echo none)
check "${got}" none "all checks the key before contacting the screen"
padwire_ipk="${rel}/com.h3nc4.padwire_1.0.0_arm.ipk"
cp "${ipk}" "${padwire_ipk}"
printf '%s  %s\n' "$(printf '%064d' 0)" "$(basename "${padwire_ipk}")" >"${rel}/SHA256SUMS"
out=$(printf '%s\n' "${pass}" | ${it} all "${padwire_ipk}" /tmp/psk 192.0.2.11:47401 2>&1)
check "$?" 1 "all with a package that fails SHA256SUMS exits 1"
got=$(test -e "${PADWIRE_TV_DIR}" && echo made || echo none)
check "${got}" none "all checks SHA256SUMS before contacting the screen"
printf '%s  %s\n' "${sum}" "$(basename "${padwire_ipk}")" >"${rel}/SHA256SUMS"
out=$(printf '%s\n' "${pass}" | ${it} all "${padwire_ipk}" /tmp/psk 192.0.2.11:47401 2>&1)
check "$?" 0 "all exits 0"
echo "${out}" | sed 's/^/     | /'
got=$(printf '%s\n' "${out}" | grep -c 'matches SHA256SUMS')
check "${got}" 1 "all checks SHA256SUMS once"
PADWIRE_TV_DIR=/tmp/state
c=$(calls | tail -n +$((tv_dir_calls + 1)) | sed 's/ {.*//; s/.*luna:\/\///' | tr '\n' ' ')
check "${c}" "com.webos.appInstallService/dev/install com.h3nc4.padwire.boot/register com.h3nc4.padwire.service/start " "all calls install, boot register, start in order"
got=$(tv "cat ${data}/receiver")
check "${got}" "192.0.2.11:47401" "all wrote the receiver"
got=$(tv "cat ${data}/psk")
check "${got}" "${k}" "all wrote the psk"
got=$(leftovers)
check "${got}" "" "all leaves nothing on the screen"

out=$(printf '%s\n' "${pass}" | PADWIRE_TV_DIR="/tmp/a b/tv" PADWIRE_RELEASE_URL="${release}" PATH="/tmp/gpgshim:${PATH}" ${it} all /tmp/psk 192.0.2.12:47402 2>&1)
check "$?" 0 "all without an .ipk installs the release's and exits 0"
got=$(has "${out}" "downloaded com.h3nc4.padwire_${rel_version}_arm.ipk")
check "${got}" yes "all without an .ipk downloads it"
got=$(has "${out}" "sender stopped")
check "${got}" yes "all stops the sender the last all started"
got=$(started 3)
check "${got}" "${release_sum}" "all leaves the release's sender running"
got=$(tv "cat ${data}/receiver")
check "${got}" "192.0.2.12:47402" "all from the release wrote the receiver"
out=$(${it} all /tmp/psk 2>&1)
check "$?" 2 "all with two arguments prints usage"

# uninstall removes the key here. The checks after it log in with a copy.
cp -R /tmp/state /tmp/probe
out=$(${it} uninstall 2>&1)
check "$?" 0 "uninstall exits 0"
echo "${out}" | sed 's/^/     | /'
got=$(test -e /tmp/state && echo kept || echo gone)
check "${got}" gone "uninstall removed the key and known_hosts here"
PADWIRE_TV_DIR=/tmp/probe
got=$(tv "test -e ${app} && echo present || echo gone")
check "${got}" gone "uninstall removed the package"
got=$(tv "test -e ${data} && echo present || echo gone")
check "${got}" gone "uninstall removed the key, the address and the logs"
got=$(tv 'test -f /var/log/luna/activity && echo present || echo gone')
check "${got}" gone "uninstall cancelled the boot activity"
got=$(running)
check "${got}" "" "uninstall stopped the sender"
out=$(PADWIRE_TV_DIR=/tmp/state ${it} uninstall 2>&1)
check "$?" 1 "uninstall again, with no key left, exits 1"
got=$(has "${out}" "run setup first")
check "${got}" yes "uninstall without a key says to run setup"
out=$(${it} uninstall 2>&1)
check "$?" 0 "uninstall where padwire is gone exits 0"
got=$(has "${out}" "not installed")
check "${got}" yes "uninstall says padwire is not installed"

echo "info ${n} checks"
exit "${fail}"

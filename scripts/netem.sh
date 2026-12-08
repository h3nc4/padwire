#!/bin/sh
# Impaired-network rig from docs/testing.md, run inside a throwaway privileged container.
set -eu

tx_ns=pw-tx
rx_ns=pw-rx
tx_dev=veth-tx
rx_dev=veth-rx
tx_addr=192.0.2.1
rx_addr=192.0.2.2
here=$(cd "$(dirname "$0")" && pwd)
state=""
ctl_pid=""
jobs=""

usage() {
	echo "usage: netem.sh <preset> <sender-cmd> <receiver-cmd>" >&2
	echo "       netem.sh selftest [preset...]" >&2
	echo "presets: lan wifi wifi-bad spikes outage" >&2
	exit 2
}

log() {
	echo "netem: $*" >&2
}

# Each value applies once per direction. A round trip pays the delay twice and both losses.
preset() {
	stall_every=0
	stall_len=0
	blackhole_at=0
	blackhole_len=0
	case "$1" in
	lan) delay=0.2 jitter=0.1 loss=0 reorder=0 ;;
	wifi) delay=3 jitter=2 loss=1 reorder=0 ;;
	wifi-bad) delay=5 jitter=20 loss=5 reorder=2 ;;
	spikes)
		delay=3 jitter=0 loss=1 reorder=0
		stall_every=2 stall_len=0.2
		;;
	outage)
		delay=0.2 jitter=0.1 loss=0 reorder=0
		blackhole_at=3 blackhole_len=2
		;;
	*) usage ;;
	esac
}

qdisc() {
	verb=$1
	shift
	tc -n "${tx_ns}" qdisc "${verb}" dev "${tx_dev}" "$@"
	tc -n "${rx_ns}" qdisc "${verb}" dev "${rx_dev}" "$@"
}

shape() {
	qdisc "$1" root handle 1: netem \
		delay "${delay}ms" "${jitter}ms" loss "${loss}%" reorder "${reorder}%"
}

plug() {
	python3 -I "${here}/netem/plug.py" "$@" "${tx_ns}:${tx_dev}" "${rx_ns}:${rx_dev}"
}

setup() {
	ip netns add "${tx_ns}"
	ip netns add "${rx_ns}"
	ip link add "${tx_dev}" netns "${tx_ns}" type veth peer name "${rx_dev}" netns "${rx_ns}"
	ip -n "${tx_ns}" addr add "${tx_addr}/24" dev "${tx_dev}"
	ip -n "${rx_ns}" addr add "${rx_addr}/24" dev "${rx_dev}"
	for ns in "${tx_ns}" "${rx_ns}"; do
		ip -n "${ns}" link set lo up
	done
	ip -n "${tx_ns}" link set "${tx_dev}" up
	ip -n "${rx_ns}" link set "${rx_dev}" up
	# Without NAPI, veth queues each packet on the sending CPU, so a burst the plug releases can land after a later packet.
	# GRO turns NAPI on, and veth takes netem's packets through it only when the sending end has TSO off.
	ip netns exec "${tx_ns}" ethtool -K "${tx_dev}" gro on tso off
	ip netns exec "${rx_ns}" ethtool -K "${rx_dev}" gro on tso off
	# A lost ARP reply stalls the queue for a second, so both ends know each other up front.
	tx_mac=$(ip netns exec "${tx_ns}" cat "/sys/class/net/${tx_dev}/address")
	rx_mac=$(ip netns exec "${rx_ns}" cat "/sys/class/net/${rx_dev}/address")
	ip -n "${tx_ns}" neigh replace "${rx_addr}" lladdr "${rx_mac}" dev "${tx_dev}" nud permanent
	ip -n "${rx_ns}" neigh replace "${tx_addr}" lladdr "${tx_mac}" dev "${rx_dev}" nud permanent
	shape add
	if [ "${stall_len}" != 0 ]; then
		qdisc add parent 1:1 handle 10: plug limit 10000
		plug release_indefinite
	fi
}

# Changes qdiscs on the preset's schedule, counted from the moment the commands start.
controller() {
	if [ "${stall_len}" != 0 ]; then
		exec python3 -I "${here}/netem/plug.py" stall "${stall_every}" "${stall_len}" \
			"${tx_ns}:${tx_dev}" "${rx_ns}:${rx_dev}"
	fi
	if [ "${blackhole_len}" != 0 ]; then
		sleep "${blackhole_at}"
		qdisc change root handle 1: netem loss 100%
		log "blackhole start"
		sleep "${blackhole_len}"
		shape change
		log "blackhole end"
	fi
}

# shellcheck disable=SC2329 # run by the EXIT trap, which shellcheck does not follow
cleanup() {
	status=$?
	trap - EXIT INT TERM HUP
	if [ -n "${ctl_pid}" ]; then
		kill "${ctl_pid}" 2>/dev/null || true
		wait "${ctl_pid}" 2>/dev/null || true
	fi
	for sig in TERM KILL; do
		pids=$(ip netns pids "${tx_ns}" 2>/dev/null || true; ip netns pids "${rx_ns}" 2>/dev/null || true)
		# The shell's own kill, since trixie-slim ships no kill binary for xargs to run.
		# shellcheck disable=SC2086 # one word per pid
		[ -z "${pids}" ] || kill "-${sig}" ${pids} 2>/dev/null || true
		tries=0
		while [ -n "${pids}" ] && [ "${tries}" -lt 30 ]; do
			sleep 0.1
			tries=$((tries + 1))
			pids=$(ip netns pids "${tx_ns}" 2>/dev/null || true; ip netns pids "${rx_ns}" 2>/dev/null || true)
		done
	done
	for pid in ${jobs}; do
		wait "${pid}" 2>/dev/null || true
	done
	for ns in "${tx_ns}" "${rx_ns}"; do
		ip netns del "${ns}" 2>/dev/null || true
	done
	if [ -n "${state}" ]; then
		rm -rf "${state}"
	fi
	exit "${status}"
}

start() {
	(
		st=0
		ip netns exec "$2" sh -c "$3" || st=$?
		echo "${st}" >"${state}/$1"
	) &
	jobs="${jobs} $!"
}

run() {
	tx_cmd=$1 rx_cmd=$2
	namespaces=$(ip netns list)
	if printf '%s\n' "${namespaces}" | grep -qE "^(${tx_ns}|${rx_ns})( |$)"; then
		log "namespaces from another run are still present"
		exit 1
	fi
	trap cleanup EXIT
	trap 'exit 130' INT
	trap 'exit 143' TERM
	trap 'exit 129' HUP
	state=$(mktemp -d)
	setup
	export NETEM_PRESET="${name}" NETEM_SENDER_ADDR="${tx_addr}" NETEM_RECEIVER_ADDR="${rx_addr}"
	controller &
	ctl_pid=$!
	start receiver "${rx_ns}" "${rx_cmd}"
	start sender "${tx_ns}" "${tx_cmd}"
	while [ ! -f "${state}/sender" ]; do
		if [ -f "${state}/receiver" ]; then
			rx_status=$(cat "${state}/receiver")
			if [ "${rx_status}" != 0 ]; then
				log "receiver exited with ${rx_status} before the sender"
				exit 1
			fi
		fi
		sleep 0.1
	done
	tx_status=$(cat "${state}/sender")
	rx_status=0
	if [ -f "${state}/receiver" ]; then
		rx_status=$(cat "${state}/receiver")
	fi
	if [ "${rx_status}" != 0 ]; then
		log "receiver exited with ${rx_status}"
		exit 1
	fi
	if [ "${tx_status}" != 0 ]; then
		log "sender exited with ${tx_status}"
	fi
	exit "${tx_status}"
}

selftest() {
	probe="${here}/netem/udpprobe.py"
	failed=""
	for p in "$@"; do
		preset "${p}"
		case "${p}" in
		spikes) seconds=9 ;;
		outage) seconds=8 ;;
		*) seconds=10 ;;
		esac
		dir=$(mktemp -d)
		log "self-test ${p} for ${seconds} s"
		"$0" "${p}" \
			"python3 -I '${probe}' run tx '${dir}' ${seconds}" \
			"python3 -I '${probe}' run rx '${dir}' ${seconds}"
		if ! python3 -I "${probe}" report "${dir}" "${p}" "${seconds}" \
			"${delay}" "${jitter}" "${loss}" "${reorder}" \
			"${stall_every}" "${stall_len}" "${blackhole_len}"; then
			failed="${failed} ${p}"
		fi
		rm -rf "${dir}"
	done
	if [ -n "${failed}" ]; then
		log "self-test failed:${failed}"
		exit 1
	fi
	log "self-test passed"
}

[ "$#" -ge 1 ] || usage
name=$1
shift
if [ "${name}" = selftest ]; then
	if [ "$#" -eq 0 ]; then
		set -- lan wifi wifi-bad spikes outage
	fi
	selftest "$@"
	exit
fi
[ "$#" -eq 2 ] || usage
preset "${name}"
run "$1" "$2"

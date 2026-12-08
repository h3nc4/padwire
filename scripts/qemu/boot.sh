#!/bin/sh
# Boots the 32-bit ARM guest from scripts/qemu/Dockerfile with a sender and the qemu test, and exits 1 unless the test passed.
set -eu -o pipefail

[ "$#" = 2 ] || {
	echo "usage: boot.sh <armv7 sender> <armv7 qemu test>" >&2
	exit 2
}
root=$(mktemp -d)
mkdir -p "${root}/bin" "${root}/lib" "${root}/proc" "${root}/sys" "${root}/dev" "${root}/tmp"
cp /opt/vm/busybox "${root}/bin/busybox"
cp /opt/vm/evdev.ko /opt/vm/uinput.ko "${root}/lib/"
cp /opt/vm/init "${root}/init"
cp "$1" "${root}/padwire-sender"
cp "$2" "${root}/padwire-qemu-test"
chmod 755 "${root}/init" "${root}/padwire-sender" "${root}/padwire-qemu-test"
(cd "${root}" && find . | cpio -o -H newc --quiet) >/tmp/initrd

console=/tmp/console
timeout 600 qemu-system-arm -M virt -cpu cortex-a15 -m 512 -display none -monitor none -no-reboot -nic none \
	-chardev "stdio,id=console,logfile=${console}" -serial chardev:console \
	-kernel /opt/vm/vmlinuz -initrd /tmp/initrd -append "console=ttyAMA0 quiet panic=-1"
if ! grep -q 'padwire-qemu status=0' "${console}"; then
	echo "boot.sh: the qemu test failed or never ran" >&2
	exit 1
fi

################################################################################
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

ARG QEMU=1:10.0.13+ds-0+deb13u1
ARG KERNEL=6.12.121-1
ARG BUSYBOX=1:1.37.0-6+b9

RUN dpkg --add-architecture armhf \
 && apt-get update \
 && apt-get install -y --no-install-recommends "qemu-system-arm=${QEMU}" cpio xz-utils \
 && mkdir /tmp/deb /opt/vm \
 && cd /tmp/deb \
 && apt-get download "linux-image-armmp:armhf=${KERNEL}" "busybox-static:armhf=${BUSYBOX}" \
 && image="$(dpkg-deb -f linux-image-armmp_*.deb Depends | cut -d' ' -f1)" \
 && abi="${image#linux-image-}" \
 && apt-get download "${image}:armhf=${KERNEL}" \
 && dpkg-deb -x "${image}"_*.deb kernel \
 && dpkg-deb -x busybox-static_*.deb busybox \
 && cp "kernel/boot/vmlinuz-${abi}" /opt/vm/vmlinuz \
 && xz -dc "kernel/usr/lib/modules/${abi}/kernel/drivers/input/evdev.ko.xz" >/opt/vm/evdev.ko \
 && xz -dc "kernel/usr/lib/modules/${abi}/kernel/drivers/input/misc/uinput.ko.xz" >/opt/vm/uinput.ko \
 && cp busybox/usr/bin/busybox /opt/vm/busybox \
 && cd / && rm -rf /tmp/deb /var/lib/apt/lists/*

COPY boot.sh init /opt/vm/

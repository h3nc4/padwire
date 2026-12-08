################################################################################
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f

RUN apk add --no-cache doas openssh-server openssh-sftp-server openssl procps python3
COPY screen-entry.sh /screen-entry.sh
COPY luna-send-pub /usr/bin/luna-send-pub
RUN chmod 755 /usr/bin/luna-send-pub
ENTRYPOINT ["/bin/sh", "/screen-entry.sh"]

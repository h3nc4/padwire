#!/bin/sh
# Plays a screen in Developer Mode, with Key Server on 9991 and sshd on 9922 offering ssh-rsa alone.
# Key Server also serves the host and client keys, which a real screen does not, so the tests can compare fingerprints.
set -eu -o pipefail
pass="${PASS:?}"
# The uids and the shared group measured on the screen, for the shell and the native service.
addgroup -g 5000 devmode
adduser -D -u 6227 -G devmode -s /bin/sh prisoner
adduser -D -H -u 6707 -G devmode -s /bin/sh service
echo 'prisoner:*' | chpasswd -e
mkdir -p /keys /srv /home/prisoner/.ssh
openssl genrsa -out /keys/dev 2048 2>/dev/null
ssh-keygen -y -f /keys/dev >/home/prisoner/.ssh/authorized_keys
chown -R prisoner /home/prisoner/.ssh
chmod 700 /home/prisoner/.ssh
P="${pass}" openssl rsa -traditional -aes128 -in /keys/dev -passout env:P -out /srv/webos_rsa 2>/dev/null
ssh-keygen -q -t rsa -b 2048 -N '' -f /etc/ssh/ssh_host_rsa_key
cp /etc/ssh/ssh_host_rsa_key.pub /srv/hostkey.pub
cp /home/prisoner/.ssh/authorized_keys /srv/client.pub
palm=/media/developer/apps/usr/palm
mkdir -p /media/developer/temp "${palm}/applications" "${palm}/services" /media/developer/apps/var/lib /var/luna/preferences /var/log/luna
chmod 1777 /media/developer/temp
chmod 0777 "${palm}/applications" "${palm}/services" /media/developer/apps/var/lib /var/log/luna
# The fake installs as root, as the screen's installer does, and the shell cannot write what it installs.
echo 'permit nopass prisoner as root cmd /usr/bin/luna-send-pub' >/etc/doas.d/luna.conf
echo '{"appId":"com.webos.app.hdmi2"}' >/var/luna/preferences/last_foreground_app_id.json
ssh-keygen -l -f /etc/ssh/ssh_host_rsa_key.pub | awk '{print "host key " $2}'
/usr/sbin/sshd -p 9922 -o HostKey=/etc/ssh/ssh_host_rsa_key -o HostKeyAlgorithms=ssh-rsa -o PubkeyAcceptedAlgorithms=ssh-rsa \
	-o KexAlgorithms=ecdh-sha2-nistp256,diffie-hellman-group14-sha1,diffie-hellman-group-exchange-sha256 \
	-o PasswordAuthentication=no -o KbdInteractiveAuthentication=no -o 'Subsystem sftp /usr/lib/ssh/sftp-server'
cd /srv && exec python3 -m http.server 9991

# Install in detail

The [README.md](../README.md) lists the commands. This page explains what each step checks and the options behind it.

## Requirements

On one LAN:

- an LG webOS screen with the Developer Mode app, signed in to an LG developer account, and the DualShock 4 paired to it
- a Windows PC with an administrator account, Windows PowerShell 5.1 or PowerShell 7, and the OpenSSH client from Settings, Optional features, which Windows 10 1809 and later include

The Linux route for the screen needs a Linux machine with OpenSSH and curl or wget, plus OpenSSL to make the key.

## Release files

A release holds six files: `install.ps1`, `install-tv.sh`, `padwire-receiver.exe`, the sender's `.ipk`, a `SHA256SUMS` of the first four and its signature `SHA256SUMS.asc`. The release step writes the release's version into both scripts. Each script then fetches the files of the release it came from. A rebuild of one commit gives the same bytes in every file except `SHA256SUMS.asc`, since a signature records when it was made.

The release key is `3BC15CA502A834A6927527DA6B8614EABCBC4AA4`, published at <https://h3nc4.com/dreamweaver.asc>. To check the files by hand on Linux, download all six into one folder and run:

    wget -qO- https://h3nc4.com/dreamweaver.asc | gpg --import
    gpg --verify SHA256SUMS.asc SHA256SUMS
    sha256sum -c SHA256SUMS

For a good download, gpg prints `Good signature from "Dreamweaver <me@h3nc4.com>"` and warns that the key is not certified with a trusted signature, which is expected.

## Download or files on disk

By default `install.ps1` downloads `SHA256SUMS`, `SHA256SUMS.asc`, `padwire-receiver.exe` and the `.ipk` from `https://github.com/h3nc4/padwire/releases/download/v<version>/`, into a new folder under the temp folder that only SYSTEM and Administrators can open, and deletes that folder once it has read them. `-ReceiverOnly` leaves out the `.ipk`, and `-ReleaseUrl` points at another folder with the same files.

The script uses files on disk instead when `padwire-receiver.exe` sits beside it, when `-Exe` or `-Ipk` names a file, or with `-Offline`. It then takes the receiver, the one `.ipk` and `SHA256SUMS` from its own folder, unless `-Exe` or `-Ipk` points elsewhere. Run that way, it only uses the LAN to the screen.

`install-tv.sh install` and `install-tv.sh all` work the same way on Linux. With no `.ipk` given, they fetch `SHA256SUMS`, its signature and the one `.ipk` it lists from the same release. They go into a folder from `mktemp -d`, which the script deletes on exit. `PADWIRE_RELEASE_URL` names another folder. An `.ipk` given on the command line is checked against the `SHA256SUMS` beside it.

A copy of either script from the source tree has a placeholder in place of a version. It works with files on disk, `-ReleaseUrl` or `PADWIRE_RELEASE_URL`, and refuses to guess a release.

## Checks before an install

Before it installs anything, `install.ps1` hashes `padwire-receiver.exe` and the `.ipk`, and refuses unless `SHA256SUMS` lists each with that hash. `install-tv.sh install` and `install-tv.sh all` do the same for the `.ipk`, before they contact the screen. Each installs the bytes it hashed: `install.ps1` writes the bytes it read, and the screen refuses an upload from `install-tv.sh` whose sha256 differs from the one checked, so a file swapped after the check is never installed.

When gpg is on the machine and `SHA256SUMS.asc` sits beside `SHA256SUMS`, both scripts also check the signature, and refuse unless gpg reports a good one by the release key. Import that key into gpg first, on Windows with `winget install GnuPG.Gpg4win` followed by `gpg --fetch-keys https://h3nc4.com/dreamweaver.asc`. Without gpg the scripts warn that the signature was not checked, and the manual check above is then the only check of it. A download always brings its `SHA256SUMS`. Files on disk without one get a warning and go in unchecked, which is the case for a build from source.

## Windows PC

ViGEmBus 1.22 or later is needed, since older releases include an updater that contacts the project's old domain. When the driver is missing, `install.ps1` installs it with `winget install ViGEm.ViGEmBus`, or stops and names that command when winget is absent.

The script makes the pre-shared key from 32 random bytes and keeps it in `C:\ProgramData\padwire\psk`, which only SYSTEM and Administrators can read. A later run keeps that key, and `-NewKey` makes a new one for both ends.

The receiver then runs as SYSTEM at every boot, and the firewall admits UDP 47400 from the screen's address alone, on the Private network profile only. If Windows filed the LAN as a Public network, the firewall drops the screen's input until the network is switched to Private in its properties in Settings. `-DomainProfile` admits it on a Domain network as well. `-Pad ds4` plugs a DS4 instead of the default Xbox 360 pad, and the script's `param` block lists its other options. The receiver logs to `C:\ProgramData\padwire\receiver.log`.

The script refuses an `-InstallDir` or `-DataDir` inside a folder that a user other than an administrator can rename, delete or change the permissions of, since that user could then swap the files the SYSTEM task runs.

`-ReceiverOnly` installs the receiver alone and reads the key from stdin or a prompt, for a screen set up from Linux.

The startup task runs `run.ps1`, which `install.ps1` writes beside the receiver and which starts the receiver again whenever it exits.

`Set-ExecutionPolicy -Scope Process Bypass -Force` lets that one PowerShell window run the downloaded script, and the setting ends when the window closes. `powershell -ExecutionPolicy Bypass -File .\install.ps1 -Screen <screen address>` does the same for one run.

## Screen from Windows

The script fetches the screen's SSH key from Key Server and decrypts it with the passphrase the Developer Mode app shows, which it reads without echo and keeps off every command line. It then shows the fingerprint of the screen's host key and records it only after `yes`, or when it matches `-ScreenHostKey`. The key and the host key stay in `%LOCALAPPDATA%\padwire\tv`, readable by the user who ran the install. A later run by that user logs in with them and leaves Key Server off.

It uploads the `.ipk` with `scp` and checks its hash on the screen. A sender already running there gets its stop file touched, and the install waits up to 10 s for it to exit, since the screen's installer replaces the files and leaves a running sender on the old binary. `luna-send-pub` then installs it, and the script deletes the upload afterwards. The pre-shared key and the receiver's address go over the SSH session's stdin into `/media/developer/apps/var/lib/com.h3nc4.padwire`, which the sender reads and logs to. The key goes outside the package because the screen's installer leaves the app's own folder closed to the Developer Mode shell until the next boot. The address is this PC's address on the interface that routes to the screen, and `-PcAddress` sets another. Last, it registers the activity that starts the sender at every boot of the screen and starts the sender.

## Screen from Linux

`install-tv.sh all [ipk] <psk file> <PC address>` runs `setup`, `install`, `psk`, `receiver`, `boot` and `start` in that order, after it has checked the key file, the PC address and the `.ipk`. Each step is also a command of its own, and `install-tv.sh` with no arguments lists them all, `check`, `stop` and `remove` among them. `PADWIRE_TV_HOST` names the screen.

`setup` asks for the passphrase that the Developer Mode app shows, or reads it from stdin, and keeps it off every command line. It fetches the screen's SSH key from Key Server and decrypts it. After one login it prints the fingerprint of the screen's host key. Every later command refuses a screen whose host key differs from the one recorded. The key and the `known_hosts` file go to `~/.config/padwire/tv`, or to the folder `PADWIRE_TV_DIR` names.

`install` copies the `.ipk` to the screen with `scp` and checks its sha256 there. It stops a running sender the way the Windows install does, installs the package with the screen's own installer and removes the copy. For padwire's package it then registers the boot activity and starts the new sender, once the key and the receiver address are on the screen. `check` prints the input in front, the sender's processes, the key and address files and the last lines of each log, and exits non-zero only when the login to the screen fails.

The file `psk` holds the key that the sender and the receiver share, so keep it private, and paste it into `install.ps1 -ReceiverOnly` on the PC.

## Keeping the screen set up

Switch Key Server off once the install is done, since it serves the screen's SSH key over plain HTTP to anyone on the LAN, locked only by the short passphrase on the screen.

Renew the Developer Mode session with Extend in the Developer Mode app before its 999 hours run out. At the first boot after it lapses, webOS removes the sender and its key, and the install must run again.

Any Developer Mode app on the screen can read the key file and replace the sender and its receiver address. Install only trusted apps in Developer Mode, and after an untrusted one has run, run `install.ps1 -NewKey`.

## Uninstall

`install.ps1 -Uninstall` removes the sender from the screen, then everything the install added on the PC, the key included unless `-KeepPsk` is given. `-ReceiverOnly` leaves the screen alone. Pass the same `-Name`, `-InstallDir`, `-DataDir` and `-TvDir` the install used, if it used any. `install-tv.sh uninstall` removes the sender from the screen with the folder of its key, address and logs, then the screen's key and `known_hosts` from Linux.

## Switching the pad

The sender clears PS from what it sends while Share is down. During the chord the PC sees Share alone, which leaves Steam and the Xbox Game Bar closed. Games see one pad unplug and the other plug in. The receiver's `-Pad` still picks the pad that each new session of the sender starts with.

## Other documents

- [docs/architecture.md](architecture.md) describes the design.
- [docs/protocol.md](protocol.md) specifies the wire format.
- [docs/testing.md](testing.md) describes the tests and the `scripts/check.sh` gate.
- [docs/development.md](development.md) covers building from source, the rules for a change and the repository layout.
- [SECURITY.md](../SECURITY.md) says how to report a vulnerability and lists the accepted limits.

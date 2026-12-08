# padwire

padwire sends a DualShock 4 paired to an LG webOS screen over the LAN to a Windows PC, while the screen shows the PC's HDMI output. Games on the PC see an Xbox 360 or DS4 pad, and no video goes over the network.

## Install

It needs the screen and a Windows PC on the same LAN, with the pad paired to the screen.

1. On the screen, install the Developer Mode app from the LG Content Store and sign in to an LG developer account. In the app, switch Dev Mode Status on, then Key Server on.
2. On the PC, download `install.ps1` from the [latest release](https://github.com/h3nc4/padwire/releases/latest).
3. Open PowerShell as administrator in the folder that holds it and run:

       Set-ExecutionPolicy -Scope Process Bypass -Force
       .\install.ps1 -Screen <screen address>

   Type the passphrase the Developer Mode app shows, and `yes` once the script shows the screen's host key.
4. Switch Key Server off in the Developer Mode app.

To set up the screen from a Linux machine instead, do step 1 and run:

    curl -fLO https://github.com/h3nc4/padwire/releases/latest/download/install-tv.sh
    openssl rand -hex 32 > psk
    PADWIRE_TV_HOST=<screen address> sh install-tv.sh all psk <PC address>

Then do step 4, and on the PC run `.\install.ps1 -Screen <screen address> -ReceiverOnly` as in step 3, pasting the key from `psk` when asked.

## Use

Switch the screen to the PC's HDMI input and play. Hold Share, then PS, for 2 s to switch between the Xbox 360 pad and the DS4. `.\install.ps1 -Uninstall` removes padwire from both ends.

## Docs

- [docs/install.md](docs/install.md) explains each install step, what it checks and the options behind it.
- [docs/architecture.md](docs/architecture.md) describes how the sender and the receiver are built and how they run.
- [docs/protocol.md](docs/protocol.md) specifies the wire format, its keys and its encryption.
- [docs/testing.md](docs/testing.md) describes the test suites and the `scripts/check.sh` gate.
- [docs/development.md](docs/development.md) covers building from source, the rules for a change and the repository layout.

## License

padwire is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.

padwire is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.

You should have received a copy of the GNU General Public License along with padwire. If not, see <https://www.gnu.org/licenses/>.

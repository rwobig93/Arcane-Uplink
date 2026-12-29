# Install on Linux

Audience: Linux users installing Arcane Uplink.

Arcane Uplink has two parts: the desktop app and the Arcane Uplink service, a background program that collects the data the app shows. The deb and rpm packages install both. The AppImage contains only the app, so it needs the separate service tarball for full data. The [Flatpak](#install-the-flatpak) also contains only the app: you install the service separately, and you install each new version of the app by hand.

## Requirements

- 64-bit Linux (x86_64) with systemd and glibc 2.39 or newer, such as Ubuntu 24.04, Debian 13, or Fedora 40 or newer. This applies to every release file, the AppImage and the service tarball included. The Flatpak brings its own glibc, but the service it needs does not. Ubuntu 22.04 and Debian 12 are too old
- A desktop session. The tray icon needs a host for StatusNotifierItem icons. GNOME needs the "AppIndicator and KStatusNotifierItem Support" extension, otherwise leave closing to the tray off (see [Tray icon](tray.md))
- `ca-certificates`, so update checks and HTTPS notification channels work. Both packages depend on it
- Download everything from the project's [releases page](https://github.com/rwobig93/Arcane-Uplink/releases)

Release files:

| File | For |
|---|---|
| `arcane-uplink_<version>_linux_amd64.deb` | Debian, Ubuntu and derivatives |
| `arcane-uplink_<version>_linux_x86_64.rpm` | Fedora and other rpm distributions |
| `arcane-uplink_<version>_linux_x86_64.AppImage` | Other distributions, app only |
| `arcane-uplink_<version>_linux_x86_64.flatpak` | Other distributions with Flatpak, app only |
| `arcane-uplink-agent-<version>-linux-x86_64.tar.gz` | The service for AppImage and Flatpak users |
| `RPM-GPG-KEY-arcane-uplink.asc` | Public key for checking the rpm |

Every file also has a `.sha256` and a `.sig`.

## Install the deb

```bash
sudo apt install ./arcane-uplink_<version>_linux_amd64.deb
```

## Install the rpm

Import the project's signing key once, compare its fingerprint, check the file and install it:

```bash
gpg --show-keys RPM-GPG-KEY-arcane-uplink.asc
```

The fingerprint printed must be `0EE7 FAD9 CF83 AA0C F79E  E652 35B8 8B63 157C 62A4`, the same as in the release notes. If it differs and no key change was announced, stop.

```bash
sudo rpm --import RPM-GPG-KEY-arcane-uplink.asc
```

```bash
rpm -K arcane-uplink_<version>_linux_x86_64.rpm
```

The output must say `digests signatures OK`. `SIGNATURES NOT OK` means the key is not imported or the file is not the one the project signed.

```bash
sudo dnf install ./arcane-uplink_<version>_linux_x86_64.rpm
```

dnf skips the signature check for local files by default. To make it refuse an unsigned file, add `--setopt=localpkg_gpgcheck=1`. The key import is needed once per machine.

## Start the service and allow your user

A fresh install enables and starts the service, and adds the account that ran the install (`sudo` or the graphical authorization prompt) to the `arcane-uplink` group so the app can talk to it. The install output says which account was added. Group changes apply to new sign-ins, so log out and back in (or reboot), then open Arcane Uplink from your application menu.

To use the app right away without signing out, start it with the new group:

```bash
sg arcane-uplink -c uplink-ui
```

If the install did not name an account (for example it ran as root with no `sudo`), add yours:

```bash
sudo usermod -aG arcane-uplink "$USER"
```

An upgrade keeps the service as it was: running stays running, and a service you stopped stays stopped.

## Install the AppImage

The AppImage runs the app only. Without the service the app starts in limited mode (see [First run](first-run.md)): data that needs elevated access, such as which app uses the network, install journaling and some reachability probing, is unavailable or reduced to what a normal user can read.

```bash
chmod +x arcane-uplink_<version>_linux_x86_64.AppImage
./arcane-uplink_<version>_linux_x86_64.AppImage
```

For full data, install the service from the tarball:

```bash
tar xzf arcane-uplink-agent-<version>-linux-x86_64.tar.gz
cd arcane-uplink-agent-<version>-linux-x86_64/
sudo ./install.sh
sudo systemctl start arcane-uplink-agent
sudo usermod -aG arcane-uplink "$USER"
```

Log out and back in for the group change. The tarball's `install.sh` runs as root, so verify the tarball first. To remove it later run `sudo ./uninstall.sh` from the same folder (see [Uninstall](uninstall.md)).

To update, run `sudo ./install.sh` from the newer tarball. A running service is restarted on the new version; a stopped or disabled one stays so.

The AppImage and the tarball cannot install Arcane Uplink updates for you. The app tells you when a new version exists and links to the release page.

## Install the Flatpak

The Flatpak holds only the app. The service is installed separately, and new versions of the app are installed by hand: there is no repository that updates it.

You need Flatpak ([set it up](https://flathub.org/setup) if your distribution does not include it) and the service in the same version as the app or newer.

1. Install the service with the [deb](#install-the-deb), the [rpm](#install-the-rpm) or the tarball commands under [Install the AppImage](#install-the-appimage). The deb and rpm also install their own copy of the app, so your application menu then has two entries. Run only one of the two apps: with both running there are two tray icons and each notification arrives twice
2. Make sure your user is in the `arcane-uplink` group. The deb and rpm add the account that installed them. For any other account run this:

   ```bash
   sudo usermod -aG arcane-uplink "$USER"
   ```

   Then log out and back in, so the new membership applies
3. [Verify the download](#verify-a-download)
4. Install the app. Flatpak gets the runtime `org.freedesktop.Platform` 26.08 from Flathub, at most about 1 GB of downloads with its extensions, and asks before it does:

   ```bash
   flatpak install ./arcane-uplink_<version>_linux_x86_64.flatpak
   ```

5. Open Arcane Uplink from your application menu, or run:

   ```bash
   flatpak run dev.arcaneuplink.app
   ```

   The app shows this computer's data. If it shows "Not connected", see [Troubleshooting](troubleshooting.md#the-app-says-it-is-not-connected-or-shows-limited-mode)

If you installed the service while the app was running, quit the app from the tray and open it again.

To update the app, download the bundle of the new release, install it the same way, then quit the app and open it again.

### How the Flatpak differs

- Without the service the app shows no data. It has no limited mode
- The Storage tab is not available
- **Install update** updates only the service. The app says when it is older than the service and links the release page
- There is no **Restart the app after an update** setting
- Start at sign-in goes through your desktop, which may ask you to allow it. A change you make in your system settings is not shown in the app
- The app cannot install the GNOME tray extension. Install "AppIndicator and KStatusNotifierItem Support" with Extension Manager or from [extensions.gnome.org](https://extensions.gnome.org)
- If **End process** is unavailable on the Network page, end the process from Resources

Flatpak setups whose `bwrap` is setuid are not supported, and the app says so. Use the deb, rpm or AppImage instead. The agent tarball writes to `/usr/lib` and has not been tested on distributions with a read-only `/usr`.

## Verify a download

Check the SHA-256 checksum:

```bash
sha256sum -c arcane-uplink_<version>_linux_x86_64.AppImage.sha256
```

Check the minisign signature. The `.sig` and the project's public key [updater.pub](../../packaging/updater/updater.pub) are base64-wrapped, so decode them first:

```bash
base64 -d updater.pub > updater.minisign.pub
base64 -d <file>.sig > <file>.minisig
minisign -Vm <file> -x <file>.minisig -p updater.minisign.pub
```

The trusted comment printed on success names the file (`file:<asset name>`). It must match the file you downloaded. You need the [minisign](https://jedisct1.github.io/minisign/) tool.

## Next steps

- [First run](first-run.md)
- [Updates](updates.md)
- [Privacy and permissions](privacy-and-permissions.md): what the group membership and the polkit prompts mean

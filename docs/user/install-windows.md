# Install on Windows

Audience: Windows users installing Arcane Uplink.

The installer sets up the desktop app and the Arcane Uplink service, a background program that collects the data the app shows. After installing you can open the app from the Start menu.

## Requirements

- 64-bit Windows
- An administrator account. The installer asks for permission (UAC) because it installs the service and writes to `C:\Program Files`
- The installer file from the release page: `arcane-uplink_<version>_windows_x86_64-setup.exe`

## Install

1. Download `arcane-uplink_<version>_windows_x86_64-setup.exe` from the project's [releases page](https://gitlab.wobig.tech/applications/arcane-uplink/-/releases).
2. Optional but recommended: [verify the download](#verify-the-download).
3. Double-click the installer. If Windows shows "Windows protected your PC", follow [the SmartScreen steps](#windows-protected-your-pc) below.
4. Accept the UAC prompt and finish the wizard.
5. Open Arcane Uplink from the Start menu.

The installer registers and starts the Arcane Uplink service (shown in Windows Services as "Arcane Uplink Agent", started with a short delay after boot). It also adds Windows Firewall rules, described in [Privacy and permissions](privacy-and-permissions.md#windows-firewall-rules).

## Windows protected your PC

The installers are not signed with a code-signing certificate (Authenticode), so Windows SmartScreen warns about an unknown publisher the first time you run a new download.

![The SmartScreen warning](images/smartscreen.png)

1. On the "Windows protected your PC" screen, select **More info**.
2. Select **Run anyway**.

This only skips the reputation check. It does not mean the file is damaged. Verify the download first if you want assurance that the file is the one the project published.

## Verify the download

Each release publishes a `.sha256` file and a `.sig` file next to the installer.

Compare the SHA-256 checksum in PowerShell:

```powershell
Get-FileHash .\arcane-uplink_<version>_windows_x86_64-setup.exe -Algorithm SHA256
```

The hash must equal the one in `arcane-uplink_<version>_windows_x86_64-setup.exe.sha256`.

The `.sig` file is a minisign signature made with the project's update key ([updater.pub](../../packaging/updater/updater.pub)). To check it you need the [minisign](https://jedisct1.github.io/minisign/) tool. Both the key and the signature are base64-wrapped, so decode them first:

```powershell
[IO.File]::WriteAllBytes("updater.minisign.pub", [Convert]::FromBase64String((Get-Content updater.pub -Raw)))
[IO.File]::WriteAllBytes("setup.minisig", [Convert]::FromBase64String((Get-Content .\arcane-uplink_<version>_windows_x86_64-setup.exe.sig -Raw)))
minisign -Vm .\arcane-uplink_<version>_windows_x86_64-setup.exe -x setup.minisig -p updater.minisign.pub
```

On success minisign prints a trusted comment that names the file (`file:<asset name>`). It must match the file you downloaded.

## Next steps

- [First run](first-run.md)
- [Updates](updates.md): after the first install, the app can update itself
- [Uninstall](uninstall.md)

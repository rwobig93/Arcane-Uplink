---
paths:
  - packaging/linux/**
  - crates/uplink-agent/dist/linux/**
---

Maintainer-script changes (deb `preinst`/`postinst`/`prerm`/`postrm`, rpm `%pre`/`%post`/`%preun`/`%postun`) must be proven by RUNNING `packaging/linux/scriptlet-upgrade-test.sh` (step 3 of `packaging/linux/verify-units.sh`), which performs real `dpkg -i` and `rpm -U` upgrades in privileged systemd containers. `bash -n`/`sh -n`/shellcheck prove syntax only and must never be reported as behavioural verification.

Two ordering facts make this necessary: deb runs old `prerm` -> unpack -> new `postinst configure`; rpm runs new `%post` -> old `%preun` -> old `%postun` on upgrade. Note that `systemctl try-restart` is a documented no-op on an inactive unit - this is load-bearing to the restart contract.

The standing behavioural contract these scripts must keep: a FRESH install must enable and start the service and add the installing user (SUDO_USER or PKEXEC_UID, never root) to the `arcane-uplink` group, and an UPGRADE must leave it running if and only if it was running before.

Item 13-3's correction record is the worked example: syntax checks alone (`bash -n`/`sh -n`/shellcheck) passed on a build that still had both the ordering defect and the `try-restart` no-op semantics above - only a real upgrade run in a privileged container caught them.

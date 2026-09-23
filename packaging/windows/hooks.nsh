; Arcane Uplink NSIS installer hooks.
;
; Referenced from ui/src-tauri/tauri.windows.conf.json via
; bundle.windows.nsis.installerHooks. Tauri's bundler invokes these macros
; from its own generated installer.nsi (see
; https://v2.tauri.app/distribute/windows-installer/):
;   NSIS_HOOK_PREINSTALL   - before file copy (during Section Install)
;   NSIS_HOOK_POSTINSTALL  - after file copy, registry keys, shortcuts
;   NSIS_HOOK_PREUNINSTALL - before any files/registry/shortcuts are removed
;   NSIS_HOOK_POSTUNINSTALL - after everything else has been removed
;
; $INSTDIR is valid in every hook (including PREUNINSTALL, since that runs
; before deletion). All service/firewall/ACL logic lives in the PowerShell
; scripts bundled as resources under $INSTDIR\resources\scripts\ (see
; tauri.windows.conf.json `bundle.resources`, which maps
; packaging/windows/scripts/ to the "scripts" resource subfolder) - NSIS
; itself only orchestrates and owns the interactive ProgramData-removal
; prompt. The agent binary itself is a Tauri `externalBin` sidecar, so it
; lands directly in $INSTDIR (not under resources\) with a
; `-x86_64-pc-windows-msvc` suffix - see scripts/common.ps1 `$AgentExeName`.
;
; The installer runs elevated (installMode = perMachine => admin required),
; so no extra elevation dance is needed here.

!macro NSIS_HOOK_PREINSTALL
  ; Stop a pre-existing service before its binary is overwritten, so the
  ; upgrade doesn't hit a file-in-use error. No-op on a fresh install (the
  ; script is a no-op if the service doesn't exist).
  DetailPrint "Arcane Uplink: stopping existing agent service (if any)..."
  nsExec::ExecToLog '"powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\resources\scripts\preinstall-stop-service.ps1"'
  Pop $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  DetailPrint "Arcane Uplink: registering agent service, firewall rules, ProgramData..."
  nsExec::ExecToLog '"powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\resources\scripts\postinstall.ps1" -InstallDir "$INSTDIR"'
  Pop $0
  IntCmp $0 0 postinstall_ok
    ; /SD: NSIS shows a MessageBox even in a silent run unless /SD is given;
    ; the agent's in-app update (`/S /UPDATE` as SYSTEM, session 0) would
    ; block forever on an invisible dialog.
    MessageBox MB_ICONEXCLAMATION|MB_OK "Arcane Uplink installed, but the agent service, firewall rule, or ProgramData setup reported an error (exit code $0). Run packaging\windows\scripts\postinstall.ps1 as Administrator to retry, or see packaging\windows\README.md." /SD IDOK
  postinstall_ok:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "Arcane Uplink: removing agent service and firewall rules..."
  nsExec::ExecToLog '"powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\resources\scripts\preuninstall.ps1" -InstallDir "$INSTDIR"'
  Pop $0

  ; Default to "No" (button 2) - never silently delete user data; a silent
  ; uninstall (/S) answers No instead of blocking on the dialog.
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 \
    "Remove Arcane Uplink's data in ProgramData (logs, cached state)? This cannot be undone.$\n$\nChoose No to keep it (e.g. if you plan to reinstall)." \
    /SD IDNO IDYES remove_program_data
  Goto keep_program_data
  remove_program_data:
    DetailPrint "Arcane Uplink: removing ProgramData\ArcaneUplink..."
    RMDir /r "$COMMONPROGRAMDATA\ArcaneUplink"
  keep_program_data:
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Nothing further to do - service and firewall rules are already gone
  ; (removed in PREUNINSTALL, before Tauri's own file/shortcut removal).
!macroend

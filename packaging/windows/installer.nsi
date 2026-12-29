; Arcane Uplink NSIS template for cargo-packager 0.11.8
; (`[package.metadata.packager.nsis] template` in crates/uplink-app/Cargo.toml).
;
; Base: cargo-packager 0.11.8 src/package/nsis/installer.nsi, unchanged except
; for the blocks marked "Arcane Uplink:". Diff against that file when bumping
; cargo-packager. cargo-packager renders this file as a handlebars template
; (double braces are template syntax, even in comments) and compiles the result
; from an intermediates directory, so the hook macros below cannot live in a
; separate `.nsh`.

; Set the compression algorithm.
!if "{{compression}}" == ""
  SetCompressor /SOLID lzma
!else
  SetCompressor /SOLID "{{compression}}"
!endif

Unicode true

!include MUI2.nsh
!include FileFunc.nsh
!include x64.nsh
!include WordFunc.nsh
!include "FileAssociation.nsh"
!include "StrFunc.nsh"
!include "StrFunc.nsh"
${StrCase}
${StrLoc}

; Arcane Uplink: NSIS skips a file it cannot write in a silent run and still
; reports success, which would mix two versions. Off, the install stops with
; exit code 2 and .onInstFailed puts the previous version back.
AllowSkipFiles off

!define MANUFACTURER "{{manufacturer}}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define VERSIONWITHBUILD "{{version_with_build}}"
!define SHORTDESCRIPTION "{{short_description}}"
!define INSTALLMODE "{{install_mode}}"
!define LICENSE "{{license}}"
!define INSTALLERICON "{{installer_icon}}"
!define SIDEBARIMAGE "{{sidebar_image}}"
!define HEADERIMAGE "{{header_image}}"
!define MAINBINARYNAME "{{main_binary_name}}"
!define MAINBINARYSRCPATH "{{main_binary_path}}"
!define IDENTIFIER "{{identifier}}"
!define COPYRIGHT "{{copyright}}"
!define OUTFILE "{{out_file}}"
!define ARCH "{{arch}}"
!define PLUGINSPATH "{{additional_plugins_path}}"
!define ALLOWDOWNGRADES "{{allow_downgrades}}"
!define DISPLAYLANGUAGESELECTOR "{{display_language_selector}}"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUPRODUCTKEY "Software\${MANUFACTURER}\${PRODUCTNAME}"
!define UNINSTALLERSIGNCOMMAND "{{uninstaller_sign_cmd}}"
!define ESTIMATEDSIZE "{{estimated_size}}"

; Arcane Uplink: agent service hooks. All service, firewall and ACL logic lives
; in the PowerShell scripts of packaging/windows/scripts (resources in the
; packager config); NSIS only orchestrates and owns the ProgramData prompt.
; The install hooks run from $PLUGINSDIR, which only administrators can write
; to; the copies in $INSTDIR\resources\scripts serve the uninstaller and
; repairs by hand. PowerShell is called by full path so a planted
; powershell.exe next to the installer or in the working directory is never
; run elevated.
;
; Exit codes besides NSIS's own (0 success, 1 cancelled, 2 stopped by an error):
; 3 installed but the service setup failed, 4 install folder refused, 5 agent
; or files still in use, 6 new agent or data folder check failed, 7 a newer
; version is installed. After 2, 4, 5, 6 and 7 the previous version is still
; installed.
;
; Hook results are compared as strings: nsExec reports "error" when PowerShell
; cannot be started, and IntCmp would read that as 0.
;
; Every MessageBox carries /SD: without it NSIS shows the dialog even in a
; silent run, and the agent's in-app update (`/S /UPDATE` as SYSTEM in
; session 0) would block forever on an invisible dialog.
!define UPLINK_POWERSHELL '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File'
!define UPLINK_HOOKS "$PLUGINSDIR\resources\scripts"

; 0 nothing to undo, 1 the agent was stopped, 2 the previous files are saved.
Var UplinkStage
Var UplinkPreviousVersion

; Arcane Uplink: optional PawnIO driver for the CPU package temperature.
; scripts/ci/Build-Windows.ps1 stages the pinned official PawnIO installer,
; the two signed modules the agent loads and their licence notices, and
; names that directory in the UPLINK_PAWNIO_DIR environment variable read
; here at compile time. The payload always lands in $INSTDIR\pawnio; the
; driver itself is only installed when the user opts in (checkbox, or
; /CPUTEMP=1 for passive and silent installs). The switch deliberately does
; not start with P, R, S or NS: GetOptions matches by prefix, so "/PAWNIO"
; would also read as the passive-mode "/P".
!define UPLINK_PAWNIO_DIR "$%UPLINK_PAWNIO_DIR%"
!if ! /FileExists "${UPLINK_PAWNIO_DIR}\PawnIO_setup.exe"
  !error "UPLINK_PAWNIO_DIR does not name a staged PawnIO payload; package through scripts/ci/Build-Windows.ps1"
!endif
!define UPLINK_PAWNIO_SERVICE_KEY "SYSTEM\CurrentControlSet\Services\PawnIO"

; Copies the PawnIO payload, then runs the official installer silently when
; the user opted in and PawnIO is not installed yet. Exit codes 0 and 3010
; (ERROR_SUCCESS_REBOOT_REQUIRED) are success; any other code is logged and
; the Arcane Uplink install carries on. Never reboots.
!macro UPLINK_PAWNIO_INSTALL
  SetOutPath "$INSTDIR\pawnio"
  File "${UPLINK_PAWNIO_DIR}\PawnIO_setup.exe"
  File "${UPLINK_PAWNIO_DIR}\IntelMSR.bin"
  File "${UPLINK_PAWNIO_DIR}\AMDFamily17.bin"
  File "${UPLINK_PAWNIO_DIR}\NOTICE.txt"
  File "${UPLINK_PAWNIO_DIR}\GPL-2.0.txt"
  File "${UPLINK_PAWNIO_DIR}\LGPL-2.1.txt"
  SetOutPath $INSTDIR

  ${If} $UplinkInstallPawnIo == 1
    Call UplinkPawnIoInstalled
    Pop $0
    ${If} $0 == 1
      DetailPrint "Arcane Uplink: PawnIO is already installed."
    ${Else}
      DetailPrint "Arcane Uplink: installing the PawnIO driver for the CPU temperature..."
      ClearErrors
      ExecWait '"$INSTDIR\pawnio\PawnIO_setup.exe" -install -silent' $0
      ${If} ${Errors}
        DetailPrint "Arcane Uplink: PawnIO setup could not be started; CPU temperature stays off."
      ${ElseIf} $0 == 0
        DetailPrint "Arcane Uplink: PawnIO installed."
      ${ElseIf} $0 == 3010
        DetailPrint "Arcane Uplink: PawnIO installed; Windows needs a restart before it is used."
      ${Else}
        DetailPrint "Arcane Uplink: PawnIO setup failed (exit code $0); CPU temperature stays off."
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

; Only Arcane Uplink's copy of the payload is removed. PawnIO itself stays,
; since other tools may share it; Windows Settings > Apps removes it.
!macro UPLINK_PAWNIO_UNINSTALL
  Delete "$INSTDIR\pawnio\PawnIO_setup.exe"
  Delete "$INSTDIR\pawnio\IntelMSR.bin"
  Delete "$INSTDIR\pawnio\AMDFamily17.bin"
  Delete "$INSTDIR\pawnio\NOTICE.txt"
  Delete "$INSTDIR\pawnio\GPL-2.0.txt"
  Delete "$INSTDIR\pawnio\LGPL-2.1.txt"
  RMDir "$INSTDIR\pawnio"
!macroend

; Before anything is written: create or restrict the install folder, then stop
; the agent. A refused folder (4) leaves the running agent alone, so an in-app
; update can still report the failure.
!macro UPLINK_HOOK_PREINSTALL
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  {{#each resources_dirs}}
    CreateDirectory "$PLUGINSDIR\\{{this}}"
  {{/each}}
  {{#each resources}}
    File /a "/oname={{this}}" "{{@key}}"
  {{/each}}
  ; A working directory nobody can plant files in, and one that does not keep
  ; $PLUGINSDIR from being removed.
  SetOutPath "$SYSDIR"

  ReadRegStr $UplinkPreviousVersion SHCTX "${UNINSTKEY}" "DisplayVersion"

  uplink_preinstall:
  DetailPrint "Arcane Uplink: securing the install folder and stopping the agent (if any)..."
  nsExec::ExecToLog '${UPLINK_POWERSHELL} "${UPLINK_HOOKS}\preinstall-stop-service.ps1" -InstallDir "$INSTDIR"'
  Pop $0
  ${If} $0 == 5
    StrCpy $UplinkStage 1
    MessageBox MB_ICONEXCLAMATION|MB_RETRYCANCEL "The Arcane Uplink service could not be stopped, so nothing was changed. Wait a moment, then choose Retry." /SD IDCANCEL IDRETRY uplink_preinstall
    SetErrorLevel 5
    Call UplinkRollback
    Abort
  ${ElseIf} $0 != 0
    MessageBox MB_ICONSTOP|MB_OK "Arcane Uplink cannot be installed to $INSTDIR. The folder already has files in it that were not put there by an administrator, or its permissions could not be restricted. Nothing was changed. Choose a new folder, for example under Program Files, and run the installer as an administrator." /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
  StrCpy $UplinkStage 1
!macroend

; Once the agent and the app are closed: check that every installed file can
; be replaced and save a copy to go back to.
!macro UPLINK_HOOK_BACKUP
  uplink_backup:
  DetailPrint "Arcane Uplink: saving the installed files..."
  nsExec::ExecToLog '${UPLINK_POWERSHELL} "${UPLINK_HOOKS}\preinstall-backup.ps1" -InstallDir "$INSTDIR" -BackupDir "$PLUGINSDIR\previous"'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION|MB_RETRYCANCEL "Some Arcane Uplink files are in use or could not be saved, so nothing was replaced. Close other programs that use $INSTDIR, then choose Retry." /SD IDCANCEL IDRETRY uplink_backup
    SetErrorLevel 5
    Call UplinkRollback
    Abort
  ${EndIf}
  StrCpy $UplinkStage 2
!macroend

; After files, registry keys and shortcuts: check the installed agent, secure
; ProgramData, register or reconfigure and start the service, add the firewall
; rules. 2 and 6 come from before the new agent ran, so the previous version is
; put back; after that its database may be upgraded and there is no way back.
!macro UPLINK_HOOK_POSTINSTALL
  DetailPrint "Arcane Uplink: registering agent service, firewall rules, ProgramData..."
  nsExec::ExecToLog '${UPLINK_POWERSHELL} "${UPLINK_HOOKS}\postinstall.ps1" -InstallDir "$INSTDIR" -ExpectedVersion "${VERSION}"'
  Pop $0
  ${If} $0 == 2
    ; The SYSTEM service and update scripts would be modifiable by standard
    ; users, so the install fails rather than continuing.
    MessageBox MB_ICONSTOP|MB_OK "Arcane Uplink could not restrict permissions on $INSTDIR, so the installation was stopped. Install to a folder under Program Files, or run the installer as an administrator." /SD IDOK
    SetErrorLevel 2
    Call UplinkRollback
    Abort
  ${ElseIf} $0 == 6
    MessageBox MB_ICONSTOP|MB_OK "The new Arcane Uplink service could not be checked, or its data folder could not be secured, so the installation was stopped. Restart Windows and run the installer again." /SD IDOK
    SetErrorLevel 6
    Call UplinkRollback
    Abort
  ${ElseIf} $0 != 0
    SetErrorLevel 3
    MessageBox MB_ICONEXCLAMATION|MB_OK "Arcane Uplink installed, but the agent service, firewall rule, or ProgramData setup reported an error (exit code $0). Run $INSTDIR\resources\scripts\postinstall.ps1 -InstallDir $\"$INSTDIR$\" as Administrator to retry." /SD IDOK
  ${EndIf}
!macroend

; Before any file is removed: stop and delete the service, remove the firewall
; rules and every user's sign-in task (Task Scheduler folder "Arcane Uplink",
; created by "Always run as administrator"), then offer to remove ProgramData
; (default No; /S answers No).
!macro UPLINK_HOOK_PREUNINSTALL
  DetailPrint "Arcane Uplink: removing agent service, firewall rules and sign-in tasks..."
  nsExec::ExecToLog '${UPLINK_POWERSHELL} "$INSTDIR\resources\scripts\preuninstall.ps1" -InstallDir "$INSTDIR"'
  Pop $0

  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 \
    "Remove Arcane Uplink's data in ProgramData (logs, cached state)? This cannot be undone.$\n$\nChoose No to keep it (e.g. if you plan to reinstall)." \
    /SD IDNO IDYES uplink_remove_program_data
  Goto uplink_keep_program_data
  uplink_remove_program_data:
    DetailPrint "Arcane Uplink: removing ProgramData\ArcaneUplink..."
    RMDir /r "$COMMONPROGRAMDATA\ArcaneUplink"
  uplink_keep_program_data:
!macroend

Name "${PRODUCTNAME}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${SHORTDESCRIPTION}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

; Plugins path, currently exists for linux only
!if "${PLUGINSPATH}" != ""
    !addplugindir "${PLUGINSPATH}"
!endif

!if "${UNINSTALLERSIGNCOMMAND}" != ""
  !uninstfinalize '${UNINSTALLERSIGNCOMMAND}'
!endif

; Handle install mode, `perUser`, `perMachine` or `both`
!if "${INSTALLMODE}" == "perMachine"
  RequestExecutionLevel highest
!endif

!if "${INSTALLMODE}" == "currentUser"
  RequestExecutionLevel user
!endif

!if "${INSTALLMODE}" == "both"
  !define MULTIUSER_MUI
  !define MULTIUSER_INSTALLMODE_INSTDIR "${PRODUCTNAME}"
  !define MULTIUSER_INSTALLMODE_COMMANDLINE
  !if "${ARCH}" == "x64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !else if "${ARCH}" == "arm64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !endif
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_KEY "${UNINSTKEY}"
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_VALUENAME "CurrentUser"
  !define MULTIUSER_INSTALLMODEPAGE_SHOWUSERNAME
  !define MULTIUSER_INSTALLMODE_FUNCTION RestorePreviousInstallLocation
  !define MULTIUSER_EXECUTIONLEVEL Highest
  !include MultiUser.nsh
!endif

; installer icon
!if "${INSTALLERICON}" != ""
  !define MUI_ICON "${INSTALLERICON}"
!endif

; installer sidebar image
!if "${SIDEBARIMAGE}" != ""
  !define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBARIMAGE}"
!endif

; installer header image
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
  !define MUI_HEADERIMAGE_BITMAP  "${HEADERIMAGE}"
!endif

; Define registry key to store installer language
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Installer Language"

; Installer pages, must be ordered as they appear
; 1. Welcome Page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME

; 2. License Page (if defined)
!if "${LICENSE}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MUI_PAGE_LICENSE "${LICENSE}"
!endif

; 3. Install mode (if it is set to `both`)
!if "${INSTALLMODE}" == "both"
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MULTIUSER_PAGE_INSTALLMODE
!endif


; 4. Custom page to ask user if he wants to reinstall/uninstall
;    only if a previous installtion was detected
Var ReinstallPageCheck
Page custom PageReinstall PageLeaveReinstall
Function PageReinstall
  ; Uninstall previous WiX installation if exists.
  ;
  ; A WiX installer stores the isntallation info in registry
  ; using a UUID and so we have to loop through all keys under
  ; `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall`
  ; and check if `DisplayName` and `Publisher` keys match ${PRODUCTNAME} and ${MANUFACTURER}
  ;
  ; This has a potentional issue that there maybe another installation that matches
  ; our ${PRODUCTNAME} and ${MANUFACTURER} but wasn't installed by our WiX installer,
  ; however, this should be fine since the user will have to confirm the uninstallation
  ; and they can chose to abort it if doesn't make sense.
  StrCpy $0 0
  wix_loop:
    EnumRegKey $1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall" $0
    StrCmp $1 "" wix_done ; Exit loop if there is no more keys to loop on
    IntOp $0 $0 + 1
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "DisplayName"
    ReadRegStr $R1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "Publisher"
    StrCmp "$R0$R1" "${PRODUCTNAME}${MANUFACTURER}" 0 wix_loop
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "UninstallString"
    ${StrCase} $R1 $R0 "L"
    ${StrLoc} $R0 $R1 "msiexec" ">"
    StrCmp $R0 0 0 wix_done
    StrCpy $R7 "wix"
    StrCpy $R6 "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1"
    Goto compare_version
  wix_done:

  ; Check if there is an existing installation, if not, abort the reinstall page
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" ""
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${IfThen} "$R0$R1" == "" ${|} Abort ${|}

  ; Compare this installar version with the existing installation
  ; and modify the messages presented to the user accordingly
  compare_version:
  StrCpy $R4 "$(older)"
  ${If} $R7 == "wix"
    ReadRegStr $R0 HKLM "$R6" "DisplayVersion"
  ${Else}
    ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${EndIf}
  ${IfThen} $R0 == "" ${|} StrCpy $R4 "$(unknown)" ${|}

  nsis_tauri_utils::SemverCompare "${VERSION}" $R0
  Pop $R0
  ; Reinstalling the same version
  ${If} $R0 == 0
    StrCpy $R1 "$(alreadyInstalledLong)"
    StrCpy $R2 "$(addOrReinstall)"
    StrCpy $R3 "$(uninstallApp)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(chooseMaintenanceOption)"
    StrCpy $R5 "2"
  ; Upgrading
  ${ElseIf} $R0 == 1
    StrCpy $R1 "$(olderOrUnknownVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    StrCpy $R3 "$(dontUninstall)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
    StrCpy $R5 "1"
  ; Downgrading
  ${ElseIf} $R0 == -1
    StrCpy $R1 "$(newerVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    !if "${ALLOWDOWNGRADES}" == "true"
      StrCpy $R3 "$(dontUninstall)"
    !else
      StrCpy $R3 "$(dontUninstallDowngrade)"
    !endif
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
    StrCpy $R5 "1"
  ${Else}
    Abort
  ${EndIf}

  Call SkipIfPassive

  nsDialogs::Create 1018
  Pop $R4
  ${IfThen} $(^RTL) == 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}

  ${NSD_CreateLabel} 0 0 100% 24u $R1
  Pop $R1

  ${NSD_CreateRadioButton} 30u 50u -30u 8u $R2
  Pop $R2
  ${NSD_OnClick} $R2 PageReinstallUpdateSelection

  ${NSD_CreateRadioButton} 30u 70u -30u 8u $R3
  Pop $R3
  ; disable this radio button if downgrading and downgrades are disabled
  !if "${ALLOWDOWNGRADES}" == "false"
    ${IfThen} $R0 == -1 ${|} EnableWindow $R3 0 ${|}
  !endif
  ${NSD_OnClick} $R3 PageReinstallUpdateSelection

  ; Check the first radio button if this the first time
  ; we enter this page or if the second button wasn't
  ; selected the last time we were on this page
  ${If} $ReinstallPageCheck != 2
    SendMessage $R2 ${BM_SETCHECK} ${BST_CHECKED} 0
  ${Else}
    SendMessage $R3 ${BM_SETCHECK} ${BST_CHECKED} 0
  ${EndIf}

  ${NSD_SetFocus} $R2
  nsDialogs::Show
FunctionEnd
Function PageReinstallUpdateSelection
  ${NSD_GetState} $R2 $R1
  ${If} $R1 == ${BST_CHECKED}
    StrCpy $ReinstallPageCheck 1
  ${Else}
    StrCpy $ReinstallPageCheck 2
  ${EndIf}
FunctionEnd
Function PageLeaveReinstall
  ${NSD_GetState} $R2 $R1

  ; $R5 holds whether we are reinstalling the same version or not
  ; $R5 == "1" -> different versions
  ; $R5 == "2" -> same version
  ;
  ; $R1 holds the radio buttons state. its meaning is dependant on the context
  StrCmp $R5 "1" 0 +2 ; Existing install is not the same version?
    StrCmp $R1 "1" reinst_uninstall reinst_done ; $R1 == "1", then user chose to uninstall existing version, otherwise skip uninstalling
  StrCmp $R1 "1" reinst_done ; Same version? skip uninstalling

  reinst_uninstall:
    HideWindow
    ClearErrors

    ${If} $R7 == "wix"
      ReadRegStr $R1 HKLM "$R6" "UninstallString"
      ExecWait '$R1' $0
    ${Else}
      ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
      ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
      ExecWait '$R1 /P _?=$4' $0
    ${EndIf}

    BringToFront

    ${IfThen} ${Errors} ${|} StrCpy $0 2 ${|} ; ExecWait failed, set fake exit code

    ${If} $0 <> 0
    ${OrIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ${If} $0 = 1 ; User aborted uninstaller?
        StrCmp $R5 "2" 0 +2 ; Is the existing install the same version?
          Quit ; ...yes, already installed, we are done
        Abort
      ${EndIf}
      MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
      Abort
    ${Else}
      StrCpy $0 $R1 1
      ${IfThen} $0 == '"' ${|} StrCpy $R1 $R1 -1 1 ${|} ; Strip quotes from UninstallString
      Delete $R1
      RMDir $INSTDIR
    ${EndIf}
  reinst_done:
FunctionEnd

; 5. Choose install directoy page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_DIRECTORY

; Arcane Uplink: optional components page. Unticked by default, skipped in
; passive mode and when PawnIO is already installed; silent installs never
; show pages and opt in with /CPUTEMP=1 instead.
Var UplinkInstallPawnIo
Var UplinkPawnIoCheckbox
Page custom UplinkPawnIoPage UplinkPawnIoPageLeave
Function UplinkPawnIoPage
  Call SkipIfPassive
  Call UplinkPawnIoInstalled
  Pop $0
  ${IfThen} $0 == 1 ${|} Abort ${|}

  !insertmacro MUI_HEADER_TEXT "Optional components" "Choose extra features to install."
  nsDialogs::Create 1018
  Pop $0
  ${IfThen} $0 == error ${|} Abort ${|}
  ${IfThen} $(^RTL) == 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}

  ${NSD_CreateCheckbox} 0 0 100% 12u "Show CPU temperature (installs the PawnIO driver)"
  Pop $UplinkPawnIoCheckbox
  ${IfThen} $UplinkInstallPawnIo == 1 ${|} ${NSD_Check} $UplinkPawnIoCheckbox ${|}

  ${NSD_CreateLabel} 12u 18u -12u 64u "Many desktop PCs do not report a CPU temperature to Windows. PawnIO is a signed driver by namazso that reads the CPU's own temperature sensor; the Arcane Uplink service only uses it to read that temperature.$\r$\n$\r$\nYou can also turn this on later from Resources > Temperatures. Remove PawnIO from Windows Settings > Apps."
  Pop $0

  ${NSD_SetFocus} $UplinkPawnIoCheckbox
  nsDialogs::Show
FunctionEnd
Function UplinkPawnIoPageLeave
  ${NSD_GetState} $UplinkPawnIoCheckbox $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $UplinkInstallPawnIo 1
  ${Else}
    StrCpy $UplinkInstallPawnIo 0
  ${EndIf}
FunctionEnd

; Pushes 1 when PawnIO's driver service is registered, else 0. Every service
; key carries a Type value, so a failed read means no service.
Function UplinkPawnIoInstalled
  Push $1
  ClearErrors
  ReadRegDWORD $1 HKLM "${UPLINK_PAWNIO_SERVICE_KEY}" "Type"
  ${If} ${Errors}
    StrCpy $1 0
  ${Else}
    StrCpy $1 1
  ${EndIf}
  ClearErrors
  Exch $1
FunctionEnd

; 6. Start menu shortcut page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
Var AppStartMenuFolder
!insertmacro MUI_PAGE_STARTMENU Application $AppStartMenuFolder

; 7. Installation page
!insertmacro MUI_PAGE_INSTFILES

; 8. Finish page
;
; Don't auto jump to finish page after installation page,
; because the installation page has useful info that can be used debug any issues with the installer.
!define MUI_FINISHPAGE_NOAUTOCLOSE
; Use show readme button in the finish page as a button create a desktop shortcut
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateDesktopShortcut
; Show run app after installation.
; Arcane Uplink: the installer is elevated, so a plain run would leave the tray
; app with an administrator token for the whole session. Launch it through the
; running (unelevated) shell instead.
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchAppUnelevated
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_FINISH

; Uninstaller Pages
; 1. Confirm uninstall page
{{#if appdata_paths}}
Var DeleteAppDataCheckbox
Var DeleteAppDataCheckboxState
!define /ifndef WS_EX_LAYOUTRTL         0x00400000
!define MUI_PAGE_CUSTOMFUNCTION_SHOW un.ConfirmShow
Function un.ConfirmShow
    FindWindow $1 "#32770" "" $HWNDPARENT ; Find inner dialog
    ${If} $(^RTL) == 1
      System::Call 'USER32::CreateWindowEx(i${__NSD_CheckBox_EXSTYLE}|${WS_EX_LAYOUTRTL},t"${__NSD_CheckBox_CLASS}",t "$(deleteAppData)",i${__NSD_CheckBox_STYLE},i 50,i 100,i 400, i 25,i$1,i0,i0,i0)i.s'
    ${Else}
      System::Call 'USER32::CreateWindowEx(i${__NSD_CheckBox_EXSTYLE},t"${__NSD_CheckBox_CLASS}",t "$(deleteAppData)",i${__NSD_CheckBox_STYLE},i 0,i 100,i 400, i 25,i$1,i0,i0,i0)i.s'
    ${EndIf}
    Pop $DeleteAppDataCheckbox
    SendMessage $HWNDPARENT ${WM_GETFONT} 0 0 $1
    SendMessage $DeleteAppDataCheckbox ${WM_SETFONT} $1 1
FunctionEnd
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE un.ConfirmLeave
Function un.ConfirmLeave
    SendMessage $DeleteAppDataCheckbox ${BM_GETCHECK} 0 0 $DeleteAppDataCheckboxState
FunctionEnd
{{/if}}
!insertmacro MUI_UNPAGE_CONFIRM

; 2. Uninstalling Page
!insertmacro MUI_UNPAGE_INSTFILES

;Languages
{{#each languages}}
!insertmacro MUI_LANGUAGE "{{this}}"
{{/each}}
!insertmacro MUI_RESERVEFILE_LANGDLL
{{#each language_files}}
  !include "{{this}}"
{{/each}}

!macro SetContext
  !if "${INSTALLMODE}" == "currentUser"
    SetShellVarContext current
  !else if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif

  ${If} ${RunningX64}
    !if "${ARCH}" == "x64"
      SetRegView 64
    !else if "${ARCH}" == "arm64"
      SetRegView 64
    !else
      SetRegView 32
    !endif
  ${EndIf}
!macroend

Var PassiveMode

; Arcane Uplink: an older version may not be able to read a database that a
; newer one upgraded, so installing it needs an explicit yes. Called from
; .onInit: before any page and before anything is stopped or removed. Versions
; compare by SemVer precedence (a pre-release is older than its release, build
; metadata does not count). An installed version that cannot be read counts as
; possibly newer. Passive installs ask nobody, so they refuse like silent ones.
!define UPLINK_UPGRADE_COPY "$COMMONPROGRAMDATA\ArcaneUplink\store.db.pre-upgrade"
Function UplinkCheckDowngrade
  ReadRegStr $0 SHCTX "${UNINSTKEY}" "UninstallString"
  ReadRegStr $1 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${If} "$0$1" == ""
    Return
  ${EndIf}

  ${WordFind} "$1" "+" "+1{" $2
  ; The plugin sorts what it cannot parse below every version.
  nsis_tauri_utils::SemverCompare "$2" "0.0.0"
  Pop $3
  ${If} $3 == -1
    StrCpy $4 "The version of the installed ${PRODUCTNAME} cannot be read ('$1'), so it may be newer than ${VERSION}."
  ${Else}
    ${WordFind} "${VERSION}" "+" "+1{" $3
    nsis_tauri_utils::SemverCompare "$3" "$2"
    Pop $3
    ${If} $3 != -1
      Return
    ${EndIf}
    StrCpy $4 "${PRODUCTNAME} $1 is installed. This installer has the older version ${VERSION}."
  ${EndIf}

  ${If} ${Silent}
  ${OrIf} $PassiveMode == 1
    SetErrorLevel 7
    Quit
  ${EndIf}

  StrCpy $5 ""
  ${If} ${FileExists} "${UPLINK_UPGRADE_COPY}"
    StrCpy $5 "$\n$\nA copy of the database from before its last upgrade is kept at ${UPLINK_UPGRADE_COPY}"
  ${EndIf}
  MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "$4$\n$\nVersion ${VERSION} may not be able to read the database, and its service then does not start.$5$\n$\nChoose OK to install ${VERSION} anyway." /SD IDCANCEL IDOK uplink_downgrade_confirmed
  SetErrorLevel 1
  Quit
  uplink_downgrade_confirmed:
FunctionEnd

Function .onInit
  StrCpy $UplinkStage 0

  ${GetOptions} $CMDLINE "/P" $PassiveMode
  IfErrors +2 0
    StrCpy $PassiveMode 1

  ; Arcane Uplink: /CPUTEMP=1 opts a passive or silent install into PawnIO.
  StrCpy $UplinkInstallPawnIo 0
  ClearErrors
  ${GetOptions} $CMDLINE "/CPUTEMP=" $R0
  ${IfNot} ${Errors}
  ${AndIf} $R0 == 1
    StrCpy $UplinkInstallPawnIo 1
  ${EndIf}
  ClearErrors

  !if "${DISPLAYLANGUAGESELECTOR}" == "true"
    !insertmacro MUI_LANGDLL_DISPLAY
  !endif

  !insertmacro SetContext

  ${If} $INSTDIR == ""
    ; Set default install location
    !if "${INSTALLMODE}" == "perMachine"
      ${If} ${RunningX64}
        !if "${ARCH}" == "x64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else if "${ARCH}" == "arm64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else
          StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
        !endif
      ${Else}
        StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
      ${EndIf}
    !else if "${INSTALLMODE}" == "currentUser"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    !endif

    Call RestorePreviousInstallLocation
  ${EndIf}


  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_INIT
  !endif

  ; Arcane Uplink: see UplinkCheckDowngrade.
  Call UplinkCheckDowngrade
FunctionEnd


Section EarlyChecks
  ; Abort silent installer if downgrades is disabled
  !if "${ALLOWDOWNGRADES}" == "false"
  IfSilent 0 silent_downgrades_done
    ; If downgrading
    ${If} $R0 == -1
      System::Call 'kernel32::AttachConsole(i -1)i.r0'
      ${If} $0 != 0
        System::Call 'kernel32::GetStdHandle(i -11)i.r0'
        System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
        FileWrite $0 "$(silentDowngrades)"
      ${EndIf}
      Abort
    ${EndIf}
  silent_downgrades_done:
  !endif

SectionEnd

{{#if preinstall_section}}
{{unescape_newlines preinstall_section}}
{{/if}}

!macro CheckIfAppIsRunning
  nsis_tauri_utils::FindProcess "${MAINBINARYNAME}.exe"
  Pop $R0
  ${If} $R0 = 0
      IfSilent kill 0
      ${IfThen} $PassiveMode != 1 ${|} MessageBox MB_OKCANCEL "$(appRunningOkKill)" IDOK kill IDCANCEL cancel ${|}
      kill:
        nsis_tauri_utils::KillProcess "${MAINBINARYNAME}.exe"
        Pop $R0
        Sleep 500
        ${If} $R0 = 0
          Goto app_check_done
        ${Else}
          IfSilent silent ui
          silent:
            System::Call 'kernel32::AttachConsole(i -1)i.r0'
            ${If} $0 != 0
              System::Call 'kernel32::GetStdHandle(i -11)i.r0'
              System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
              FileWrite $0 "$(appRunning)$\n"
            ${EndIf}
            Abort
          ui:
            Abort "$(failedToKillApp)"
        ${EndIf}
      cancel:
        Abort "$(appRunning)"
  ${EndIf}
  app_check_done:
!macroend

Section Install
  ; Arcane Uplink: secure $INSTDIR and stop the agent before the UI is killed
  ; and files are copied.
  !insertmacro UPLINK_HOOK_PREINSTALL

  !insertmacro CheckIfAppIsRunning

  !insertmacro UPLINK_HOOK_BACKUP

  SetOutPath $INSTDIR

  ; Copy main executable
  File "${MAINBINARYSRCPATH}"

  ; Create resources directory structure
  {{#each resources_dirs}}
    CreateDirectory "$INSTDIR\\{{this}}"
  {{/each}}

  ; Copy resources
  {{#each resources}}
    File /a "/oname={{this}}" "{{@key}}"
  {{/each}}

  ; Copy external binaries
  {{#each binaries}}
    File /a "/oname={{this}}" "{{@key}}"
  {{/each}}

  ; Create file associations
  {{#each file_associations as |association| ~}}
    {{#each association.extensions as |ext| ~}}
       !insertmacro APP_ASSOCIATE "{{ext}}" "{{or association.name ext}}" "{{association-description association.description ext}}" "$INSTDIR\${MAINBINARYNAME}.exe,0" "Open with ${PRODUCTNAME}" "$INSTDIR\${MAINBINARYNAME}.exe $\"%1$\""
    {{/each}}
  {{/each}}

  ; Register deep links
  {{#each deep_link_protocols as |protocol| ~}}
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "URL Protocol" ""
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "" "URL:${BUNDLEID} protocol"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  {{/each}}

  ; Create uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Save $INSTDIR in registry for future installations
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR

  !if "${INSTALLMODE}" == "both"
    ; Save install mode to be selected by default for the next installation such as updating
    ; or when uninstalling
    WriteRegStr SHCTX "${UNINSTKEY}" $MultiUser.InstallMode 1
  !endif

  ; Registry information for add/remove programs
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "${ESTIMATEDSIZE}"

  ; Create start menu shortcut (GUI)
  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
    Call CreateStartMenuShortcut
  !insertmacro MUI_STARTMENU_WRITE_END

  ; Create shortcuts for silent and passive installers, which
  ; can be disabled by passing `/NS` flag
  ; GUI installer has buttons for users to control creating them
  IfSilent check_ns_flag 0
  ${IfThen} $PassiveMode == 1 ${|} Goto check_ns_flag ${|}
  Goto shortcuts_done
  check_ns_flag:
    ${GetOptions} $CMDLINE "/NS" $R0
    IfErrors 0 shortcuts_done
      ; Arcane Uplink: an in-app update (`/UPDATE`) must not bring back a
      ; desktop shortcut the user deleted. The Start Menu shortcut is always
      ; rewritten because toasts need its AppUserModelID.
      ${GetOptions} $CMDLINE "/UPDATE" $R0
      IfErrors 0 uplink_skip_desktop_shortcut
        Call CreateDesktopShortcut
      uplink_skip_desktop_shortcut:
      Call CreateStartMenuShortcut
  shortcuts_done:

  ; Arcane Uplink: PawnIO payload, and the driver when opted in, before the
  ; service starts so it finds the driver on its first probe.
  !insertmacro UPLINK_PAWNIO_INSTALL

  ; Arcane Uplink: register and start the agent service.
  !insertmacro UPLINK_HOOK_POSTINSTALL

  ; Auto close this page for passive mode
  ${IfThen} $PassiveMode == 1 ${|} SetAutoClose true ${|}
SectionEnd

Function .onInstSuccess
  ; Check for `/R` flag only in silent and passive installers because
  ; GUI installer has a toggle for the user to (re)start the app
  IfSilent check_r_flag 0
  ${IfThen} $PassiveMode == 1 ${|} Goto check_r_flag ${|}
  Goto run_done
  check_r_flag:
    ${GetOptions} $CMDLINE "/R" $R0
    IfErrors run_done 0
      Exec '"$INSTDIR\${MAINBINARYNAME}.exe"'
  run_done:
FunctionEnd

; Arcane Uplink: also reached when a file cannot be written or the running app
; cannot be closed. With pages shown it runs when the user closes the window.
Function .onInstFailed
  Call UplinkRollback
FunctionEnd

; Arcane Uplink: puts the previous version back and starts its service again.
; Does nothing the second time.
Function UplinkRollback
  ${If} $UplinkStage == 0
    Return
  ${EndIf}
  DetailPrint "Arcane Uplink: going back to the previous version (if any)..."
  StrCpy $1 ""
  ${If} $UplinkStage == 2
    StrCpy $1 '-BackupDir "$PLUGINSDIR\previous"'
    ${If} $UplinkPreviousVersion != ""
      WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "$UplinkPreviousVersion"
    ${EndIf}
  ${EndIf}
  StrCpy $UplinkStage 0
  nsExec::ExecToLog '${UPLINK_POWERSHELL} "${UPLINK_HOOKS}\rollback.ps1" -InstallDir "$INSTDIR" $1'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONSTOP|MB_OK "The previous version of Arcane Uplink could not be started again. Restart Windows, then run the installer again." /SD IDOK
  ${EndIf}
FunctionEnd

Function un.onInit
  !insertmacro SetContext

  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_UNINIT
  !endif

  !insertmacro MUI_UNGETLANGUAGE
FunctionEnd

Section Uninstall
  !insertmacro CheckIfAppIsRunning

  ; Arcane Uplink: remove the agent service before its binary is deleted.
  !insertmacro UPLINK_HOOK_PREUNINSTALL

  ; Delete the app directory and its content from disk
  ; Copy main executable
  Delete "$INSTDIR\${MAINBINARYNAME}.exe"

  ; Delete resources
  {{#each resources}}
    Delete "$INSTDIR\\{{this}}"
  {{/each}}

  ; Delete external binaries
  {{#each binaries}}
    Delete "$INSTDIR\\{{this}}"
  {{/each}}

  ; Delete app associations
  {{#each file_associations as |association| ~}}
    {{#each association.ext as |ext| ~}}
      !insertmacro APP_UNASSOCIATE "{{ext}}" "{{or association.name ext}}"
    {{/each}}
  {{/each}}

  ; Delete deep links
  {{#each deep_link_protocols as |protocol| ~}}
    ReadRegStr $R7 SHCTX "Software\Classes\\{{protocol}}\shell\open\command" ""
    !if $R7 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
      DeleteRegKey SHCTX "Software\Classes\\{{protocol}}"
    !endif
  {{/each}}

  ; Arcane Uplink: PawnIO payload only; PawnIO itself is left installed.
  !insertmacro UPLINK_PAWNIO_UNINSTALL

  ; Delete uninstaller
  Delete "$INSTDIR\uninstall.exe"

  {{#each resources_dirs}}
  RMDir /REBOOTOK "$INSTDIR\\{{this}}"
  {{/each}}
  ; Arcane Uplink: resources_dirs lists only `resources\scripts`, not its parent.
  RMDir "$INSTDIR\resources"
  RMDir "$INSTDIR"

  ; Remove start menu shortcut
  !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
  Delete "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
  RMDir "$SMPROGRAMS\$AppStartMenuFolder"

  ; Remove desktop shortcuts
  Delete "$DESKTOP\${PRODUCTNAME}.lnk"

  ; Remove registry information for add/remove programs
  !if "${INSTALLMODE}" == "both"
    DeleteRegKey SHCTX "${UNINSTKEY}"
  !else if "${INSTALLMODE}" == "perMachine"
    DeleteRegKey HKLM "${UNINSTKEY}"
  !else
    DeleteRegKey HKCU "${UNINSTKEY}"
  !endif

  DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"

  ; Delete app data
  {{#if appdata_paths}}
  ${If} $DeleteAppDataCheckboxState == 1
      SetShellVarContext current
      {{#each appdata_paths}}
      RmDir /r "{{unescape_dollar_sign this}}"
      {{/each}}
  ${EndIf}
  {{/if}}

  ${GetOptions} $CMDLINE "/P" $R0
  IfErrors +2 0
    SetAutoClose true
SectionEnd

Function RestorePreviousInstallLocation
  ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
  StrCmp $4 "" +2 0
    StrCpy $INSTDIR $4
FunctionEnd

Function SkipIfPassive
  ${IfThen} $PassiveMode == 1  ${|} Abort ${|}
FunctionEnd

; Arcane Uplink: starts the app through explorer.exe so it runs in the
; logged-in user's unelevated context. Without a running shell (no
; Shell_TrayWnd window) explorer would start its own shell as the elevated
; account, so the launch is skipped instead - never run elevated.
Function LaunchAppUnelevated
  FindWindow $0 "Shell_TrayWnd"
  ${If} $0 == 0
    Return
  ${EndIf}
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\${MAINBINARYNAME}.exe"'
FunctionEnd

Function CreateDesktopShortcut
  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  ApplicationID::Set "$DESKTOP\${PRODUCTNAME}.lnk" "${IDENTIFIER}"
FunctionEnd

Function CreateStartMenuShortcut
  CreateDirectory "$SMPROGRAMS\$AppStartMenuFolder"
  CreateShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  ApplicationID::Set "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "${IDENTIFIER}"
FunctionEnd

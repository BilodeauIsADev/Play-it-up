; Per-user installer for Play It Up. Build with:
;   makensis /DVERSION=0.4.0 /DSRC=<dir with play-it-up.exe and libmpv-2.dll> /DOUT=<setup.exe> installer.nsi
; It also answers 0.3.x (Electron) auto-updates, which run it with /S, and removes that old install.

Unicode true
!include "MUI2.nsh"

!define APP "Play It Up"
!define EXE "play-it-up.exe"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\PlayItUp"

Name "${APP}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${APP}"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ICON "play-it-up.ico"
!define MUI_UNICON "play-it-up.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${APP} installer"
VIAddVersionKey "LegalCopyright" ""

Section "Install"
  ; First, so the old uninstaller can't remove files we write (both may use the same folder).
  Call RemoveElectronInstall
  SetOutPath "$INSTDIR"
  ; The in-app updater starts us right before the app exits: wait up to ~10 s for the exe to unlock.
  StrCpy $1 0
  wait:
    IfFileExists "$INSTDIR\${EXE}" 0 free
    ClearErrors
    FileOpen $0 "$INSTDIR\${EXE}" a
    IfErrors 0 opened
    IntOp $1 $1 + 1
    IntCmp $1 20 free
    Sleep 500
    Goto wait
  opened:
    FileClose $0
  free:

  File "${SRC}\${EXE}"
  File "${SRC}\libmpv-2.dll"
  File "play-it-up.ico"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\${EXE}" "" "$INSTDIR\play-it-up.ico"
  CreateShortcut "$DESKTOP\${APP}.lnk" "$INSTDIR\${EXE}" "" "$INSTDIR\play-it-up.ico"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\play-it-up.ico"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

; electron-builder registered 0.3.x under a GUID key whose display name starts with ours.
Function RemoveElectronInstall
  StrCpy $2 0
  loop:
    EnumRegKey $3 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall" $2
    StrCmp $3 "" done
    IntOp $2 $2 + 1
    StrCmp $3 "PlayItUp" loop
    ReadRegStr $4 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\$3" "DisplayName"
    ; Named "Play It Up 0.3.x" by default, so compare the prefix only.
    StrLen $7 "${APP}"
    StrCpy $4 $4 $7
    StrCmp $4 "${APP}" 0 loop
    ReadRegStr $5 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\$3" "QuietUninstallString"
    ReadRegStr $6 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\$3" "InstallLocation"
    StrCmp $5 "" loop
    StrCmp $6 "" loop
    ; _?= makes the old uninstaller run in place, so ExecWait really waits for it.
    ExecWait '$5 _?=$6'
    Delete "$6\Uninstall ${APP}.exe"
    RMDir "$6"
  done:
FunctionEnd

Section "Uninstall"
  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\libmpv-2.dll"
  Delete "$INSTDIR\play-it-up.ico"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"
  Delete "$DESKTOP\${APP}.lnk"
  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd

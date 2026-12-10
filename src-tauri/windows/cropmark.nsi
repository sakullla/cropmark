; Cropmark NSIS installer (R16 / ADR-10).
;
; Driven by `cargo run -p xtask -- bundle --format nsis`; every path and the
; version arrive through -D so this script has no hard-coded relative paths.
; Keep this file ASCII-only: makensis builds differ in encoding support, and the
; localized UI strings come from MUI_LANGUAGE instead.
;
; Installer arguments (kept in sync with src-tauri/src/updater/install.rs):
;   /S        silent install (built into NSIS)
;   /P        passive install: no prompts, progress only
;   /UPDATE   in-app update: terminate the running Cropmark first
;   /R        start Cropmark after installing

Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "FileFunc.nsh"

!ifndef APP_NAME
!define APP_NAME "Cropmark"
!endif
!ifndef APP_PUBLISHER
!define APP_PUBLISHER "Cropmark"
!endif
!ifndef APP_ID
!define APP_ID "app.cropmark.desktop"
!endif
!ifndef APP_VERSION
!define APP_VERSION "0.0.0"
!endif
!ifndef APP_VERSION_NUMERIC
!define APP_VERSION_NUMERIC "0.0.0.0"
!endif
!ifndef APP_EXE
!define APP_EXE "cropmark-native.exe"
!endif
!ifndef ARCH
!define ARCH "x64"
!endif

!ifndef BINARY
!error "xtask must pass -DBINARY=<path to cropmark binary>"
!endif
!ifndef DIRECTML_DLL
!error "xtask must pass -DDIRECTML_DLL=<path to the DirectML.dll staged next to the binary>"
!endif
!ifndef ICON
!error "xtask must pass -DICON=<path to icon.ico>"
!endif
!ifndef MODELS_DIR
!error "xtask must pass -DMODELS_DIR=<path to OCR models>"
!endif
!ifndef LICENSE_FILE
!error "xtask must pass -DLICENSE_FILE=<path to LICENSE>"
!endif
!ifndef OUTFILE
!error "xtask must pass -DOUTFILE=<path to installer exe>"
!endif

Name "${APP_NAME} ${APP_VERSION}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\${APP_NAME}"
InstallDirRegKey HKCU "Software\${APP_NAME}" "InstallDir"
BrandingText "${APP_NAME} ${APP_VERSION}"

VIProductVersion "${APP_VERSION_NUMERIC}"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey "FileDescription" "${APP_NAME} installer"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "Copyright (c) ${APP_PUBLISHER}"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

Var IsUpdate
Var ShouldRestart

Function .onInit
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/UPDATE" $R1
  ${IfNot} ${Errors}
    StrCpy $IsUpdate 1
    SetSilent silent
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/P" $R1
  ${IfNot} ${Errors}
    SetSilent silent
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/R" $R1
  ${IfNot} ${Errors}
    StrCpy $ShouldRestart 1
  ${EndIf}
FunctionEnd

Section "Install"
  ; During an in-app update the old process still holds the exe.
  ${If} $IsUpdate == 1
    nsExec::ExecToLog 'taskkill /IM "${APP_EXE}" /F'
  ${EndIf}

  SetOutPath "$INSTDIR"
  File "/oname=${APP_EXE}" "${BINARY}"
  ; ort's DirectML provider is a load-time import: Windows resolves it from the
  ; exe directory before PATH, so the DLL must ship beside the binary.
  File "/oname=DirectML.dll" "${DIRECTML_DLL}"
  File "/oname=cropmark.ico" "${ICON}"
  File "/oname=LICENSE.txt" "${LICENSE_FILE}"

  SetOutPath "$INSTDIR\models"
  File "${MODELS_DIR}\*.onnx"
  SetOutPath "$INSTDIR"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\cropmark.ico" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\cropmark.ico" 0

  WriteRegStr HKCU "Software\${APP_NAME}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "DisplayIcon" "$INSTDIR\cropmark.ico"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "NoRepair" 1

  ${If} $ShouldRestart == 1
    ; The updater already exited the old process; start the new build.
    Exec '"$INSTDIR\${APP_EXE}"'
  ${EndIf}
SectionEnd

Section "Uninstall"
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  Delete "$INSTDIR\models\*.onnx"
  RMDir "$INSTDIR\models"
  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\DirectML.dll"
  Delete "$INSTDIR\cropmark.ico"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"
  DeleteRegKey HKCU "Software\${APP_NAME}"
SectionEnd

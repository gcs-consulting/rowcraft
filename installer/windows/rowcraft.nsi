; Rowcraft installer for Windows (NSIS 3). Build it with installer/windows/build.sh.
; Installs for the current user only, so no administrator rights are needed.

Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"

!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!ifndef EXE
  !define EXE "../../target/x86_64-pc-windows-gnu/release/rowcraft.exe"
!endif
!ifndef OUTFILE
  !define OUTFILE "../../dist/Rowcraft-Setup-${VERSION}.exe"
!endif
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Rowcraft"

Name "Rowcraft"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\Rowcraft"
InstallDirRegKey HKCU "Software\Rowcraft" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "Rowcraft ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Rowcraft"
VIAddVersionKey "FileDescription" "Rowcraft Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "CompanyName" "Rowcraft"
VIAddVersionKey "LegalCopyright" ""

!define MUI_ICON "rowcraft.ico"
!define MUI_UNICON "rowcraft.ico"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TEXT "This will install Rowcraft ${VERSION}, a database IDE for SQLite, PostgreSQL, ClickHouse and SQL Server.$\r$\n$\r$\nIt installs for your Windows account only and doesn't need administrator rights.$\r$\n$\r$\nClick Next to continue."
!define MUI_FINISHPAGE_RUN "$INSTDIR\rowcraft.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start Rowcraft"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Rowcraft (required)" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  ; An update started from Rowcraft runs while the old copy is still closing:
  ; wait (up to 20 s) until rowcraft.exe can be replaced.
  StrCpy $R1 0
  wait_for_exit:
    ClearErrors
    Delete "$INSTDIR\rowcraft.exe"
    IfErrors 0 replaced
    IntOp $R1 $R1 + 1
    Sleep 500
    IntCmp $R1 40 replaced wait_for_exit replaced
  replaced:
  File "/oname=rowcraft.exe" "${EXE}"
  File "rowcraft.ico"
  WriteUninstaller "$INSTDIR\Uninstall Rowcraft.exe"
  CreateShortcut "$SMPROGRAMS\Rowcraft.lnk" "$INSTDIR\rowcraft.exe" "" "$INSTDIR\rowcraft.exe" 0

  WriteRegStr HKCU "Software\Rowcraft" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "Rowcraft"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Rowcraft"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\rowcraft.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" "$\"$INSTDIR\Uninstall Rowcraft.exe$\""
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" "$\"$INSTDIR\Uninstall Rowcraft.exe$\" /S"
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "Desktop shortcut" SecDesktop
  CreateShortcut "$DESKTOP\Rowcraft.lnk" "$INSTDIR\rowcraft.exe" "" "$INSTDIR\rowcraft.exe" 0
SectionEnd

; `/S /UPDATE /RELAUNCH` (from Rowcraft's own updater) starts the new version afterwards.
Function .onInstSuccess
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/RELAUNCH" $1
  IfErrors +2
    Exec '"$INSTDIR\rowcraft.exe"'
FunctionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} "The Rowcraft program and a Start menu shortcut."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "A Rowcraft shortcut on the desktop."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; Saved connections (in %APPDATA%\Rowcraft) and passwords in Windows Credential
; Manager are kept, so reinstalling or upgrading doesn't lose them.
Section "Uninstall"
  Delete "$INSTDIR\rowcraft.exe"
  Delete "$INSTDIR\rowcraft.ico"
  Delete "$INSTDIR\Uninstall Rowcraft.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Rowcraft.lnk"
  Delete "$DESKTOP\Rowcraft.lnk"
  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\Rowcraft"
SectionEnd

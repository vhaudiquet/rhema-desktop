; The Windows setup executable for Rhema Desktop. The packaging script
; passes the version, the built rhema-desktop.exe, the license, the
; icon and the output path on the makensis command line.
;
; It installs for the current user under %LOCALAPPDATA%\Programs\rhema,
; the directory the PowerShell installer uses, so both installers land
; the app and the rhema CLI in the same place. The directory joins the
; user PATH, a Start Menu entry is created, and the Add/Remove Programs
; entry carries an uninstaller. The uninstaller removes only files this
; installer wrote: rhema.exe and other files in the shared directory
; stay.

Unicode True

!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!ifndef VERSIONQUAD
  !define VERSIONQUAD "0.1.0.0"
!endif
!ifndef BINARY
  !error "BINARY must name the built rhema-desktop.exe"
!endif
!ifndef LICENSE
  !error "LICENSE must name the license file"
!endif
!ifndef ICON
  !error "ICON must name the .ico file"
!endif
!ifndef OUTFILE
  !define OUTFILE "rhema-desktop-windows-amd64-setup.exe"
!endif

Name "Rhema Desktop"
Caption "Rhema Desktop ${VERSION} Setup"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\rhema"
InstallDirRegKey HKCU "Software\Rhema\Desktop" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 64

VIProductVersion "${VERSIONQUAD}"
VIAddVersionKey "ProductName" "Rhema Desktop"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "Rhema Desktop Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "CompanyName" "Rhema"
VIAddVersionKey "LegalCopyright" "MIT License"

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "StrFunc.nsh"
${Using:StrFunc} StrStr
${Using:StrFunc} UnStrRep
!include "FileFunc.nsh"

!define MUI_ABORTWARNING
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_WELCOMEPAGE_TITLE "Rhema Desktop ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "This installs Rhema Desktop for the current user.$\r$\n$\r$\nSetup adds rhema-desktop.exe to %LOCALAPPDATA%\Programs\rhema and the user PATH. If the rhema CLI is missing, setup installs it from the code channel."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\rhema-desktop.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch Rhema Desktop"
!define MUI_FINISHPAGE_LINK "Rhema"
!define MUI_FINISHPAGE_LINK_LOCATION "https://rhema.rs"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  SetRegView 64
  SetShellVarContext current
FunctionEnd

Function un.onInit
  SetRegView 64
  SetShellVarContext current
FunctionEnd

; Adds $INSTDIR to the user PATH when it is missing.
Function AddToUserPath
  ReadRegStr $0 HKCU "Environment" "Path"
  ${StrStr} $1 "$0" "$INSTDIR"
  ${If} $1 == ""
    ${If} $0 == ""
      StrCpy $0 "$INSTDIR"
    ${Else}
      StrCpy $0 "$0;$INSTDIR"
    ${EndIf}
    WriteRegExpandStr HKCU "Environment" "Path" "$0"
  ${EndIf}
FunctionEnd

; Removes $INSTDIR from the user PATH, leaving other entries alone.
Function un.RemoveFromUserPath
  ReadRegStr $0 HKCU "Environment" "Path"
  ${UnStrRep} $0 "$0" ";$INSTDIR" ""
  ${UnStrRep} $0 "$0" "$INSTDIR;" ""
  ${If} $0 == "$INSTDIR"
    StrCpy $0 ""
  ${EndIf}
  ${If} $0 == ""
    DeleteRegValue HKCU "Environment" "Path"
  ${Else}
    WriteRegExpandStr HKCU "Environment" "Path" "$0"
  ${EndIf}
FunctionEnd

; Runs the code channel installer when no rhema.exe is on PATH or in
; the install directory. A failure is reported but does not abort the
; desktop install.
Function EnsureRhemaCli
  IfFileExists "$INSTDIR\rhema.exe" done
  SearchPath $0 "rhema.exe"
  ${If} $0 != ""
    Goto done
  ${EndIf}
  SearchPath $0 "powershell.exe"
  ${If} $0 == ""
    DetailPrint "PowerShell is not available; install rhema later from https://get.rhema.rs/code.ps1"
    Goto done
  ${EndIf}
  DetailPrint "Installing rhema (the agent Rhema Desktop runs) ..."
  nsExec::ExecToStack 'powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "try { (Invoke-WebRequest -UseBasicParsing https://get.rhema.rs/code.ps1).Content | Invoke-Expression } catch { exit 1 }"'
  Pop $0
  Pop $1
  ${If} $0 != 0
    DetailPrint "rhema did not install cleanly; install it later from https://get.rhema.rs/code.ps1"
  ${EndIf}
  done:
FunctionEnd

Section "Rhema Desktop" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "${BINARY}"
  File "/oname=LICENSE" "${LICENSE}"
  File "/oname=rhema-desktop.ico" "${ICON}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\Rhema Desktop"
  CreateShortcut "$SMPROGRAMS\Rhema Desktop\Rhema Desktop.lnk" "$INSTDIR\rhema-desktop.exe" "" "$INSTDIR\rhema-desktop.ico" 0
  CreateShortcut "$SMPROGRAMS\Rhema Desktop\Uninstall Rhema Desktop.lnk" "$INSTDIR\uninstall.exe"

  Call AddToUserPath

  WriteRegStr HKCU "Software\Rhema\Desktop" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "DisplayName" "Rhema Desktop"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "DisplayIcon" "$INSTDIR\rhema-desktop.ico"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "Publisher" "Rhema"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "URLInfoAbout" "https://rhema.rs"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop" "NoRepair" 1

  Call EnsureRhemaCli
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\rhema-desktop.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\rhema-desktop.ico"
  Delete "$SMPROGRAMS\Rhema Desktop\Rhema Desktop.lnk"
  Delete "$SMPROGRAMS\Rhema Desktop\Uninstall Rhema Desktop.lnk"
  RMDir "$SMPROGRAMS\Rhema Desktop"
  Call un.RemoveFromUserPath
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RhemaDesktop"
  DeleteRegKey HKCU "Software\Rhema\Desktop"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd

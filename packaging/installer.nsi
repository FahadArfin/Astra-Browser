Unicode true
ManifestDPIAwareness true
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetDateSave off
SetOverwrite on

!include "LogicLib.nsh"
!include "MUI2.nsh"
!include "x64.nsh"

!define Product "Astra Browser"
!define UninstallKey "Software\Microsoft\Windows\CurrentVersion\Uninstall\AstraBrowser"
!define WebView2Key "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Name "${Product}"
OutFile "artifacts\Astra-Browser-${ASTRA_VERSION}-win-x64-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\${Product}"
VIProductVersion "${ASTRA_VERSION}.0"
VIAddVersionKey "ProductName" "${Product}"
VIAddVersionKey "ProductVersion" "${ASTRA_VERSION}"
VIAddVersionKey "FileDescription" "Astra Browser Setup"
VIAddVersionKey "FileVersion" "${ASTRA_VERSION}"
VIAddVersionKey "LegalCopyright" ""

!define MUI_ABORTWARNING
!define MUI_ICON "payload\astra.ico"
!define MUI_UNICON "payload\astra.ico"
!define MUI_FINISHPAGE_TEXT "Astra Browser is ready. Launch it from the Start menu."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "Astra Browser requires 64-bit Windows." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}

  SetRegView 32
  ReadRegStr $0 HKLM "${WebView2Key}" "pv"
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    ReadRegStr $0 HKCU "${WebView2Key}" "pv"
    ${If} $0 == ""
    ${OrIf} $0 == "0.0.0.0"
      MessageBox MB_OK|MB_ICONSTOP "Install the Microsoft Edge WebView2 Evergreen Runtime and run Astra Browser Setup again.$\r$\n$\r$\nhttps://developer.microsoft.com/microsoft-edge/webview2/" /SD IDOK
      SetErrorLevel 1
      Abort
    ${EndIf}
  ${EndIf}

  SetRegView 64
  ReadRegStr $0 HKCU "${UninstallKey}" "InstallLocation"
  ${If} $0 != ""
    StrCpy $INSTDIR $0
  ${EndIf}
FunctionEnd

Section "${Product}"
  SetShellVarContext current
  SetRegView 64
  SetOutPath "$INSTDIR"
  SetOverwrite try
  ClearErrors
  File "payload\astra.exe"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "Setup could not replace astra.exe. Close Astra Browser and try again." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}

  SetOverwrite on
  ClearErrors
  File /r /x astra.exe "payload\*"
  WriteUninstaller "$INSTDIR\Uninstall Astra Browser.exe"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "Setup could not write the Astra Browser files to $INSTDIR." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}

  WriteRegStr HKCU "Software\Classes\AppUserModelId\io.github.fahadarfin.astrabrowser" "DisplayName" "${Product}"
  WriteRegStr HKCU "${UninstallKey}" "DisplayName" "${Product}"
  WriteRegStr HKCU "${UninstallKey}" "DisplayVersion" "${ASTRA_VERSION}"
  WriteRegStr HKCU "${UninstallKey}" "Publisher" "${Product}"
  WriteRegStr HKCU "${UninstallKey}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UninstallKey}" "DisplayIcon" '"$INSTDIR\astra.exe",0'
  WriteRegStr HKCU "${UninstallKey}" "UninstallString" '"$INSTDIR\Uninstall Astra Browser.exe"'
  WriteRegStr HKCU "${UninstallKey}" "QuietUninstallString" '"$INSTDIR\Uninstall Astra Browser.exe" /S'
  WriteRegDWORD HKCU "${UninstallKey}" "NoModify" 1
  WriteRegDWORD HKCU "${UninstallKey}" "NoRepair" 1
  SetOutPath "$INSTDIR"
  CreateShortcut "$SMPROGRAMS\Astra Browser.lnk" "$INSTDIR\astra.exe" "" "$INSTDIR\astra.ico"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "Setup could not register Astra Browser with Windows." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  SetRegView 64
  SetOutPath "$TEMP"

  ClearErrors
  Delete "$INSTDIR\astra.exe"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "Close Astra Browser and run the uninstaller again." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}

  !include "payload-uninstall.nsh"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "Some Astra Browser files are in use. Close them and run the uninstaller again." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}

  RMDir "$INSTDIR\extensions\companion\icons"
  RMDir "$INSTDIR\extensions\companion"
  RMDir "$INSTDIR\extensions"
  ReadRegStr $0 HKCU "${UninstallKey}" "InstallLocation"
  ${If} $0 == $INSTDIR
    Delete "$SMPROGRAMS\Astra Browser.lnk"
    DeleteRegKey HKCU "Software\Classes\AppUserModelId\io.github.fahadarfin.astrabrowser"
    DeleteRegKey HKCU "${UninstallKey}"
  ${EndIf}
  Delete "$INSTDIR\Uninstall Astra Browser.exe"
  RMDir "$INSTDIR"
SectionEnd

; The per-user installer of Thalvi in Blood, beside a released Thalvi and without touching it. `package/windows.ps1` runs this
; with STAGE (the folder with the files), VERSION, COMMAS (as four numbers), SIZE (in KB), ICON and OUT defined.
;
; /S installs without a window. /UPDATE is what the app itself passes: it is started again afterwards, whatever happened.
Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include MUI2.nsh
!include FileFunc.nsh
!include LogicLib.nsh
!include WinVer.nsh

!define NAME "Thalvi in Blood"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"
!define APPROVED "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"

Name "${NAME}"
OutFile "${OUT}"
; Not %LOCALAPPDATA%\Thalvi, where both programs keep their data.
InstallDir "$LOCALAPPDATA\Programs\${NAME}"
InstallDirRegKey HKCU "${UNINSTALL}" "InstallLocation"
VIProductVersion "${COMMAS}"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "FileDescription" "${NAME} installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" ""

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\thalvi.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Var Update

; The installed copy asks its own processes to quit, so a Thalvi or a Blood from elsewhere is left alone.
!macro QUIT
  ${If} ${FileExists} "$INSTDIR\thalvi.exe"
    ${Do}
      nsExec::Exec '"$INSTDIR\thalvi.exe" quit'
      Pop $0
      ${If} $0 == 0
        ${ExitDo}
      ${EndIf}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${NAME} is still running. Quit it from its tray icon, then try again." /SD IDCANCEL IDRETRY +2
      Abort "${NAME} is still running."
    ${Loop}
  ${EndIf}
!macroend

Function .onInit
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  ${IfNot} ${Errors}
    StrCpy $Update 1
  ${EndIf}
  ; Older systems do not know the manifest's `consoleAllocationPolicy`.
  ${IfNot} ${AtLeastBuild} 26100
    MessageBox MB_OK|MB_ICONINFORMATION "Before Windows 11 24H2, a console window opens together with ${NAME}." /SD IDOK
  ${EndIf}
FunctionEnd

Function .onInstFailed
  ${If} $Update == 1
    Exec '"$INSTDIR\thalvi.exe"'
  ${EndIf}
FunctionEnd

Section
  !insertmacro QUIT
  SetOutPath "$INSTDIR"
  ClearErrors
  File "${STAGE}\*.*"
  File /r "${STAGE}\licenses"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  ${If} ${Errors}
    Abort "Some files could not be written to $INSTDIR."
  ${EndIf}
  CreateShortCut "$SMPROGRAMS\${NAME}.lnk" "$INSTDIR\thalvi.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\thalvi.exe"
  WriteRegStr HKCU "${UNINSTALL}" "Publisher" "NotPellew"
  WriteRegStr HKCU "${UNINSTALL}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL}" "EstimatedSize" ${SIZE}
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
  ${If} $Update == 1
    Exec '"$INSTDIR\thalvi.exe"'
  ${EndIf}
SectionEnd

Section "Uninstall"
  !insertmacro QUIT
  SetOutPath "$TEMP"
  Delete "$SMPROGRAMS\${NAME}.lnk"
  DeleteRegValue HKCU "${RUN}" "${NAME}"
  DeleteRegValue HKCU "${APPROVED}" "${NAME}"
  DeleteRegKey HKCU "${UNINSTALL}"
  Delete "$INSTDIR\thalvi.exe"
  Delete "$INSTDIR\thalvi-settings.exe"
  Delete "$INSTDIR\tinyasr.dll"
  Delete "$INSTDIR\vcruntime140.dll"
  RMDir /r "$INSTDIR\licenses"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  ; What Blood alone keeps in Thalvi's folders. The settings, models and history are Thalvi's too, so they stay; a folder
  ; goes only when nothing is left in it. The app takes these paths from the environment, so this does as well.
  ReadEnvStr $0 APPDATA
  Delete "$0\thalvi\blood.json"
  Delete "$0\thalvi\blood-update.json"
  RMDir "$0\thalvi"
  ReadEnvStr $0 LOCALAPPDATA
  Delete "$0\thalvi\blood.lock"
  Delete "$0\thalvi\blood-dismissed.json"
  RMDir /r "$0\thalvi\blood-update"
  RMDir "$0\thalvi"
SectionEnd

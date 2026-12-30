; Installs for the current user, without administrator rights.
; /S is silent, except for updates from older apps that also pass --updated.

Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!define ID "io.github.vkpdeveloper.t3coderune"
; Its own folder and entry, so the Electron app stays as it is.
!define FOLDER "T3 Code Rune"
!define CLASSES "Software\Classes"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\${ID}"

Var Updating
Var Installing
Var Previous
Name "T3 Code Rune"
AllowSkipFiles off
OutFile "${SETUP}"
InstallDir "$LOCALAPPDATA\Programs\${FOLDER}"
InstallDirRegKey HKCU "${UNINSTALL}" "InstallLocation"
RequestExecutionLevel user
!ifdef RELEASE
  SetCompressor /SOLID lzma
  SetCompressorDictSize 16
!else
  SetCompressor /SOLID zlib
!endif
ManifestDPIAware true

VIProductVersion "${VERSION_NUMBERS}"
VIAddVersionKey "ProductName" "T3 Code Rune"
VIAddVersionKey "FileDescription" "T3 Code Rune"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "CompanyName" "T3 Code Rune contributors"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 T3 Tools Inc. and contributors"

!define MUI_ICON "${FILES}\icon.ico"
!define MUI_UNICON "${FILES}\icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\t3code.exe"
!define MUI_PAGE_CUSTOMFUNCTION_SHOW ShowProgress
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipUpdateFinish
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Keep the handle until process exit, including the Finish page. A duplicate must
; never get as far as checking files, even when the first copy has no window.
!macro SingleSetup
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\${ID}.setup") p.r0 ?e'
  Pop $1
  ${If} $0 == 0
  ${OrIf} $1 == 183 ; ERROR_ALREADY_EXISTS
    ; Modern UI appends a space to the dialog caption.
    FindWindow $0 "#32770" "T3 Code Rune Setup "
    ${If} $0 == 0
      FindWindow $0 "#32770" "T3 Code Rune Uninstall "
    ${EndIf}
    ${If} $0 != 0
      System::Call 'user32::ShowWindow(p r0, i 9)'
      System::Call 'user32::GetLastActivePopup(p r0) p.r0'
      System::Call 'user32::SetForegroundWindow(p r0)'
    ${EndIf}
    SetErrorLevel 2
    Quit
  ${EndIf}
!macroend

Function .onInit
  !insertmacro SingleSetup
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "--updated" $1
  ${IfNot} ${Errors}
    StrCpy $Updating 1
    SetSilent normal
    SetAutoClose true
  ${EndIf}
FunctionEnd

Function un.onInit
  !insertmacro SingleSetup
FunctionEnd

Function ShowProgress
  ${If} $Updating == 1
    !insertmacro MUI_HEADER_TEXT "Updating T3 Code Rune" "The app will reopen when the update finishes."
  ${EndIf}
FunctionEnd

Function SkipUpdateFinish
  ${If} $Updating == 1
    Abort
  ${EndIf}
FunctionEnd

; Manual installs explain a lock immediately. During an update the app is
; still closing its server, so give it time to exit without interrupting it.
!macro WaitFor FILE
  StrCpy $1 0
  ${DoWhile} ${FileExists} "${FILE}"
    ClearErrors
    FileOpen $0 "${FILE}" a
    ${IfNot} ${Errors}
      FileClose $0
      ${ExitDo}
    ${EndIf}
    ${If} $Updating == 1
    ${OrIf} ${Silent}
      ${If} $1 < 60
        ${If} $1 == 0
          DetailPrint "Waiting for T3 Code Rune to close..."
        ${EndIf}
        Sleep 500
        IntOp $1 $1 + 1
        ${Continue}
      ${EndIf}
    ${EndIf}
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "T3 Code Rune is still running. Quit it, then try again." /SD IDCANCEL IDRETRY +3
    SetErrorLevel 2
    Quit
    StrCpy $1 0
  ${Loop}
!macroend

Section "Install"
  !insertmacro WaitFor "$INSTDIR\t3code.exe"
  ; The browser keeps its native messaging host running between Rune sessions.
  ; It locks node.exe for writing, but we can still move the whole directory.
  ${If} $Updating != 1
    !insertmacro WaitFor "$INSTDIR\resources\node.exe"
  ${EndIf}

  ; The new executable can explain an early launch before the server is ready.
  ; Replace it before touching the old server in case Windows still has it locked.
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\${ID}.installing") p.s'
  Pop $Installing
  ${If} $Installing == 0
    Abort "Could not start setup."
  ${EndIf}
  RMDir /r "$INSTDIR\.rune-next"
  SetOutPath "$INSTDIR\.rune-next"
  File "${FILES}\t3code.exe"
  ; Never expose an executable that is still being extracted. MOVEFILE_REPLACE_EXISTING
  ; fails without disturbing the installed copy if it was opened during extraction.
  replace:
  System::Call 'kernel32::MoveFileExW(w "$INSTDIR\.rune-next\t3code.exe", w "$INSTDIR\t3code.exe", i 1) i.r0'
  ${If} $0 == 0
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Could not replace T3 Code Rune. Close the app and try again." /SD IDCANCEL IDRETRY replace
    SetErrorLevel 2
    Quit
  ${EndIf}

  ; Unpack alongside the working server. Cancellation or an extraction error
  ; must not leave a partially written resources directory.
  File /r "${FILES}\resources"
  SetOutPath "$INSTDIR"
  ${If} ${FileExists} "$INSTDIR\resources\*.*"
    ; A host may span several updates. Leave its locked files for a later cleanup.
    CreateDirectory "$INSTDIR\.rune-previous"
    StrCpy $Previous 0
    ${DoWhile} ${FileExists} "$INSTDIR\.rune-previous\$Previous\*.*"
      IntOp $Previous $Previous + 1
    ${Loop}
    ClearErrors
    Rename "$INSTDIR\resources" "$INSTDIR\.rune-previous\$Previous"
    IfErrors failed
  ${EndIf}
  ClearErrors
  Rename "$INSTDIR\.rune-next\resources" "$INSTDIR\resources"
  ${If} ${Errors}
    ${If} $Previous != ""
      Rename "$INSTDIR\.rune-previous\$Previous" "$INSTDIR\resources"
    ${EndIf}
    failed:
    MessageBox MB_ICONSTOP "Could not replace the server files. Close T3 Code Rune and run setup again." /SD IDOK
    Abort
  ${EndIf}
  RMDir "$INSTDIR\.rune-next"
  RMDir /r "$INSTDIR\.rune-previous"
  File "${FILES}\icon.ico"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Windows can keep these files compressed and unpack them as it reads them. Where that does not
  ; work, they stay as they are. LZX saves a fifth more, but takes 25 seconds instead of 6.
  ; /D can point at a shared folder. Only recurse into the server we just installed.
  nsExec::Exec /TIMEOUT=60000 '"$SYSDIR\compact.exe" /c /a /i /q /exe:xpress16k t3code.exe icon.ico uninstall.exe'
  Pop $0
  nsExec::Exec /TIMEOUT=60000 '"$SYSDIR\compact.exe" /c /s:"$INSTDIR\resources" /a /i /q /exe:xpress16k "*"'
  Pop $0

  CreateShortCut "$SMPROGRAMS\T3 Code Rune.lnk" "$INSTDIR\t3code.exe" "" "$INSTDIR\icon.ico"

  WriteRegStr HKCU "${CLASSES}\t3code" "" "URL:T3 Code Rune"
  WriteRegStr HKCU "${CLASSES}\t3code" "URL Protocol" ""
  WriteRegStr HKCU "${CLASSES}\t3code\DefaultIcon" "" "$INSTDIR\icon.ico"
  WriteRegStr HKCU "${CLASSES}\t3code\shell\open\command" "" '"$INSTDIR\t3code.exe" "%1"'

  ; The name and picture on notifications.
  WriteRegStr HKCU "${CLASSES}\AppUserModelId\${ID}" "DisplayName" "T3 Code Rune"
  WriteRegStr HKCU "${CLASSES}\AppUserModelId\${ID}" "IconUri" "$INSTDIR\icon.ico"

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "T3 Code Rune"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\icon.ico"
  WriteRegStr HKCU "${UNINSTALL}" "Publisher" "T3 Code Rune contributors"
  WriteRegStr HKCU "${UNINSTALL}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL}" "EstimatedSize" $0
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
  System::Call 'kernel32::CloseHandle(p $Installing)'
SectionEnd

Function .onInstSuccess
  ${If} $Updating == 1
  ${OrIf} ${Silent}
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} $0 "--force-run" $1
    ${IfNot} ${Errors}
      Exec '"$INSTDIR\t3code.exe"'
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "Uninstall"
  !insertmacro WaitFor "$INSTDIR\t3code.exe"
  !insertmacro WaitFor "$INSTDIR\resources\node.exe"

  Delete "$PROFILE\.t3-code-rune\userdata\rune-updates\update.exe"
  RMDir "$PROFILE\.t3-code-rune\userdata\rune-updates"
  RMDir /r "$INSTDIR\.rune-next"
  RMDir /r "$INSTDIR\.rune-previous"
  Delete "$SMPROGRAMS\T3 Code Rune.lnk"
  Delete "$INSTDIR\t3code.exe"
  Delete "$INSTDIR\icon.ico"
  RMDir /r "$INSTDIR\resources"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ; The Electron app may have taken these over since.
  ReadRegStr $0 HKCU "${CLASSES}\t3code\shell\open\command" ""
  ${If} $0 == '"$INSTDIR\t3code.exe" "%1"'
    DeleteRegKey HKCU "${CLASSES}\t3code"
  ${EndIf}
  ReadRegStr $0 HKCU "${CLASSES}\AppUserModelId\${ID}" "IconUri"
  ${If} $0 == "$INSTDIR\icon.ico"
    DeleteRegKey HKCU "${CLASSES}\AppUserModelId\${ID}"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL}"
SectionEnd

; The Electron version (1.0) was made by another installer, so it is not replaced by itself. Both would listen on the
; same port and own the same Start-menu shortcut: take the old one out first. Its settings in %USERPROFILE%\.padcoding stay.
; electron-builder keeps the folder under Software\<id> and the uninstall command under ...\Uninstall\<id>.
!define OLD_ID "a8ae72ee-21a4-513b-ac5e-31fd03559e51"

!macro NSIS_HOOK_PREINSTALL
  ReadRegStr $R0 HKCU "Software\${OLD_ID}" "InstallLocation"
  ReadRegStr $R1 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${OLD_ID}" "UninstallString"
  ${If} $R1 != ""
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "이전 버전의 PadCoding을 제거하고 새 버전을 설치합니다.$\r$\n$\r$\n실행 중인 세션은 종료됩니다. 토큰, 기기 목록, 설정은 그대로 남습니다." /SD IDOK IDOK old_remove
    Abort
    old_remove:
    StrCpy $R2 "not found"
    ${If} $R0 != ""
    ${AndIf} ${FileExists} "$R0\Uninstall PadCoding.exe"
      ; The old uninstaller closes a running PadCoding itself. _?= makes it run in place, so that it is waited for.
      ExecWait '"$R0\Uninstall PadCoding.exe" /S /KEEP_APP_DATA /currentuser _?=$R0' $R2
    ${EndIf}
    ${If} $R2 == 0
      Delete "$R0\Uninstall PadCoding.exe"
      RMDir "$R0"
    ${Else}
      MessageBox MB_OK|MB_ICONEXCLAMATION "이전 버전을 제거하지 못했습니다 ($R2). Windows 설정 → 앱에서 이전 PadCoding을 제거한 뒤 다시 설치하세요." /SD IDOK
      Abort
    ${EndIf}
  ${EndIf}
!macroend

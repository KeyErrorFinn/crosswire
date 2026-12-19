; Extra install/uninstall steps for the Crosswire NSIS installer (per-machine install, so it runs
; elevated):
;   * registers the virtual camera DLL (HKLM COM class) so Windows' Frame Server can load it
;   * adds a Windows Firewall rule for the app (pairing port + dynamic UDP media ports)
;   * prepares a log folder for the virtual camera

!define VCAM_CLSID "{5B7C2E6A-3F1D-4C8B-9A52-6D0E1F4B7A31}"
; Names that live in machine-wide namespaces carry the owner's name, so another program that is also called
; "Crosswire" cannot clash with them (or have its firewall rule deleted by "delete rule name=...").
!define FW_RULE "KeyErrorFinn Crosswire"
!define FW_RULE_LEGACY "Crosswire"
!define DATA_VENDOR "KeyErrorFinn"
!define DATA_APP "Crosswire"

; Removes an earlier install of this app that still has an old name ("Multi-PC Streamer", "Patchbay"):
; otherwise both would stay installed and the old uninstaller would later unregister the virtual camera
; they share. Settings are not touched. Arguments: product name, a label-safe id.
!macro RemoveOldProduct NAME ID
  SetRegView 64
  ReadRegStr $R0 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}" "InstallLocation"
  StrCmp $R0 "" 0 +4
    SetRegView 32
    ReadRegStr $R0 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}" "InstallLocation"
    SetRegView 64
  StrCmp $R0 "" skip_${ID}
    ; InstallLocation may be quoted.
    StrCpy $R1 $R0 1
    StrCmp $R1 '"' 0 +2
      StrCpy $R0 $R0 -1 1
    IfFileExists "$R0\uninstall.exe" 0 skip_${ID}
      DetailPrint "Removing the previous version (${NAME})..."
      ExecWait '"$R0\uninstall.exe" /S _?=$R0'
      Delete "$R0\uninstall.exe"
      RMDir "$R0"
      DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"
      SetRegView 32
      DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"
      SetRegView 64
      nsExec::Exec 'net stop FrameServer'
      Pop $0
  skip_${ID}:
  nsExec::Exec 'netsh advfirewall firewall delete rule name="${NAME}"'
  Pop $0
!macroend

!macro NSIS_HOOK_PREINSTALL
  ; The camera service keeps the virtual camera DLL loaded; release it so an update can replace the file.
  nsExec::Exec 'net stop FrameServer'
  Pop $0

  !insertmacro RemoveOldProduct "Multi-PC Streamer" multipc
  !insertmacro RemoveOldProduct "Patchbay" patchbay
!macroend

!macro NSIS_HOOK_POSTINSTALL
  SetRegView 64
  WriteRegStr HKLM "SOFTWARE\Classes\CLSID\${VCAM_CLSID}" "" "Crosswire Virtual Camera"
  WriteRegStr HKLM "SOFTWARE\Classes\CLSID\${VCAM_CLSID}\InprocServer32" "" "$INSTDIR\crosswire_vcam.dll"
  WriteRegStr HKLM "SOFTWARE\Classes\CLSID\${VCAM_CLSID}\InprocServer32" "ThreadingModel" "Both"

  ; Log folder. The Frame Server runs as LocalService (S-1-5-19); ordinary users may read the log.
  ReadEnvStr $0 ProgramData
  CreateDirectory "$0\${DATA_VENDOR}\${DATA_APP}"
  nsExec::Exec 'icacls "$0\${DATA_VENDOR}\${DATA_APP}" /grant "*S-1-5-19:(OI)(CI)M" "*S-1-5-32-545:(OI)(CI)RX"'
  Pop $1
  ; The log used to live directly in "%ProgramData%\Crosswire": tidy that up (only our log; the folder only if
  ; it is then empty, in case it belongs to something else).
  Delete "$0\${DATA_APP}\vcam.log"
  RMDir "$0\${DATA_APP}"

  ; Firewall: allow this program from the local subnet on any network profile (replaces any earlier rule
  ; of ours). "Any profile" matters because Hyper-V's Default Switch is classified as Public; restricting
  ; the remote address to the local subnet keeps other networks out. Pairing is PIN-protected as well.
  nsExec::Exec 'netsh advfirewall firewall delete rule name="${FW_RULE}"'
  Pop $1
  ; The rule of earlier versions had the bare name: remove it, but only if it is for this program.
  nsExec::Exec 'netsh advfirewall firewall delete rule name="${FW_RULE_LEGACY}" program="$INSTDIR\${MAINBINARYNAME}.exe"'
  Pop $1
  nsExec::Exec 'netsh advfirewall firewall add rule name="${FW_RULE}" dir=in action=allow program="$INSTDIR\${MAINBINARYNAME}.exe" enable=yes profile=any remoteip=localsubnet'
  Pop $1

  nsExec::Exec 'net start FrameServer'
  Pop $1
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec 'net stop FrameServer'
  Pop $0
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  SetRegView 64
  DeleteRegKey HKLM "SOFTWARE\Classes\CLSID\${VCAM_CLSID}"
  nsExec::Exec 'netsh advfirewall firewall delete rule name="${FW_RULE}"'
  Pop $0
  nsExec::Exec 'netsh advfirewall firewall delete rule name="${FW_RULE_LEGACY}" program="$INSTDIR\${MAINBINARYNAME}.exe"'
  Pop $0
  ReadEnvStr $0 ProgramData
  RMDir /r "$0\${DATA_VENDOR}\${DATA_APP}"
  RMDir "$0\${DATA_VENDOR}"
  nsExec::Exec 'net start FrameServer'
  Pop $0
!macroend

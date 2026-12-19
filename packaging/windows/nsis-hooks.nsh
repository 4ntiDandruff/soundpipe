; SoundPipe Windows NSIS Installer Hooks
; - Registers Windows Firewall rules for TCP 47100, UDP 47101, and mDNS UDP 5353
; - Registers per-user tray autostart ("soundpipe.exe --minimized")
; - Cleanly removes rules, autostart entry, and running daemons on uninstall

!macro NSIS_HOOK_POSTINSTALL
  ; Clean any stale SoundPipe firewall rules before creating fresh ones
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="SoundPipe Control (TCP 47100)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="SoundPipe Media (UDP 47101)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="SoundPipe Discovery (mDNS UDP 5353)"'

  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="SoundPipe Control (TCP 47100)" dir=in action=allow program="$INSTDIR\soundpiped.exe" protocol=TCP localport=47100 profile=private,domain'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="SoundPipe Media (UDP 47101)" dir=in action=allow program="$INSTDIR\soundpiped.exe" protocol=UDP localport=47101 profile=private,domain'
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="SoundPipe Discovery (mDNS UDP 5353)" dir=in action=allow program="$INSTDIR\soundpiped.exe" protocol=UDP localport=5353 profile=private,domain'

  ; Autostart tray app minimized at Windows login
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "SoundPipe" '"$INSTDIR\soundpipe.exe" --minimized'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Stop running GUI and background daemon before removing files
  nsExec::ExecToLog 'taskkill /F /IM soundpipe.exe'
  nsExec::ExecToLog 'taskkill /F /IM soundpiped.exe'

  ; Remove autostart entry and firewall rules
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "SoundPipe"
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="SoundPipe Control (TCP 47100)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="SoundPipe Media (UDP 47101)"'
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="SoundPipe Discovery (mDNS UDP 5353)"'
!macroend

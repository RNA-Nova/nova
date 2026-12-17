Option Explicit

Dim shell, script
Set shell = CreateObject("WScript.Shell")
script = """C:\Program Files\PowerShell\7\pwsh.exe"" -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File """ & Replace(WScript.ScriptFullName, ".vbs", ".ps1") & """"
shell.Run script, 0, False

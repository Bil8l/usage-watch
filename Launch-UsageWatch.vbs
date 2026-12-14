Set WshShell = CreateObject("WScript.Shell")
Set FSO = CreateObject("Scripting.FileSystemObject")
scriptDir = FSO.GetParentFolderName(WScript.ScriptFullName)
WshShell.CurrentDirectory = scriptDir

distExe = FSO.BuildPath(scriptDir, "dist\UsageWatch.exe")
targetExe = FSO.BuildPath(scriptDir, "target\release\UsageWatch.exe")

If FSO.FileExists(distExe) Then
  exePath = distExe
ElseIf FSO.FileExists(targetExe) Then
  exePath = targetExe
Else
  MsgBox "UsageWatch.exe was not found in dist\ or target\release\." & vbCrLf & "Build it first with: cargo build --release", vbExclamation, "Usage Watch"
  WScript.Quit 1
End If

WshShell.Run """" & exePath & """", 1, False

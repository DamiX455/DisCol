param([string]$Mode='views',[string]$Blender=(Get-ChildItem "$HOME/Downloads/blender-5.3*/blender.exe" | Select-Object -First 1).FullName,
[string]$Out="$PSScriptRoot/../../../t19-lily-pruebas",[string]$Source="$PSScriptRoot/../../../../DisCol-Material/lily")
$ErrorActionPreference='Stop'
if(Get-Process blender -ErrorAction SilentlyContinue){throw "Blender ocupado"}
$script="$PSScriptRoot/lily.py"
if($Mode -eq 'env'){$script="$HOME/.codex/skills/blender-core/scripts/env_report.py"}
$params="-- $Mode `"$Out`" `"$Source`""
if($Mode -eq 'env'){$params="--"}
$p=Start-Process -FilePath $Blender -WindowStyle Hidden -PassThru -ArgumentList "--background --factory-startup --python-exit-code 1 -P ""$script"" $params" -RedirectStandardOutput "$Out/$Mode.log" -RedirectStandardError "$Out/$Mode.err"
$null=$p.Handle
$p.PriorityClass='Idle'
$p.WaitForExit()
Get-Content "$Out/$Mode.log" -Tail 12
if($p.ExitCode -ne 0){Get-Content "$Out/$Mode.err" -Tail 12; throw "Blender $($p.ExitCode)"}



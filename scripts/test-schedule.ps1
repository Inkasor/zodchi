param([string]$Archive)
$ErrorActionPreference='Stop'
if(!$Archive){throw 'Archive is required for the offline test'}
$Archive=(Get-Item -LiteralPath $Archive).FullName
$base=Join-Path (Split-Path $PSScriptRoot -Parent) '.agent-tmp\packaging'
New-Item -ItemType Directory -Path $base -Force | Out-Null
$root=Join-Path $base "schedule-$([guid]::NewGuid().ToString('N'))"
Import-Module ScheduledTasks
$mock=@{task=$null;registered=[Collections.Generic.List[object]]::new();disabled=[Collections.Generic.List[object]]::new()}
function Get-ScheduledTask { $mock.task }
function Register-ScheduledTask {
 param($TaskName,$TaskPath,$Description,$Action,$Trigger,$Principal,$Settings,[switch]$Force)
 if($mock.task -and !$Force){throw 'Task already exists'}
 $mock.registered.Add(@{}+$PSBoundParameters)
 $mock.task=[pscustomobject]@{TaskName=$TaskName;TaskPath=$TaskPath;Description=$Description;Actions=@($Action);Principal=$Principal}
}
function Disable-ScheduledTask { param($InputObject) $mock.disabled.Add($InputObject) }
function Assert($ok,$what){if(!$ok){throw "FAIL: $what"}}
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
$sid=$identity.User.Value
$exe=Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'
$line="-NoProfile -NonInteractive -WindowStyle Hidden -File `"$root\update.ps1`" -InstallRoot `"$root`""
function Test-Registration($call,[bool]$force){
 Assert ($call.TaskName -ceq "Zodchi Update $sid" -and $call.TaskPath -ceq '\') 'task name and path'
 Assert ($call.Description -ceq "Zodchi auto-update for $sid") 'description'
 Assert ([bool]$call.Force -eq $force) 'Force'
 $actions=@($call.Action)
 Assert ($actions.Count -eq 1 -and $actions[0].Execute -ceq $exe -and $actions[0].Arguments -ceq $line) 'action'
 $triggers=@($call.Trigger)
 $daily=@($triggers | Where-Object {$_.CimClass.CimClassName -eq 'MSFT_TaskDailyTrigger'})
 $logon=@($triggers | Where-Object {$_.CimClass.CimClassName -eq 'MSFT_TaskLogonTrigger'})
 Assert ($triggers.Count -eq 2 -and $daily.Count -eq 1 -and $logon.Count -eq 1) 'trigger types'
 Assert ($daily[0].DaysInterval -eq 1 -and $daily[0].StartBoundary -match 'T12:00:00') 'daily trigger'
 Assert ($logon[0].UserId -eq $identity.Name) 'logon user'
 $p=$call.Principal
 Assert ($p.UserId -eq $identity.Name -and "$($p.LogonType)" -eq 'Interactive' -and "$($p.RunLevel)" -eq 'Limited') 'principal'
 $s=$call.Settings
 Assert ("$($s.MultipleInstances)" -eq 'IgnoreNew' -and $s.StartWhenAvailable) 'instance settings'
 Assert (!$s.DisallowStartIfOnBatteries -and !$s.StopIfGoingOnBatteries -and $s.ExecutionTimeLimit -eq 'PT1H') 'power and time limit'
}
& "$PSScriptRoot\install.ps1" -Client cli -Archive $Archive -InstallRoot $root | Out-Null
Assert ($mock.registered.Count -eq 1) 'install registers once'
Test-Registration $mock.registered[0] $false
$schedule="$PSScriptRoot\schedule.ps1"
& $schedule -InstallRoot $root | Out-Null
Assert ($mock.registered.Count -eq 2) 're-registration'
Test-Registration $mock.registered[1] $true
& $schedule -InstallRoot $root -Disable | Out-Null
Assert ($mock.disabled.Count -eq 1 -and [object]::ReferenceEquals($mock.disabled[0],$mock.task)) 'disable'
Assert ($mock.registered.Count -eq 2) 'disable does not register'
$mock.task.Description='Foreign task'
foreach($off in $false,$true){
 $message=''
 try{& $schedule -InstallRoot $root -Disable:$off | Out-Null}catch{$message=$_.Exception.Message}
 Assert ($message -like 'Foreign or different task exists*') "conflict refusal, Disable=$off"
}
Assert ($mock.registered.Count -eq 2 -and $mock.disabled.Count -eq 1) 'conflicting task unchanged'
Write-Output "Schedule test passed: $root"

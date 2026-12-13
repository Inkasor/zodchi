Param([Parameter(Mandatory)][string]$InstallRoot,[switch]$Disable)
$ErrorActionPreference='Stop'
if($InstallRoot -notmatch '^[A-Za-z]:\\' -or $InstallRoot -match '["%$\x00-\x1f]' -or $InstallRoot.Substring(2).Contains(':')){throw 'InstallRoot must be a safe local full path'}
$root=[IO.Path]::GetFullPath($InstallRoot).TrimEnd('\')
if($root -notmatch '^[A-Za-z]:\\[^\\]' -or ([IO.DriveInfo]$root.Substring(0,3)).DriveType -ne 'Fixed'){throw 'InstallRoot must be a folder on a fixed local drive'}
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
$sid=$identity.User.Value
$name="Zodchi Update $sid"
$mark="Zodchi auto-update for $sid"
$script="$root\update.ps1"
$exe=Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'
$line="-NoProfile -NonInteractive -WindowStyle Hidden -File `"$script`" -InstallRoot `"$root`""
$task=Get-ScheduledTask | Where-Object {$_.TaskPath -eq '\' -and $_.TaskName -eq $name}
if($task){
 $user=$task.Principal.UserId
 if($user -and $user -notmatch '^S-1-'){$user=([Security.Principal.NTAccount]$user).Translate([Security.Principal.SecurityIdentifier]).Value}
 $actions=@($task.Actions)
 if($task.Description -cne $mark -or $user -ne $sid -or $actions.Count -ne 1 -or $actions[0].Execute -ne $exe -or $actions[0].Arguments -ne $line){throw "Foreign or different task exists: $name. No changes made."}
}
if($Disable){
 if($task){Disable-ScheduledTask -InputObject $task | Out-Null}
 Write-Output "Auto-update disabled: $name"
 return
}
if(!(Test-Path -LiteralPath $script -PathType Leaf)){throw "Missing $script"}
$item=Get-Item -LiteralPath $root -Force
while($item){
 if($item.Attributes -band [IO.FileAttributes]::ReparsePoint){throw "Reparse point in path: $($item.FullName)"}
 $item=$item.Parent
}
if((Get-Item -LiteralPath $script -Force).Attributes -band [IO.FileAttributes]::ReparsePoint){throw "Reparse point: $script"}
$trusted=@($sid,'S-1-5-18','S-1-5-32-544')
foreach($path in $root,$script){
 $acl=Get-Acl -LiteralPath $path
 if($trusted -notcontains $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value){throw "Untrusted owner: $path"}
 foreach($rule in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])){
  if($rule.AccessControlType -eq 'Allow' -and ($trusted+'S-1-3-0') -notcontains $rule.IdentityReference.Value -and ([int]$rule.FileSystemRights -band 0x500D0046)){throw "Writable by others: $path"}
 }
}
$action=New-ScheduledTaskAction -Execute $exe -Argument $line
$triggers=@((New-ScheduledTaskTrigger -Daily -At '12:00'),(New-ScheduledTaskTrigger -AtLogOn -User $identity.Name))
# A floating boundary keeps noon local across daylight saving changes.
$triggers[0].StartBoundary=[DateTime]::Today.AddHours(12).ToString('s',[Globalization.CultureInfo]::InvariantCulture)
$principal=New-ScheduledTaskPrincipal -UserId $identity.Name -LogonType Interactive -RunLevel Limited
$settings=New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 1)
Register-ScheduledTask -TaskName $name -TaskPath '\' -Description $mark -Action $action -Trigger $triggers -Principal $principal -Settings $settings -Force:([bool]$task) | Out-Null
Write-Output "Auto-update enabled: $name"

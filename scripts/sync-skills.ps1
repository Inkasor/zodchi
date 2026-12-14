param(
 [Parameter(Mandatory)][string]$InstallRoot,
 [ValidateSet('codex','claude')][string]$Client,
 [switch]$Install
)
Set-StrictMode -Version 2
$ErrorActionPreference='Stop'

$categories='unsafe-path','config-invalid','version-invalid','node-missing','node-start-failed','node-failed','timeout','registry-locked','registry-save-failed'
$ws='[ \t\r\n]*'
$explicit=$PSBoundParameters.ContainsKey('Client')
if($Install -and !$explicit){throw 'sync-skills: -Install requires -Client'}
# ValidateSet ignores case; client names are lowercase only.
if($explicit -and $Client -cnotin 'codex','claude'){throw 'sync-skills: invalid client'}
if($InstallRoot -notmatch '\A([A-Za-z]:[\\/]|\\\\)'){throw 'sync-skills failed: unsafe-path'}
try{$root=[IO.Path]::GetFullPath($InstallRoot)}catch{throw 'sync-skills failed: unsafe-path'}
# A trailing separator would make attribute checks follow a junction.
if($root.Length -gt 3){$root=$root.TrimEnd('\')}
$registryPath=[IO.Path]::Combine($root,'skill-clients.json')

function Get-Category($Record){
 $text=$Record.Exception.Message
 if($categories -ccontains $text){return $text}
 'unexpected'
}

function Get-PathAttributes([string]$Path){
 try{return [IO.File]::GetAttributes($Path)}
 catch [IO.FileNotFoundException]{return $null}
 catch [IO.DirectoryNotFoundException]{return $null}
 catch{throw 'unsafe-path'}
}

function Assert-TrustedItem([string]$Path,[switch]$Directory){
 $attributes=Get-PathAttributes $Path
 if($null -eq $attributes){throw 'unsafe-path'}
 if(([int]$attributes -band [int][IO.FileAttributes]::ReparsePoint) -ne 0){throw 'unsafe-path'}
 $isDirectory=([int]$attributes -band [int][IO.FileAttributes]::Directory) -ne 0
 if($isDirectory -ne $Directory.IsPresent){throw 'unsafe-path'}
}

function Read-SmallText([string]$Path,[string]$Category){
 Assert-TrustedItem $Path
 try{
  $bytes=[IO.File]::ReadAllBytes($Path)
  if($bytes.Length -gt 4096){throw $Category}
  # GetString keeps a BOM, so the anchored patterns reject it.
  return (New-Object Text.UTF8Encoding $false,$true).GetString($bytes)
 }catch{throw $Category}
}

# Returns $null when the list is missing, otherwise an array of client names.
function Read-ClientRegistry{
 Assert-TrustedItem $root -Directory
 if($null -eq (Get-PathAttributes $registryPath)){return $null}
 $text=Read-SmallText $registryPath 'config-invalid'
 $item='"(?:codex|claude)"'
 $list='\[' + $ws + $item + '(?:' + $ws + ',' + $ws + $item + ')?' + $ws + '\]'
 $v='"version"' + $ws + ':' + $ws + '1'
 $c='"clients"' + $ws + ':' + $ws + $list
 $pattern='\A' + $ws + '\{' + $ws + '(?:' + $v + $ws + ',' + $ws + $c + '|' + $c + $ws + ',' + $ws + $v + ')' + $ws + '\}' + $ws + '\z'
 if($text -cnotmatch $pattern){throw 'config-invalid'}
 $names=@([regex]::Matches($text,'"(codex|claude)"') | ForEach-Object {$_.Groups[1].Value})
 if($names.Count -eq 2 -and $names[0] -ceq $names[1]){throw 'config-invalid'}
 return ,$names
}

function Get-ActiveVersionScript{
 Assert-TrustedItem $root -Directory
 $text=Read-SmallText ([IO.Path]::Combine($root,'current.json')) 'version-invalid'
 $part='(?:0|[1-9][0-9]*)'
 $pattern='\A' + $ws + '\{' + $ws + '"version"' + $ws + ':' + $ws + '"(' + $part + '\.' + $part + '\.' + $part + ')"' + $ws + '\}' + $ws + '\z'
 if($text -cnotmatch $pattern){throw 'version-invalid'}
 $versionDir=[IO.Path]::Combine($root,$Matches[1])
 Assert-TrustedItem $versionDir -Directory
 $scriptsDir=[IO.Path]::Combine($versionDir,'scripts')
 Assert-TrustedItem $scriptsDir -Directory
 $modulePath=[IO.Path]::Combine($scriptsDir,'project-skills.mjs')
 Assert-TrustedItem $modulePath
 $modulePath
}

function Resolve-NodeExe{
 $found=@(Get-Command node.exe -CommandType Application -ErrorAction SilentlyContinue)
 if($found.Count -eq 0){throw 'node-missing'}
 $path=[string]$found[0].Path
 if($path -notmatch '\A([A-Za-z]:\\|\\\\)' -or [IO.Path]::GetExtension($path) -ne '.exe' -or !(Test-Path -LiteralPath $path -PathType Leaf)){throw 'node-missing'}
 $path
}

# .NET Framework has no ProcessStartInfo.ArgumentList; quote for CommandLineToArgvW.
function ConvertTo-WindowsArgument([string]$Value){
 '"' + ($Value -replace '(\\*)"','$1$1\"' -replace '(\\+)\z','$1$1') + '"'
}

function Invoke-ProjectSkills([string]$Node,[string]$ModulePath,[string]$ClientName,[bool]$DoInstall){
 $argumentList=@($ModulePath,$ClientName)
 if($DoInstall){$argumentList+='--install'}
 $info=New-Object Diagnostics.ProcessStartInfo
 $info.FileName=$Node
 $info.Arguments=(@($argumentList | ForEach-Object {ConvertTo-WindowsArgument $_}) -join ' ')
 $info.UseShellExecute=$false
 $info.CreateNoWindow=$true
 $info.RedirectStandardOutput=$true
 $info.RedirectStandardError=$true
 try{$process=[Diagnostics.Process]::Start($info)}catch{throw 'node-start-failed'}
 try{
  # Drain both pipes; raw tool output is never shown.
  $null=$process.StandardOutput.ReadToEndAsync()
  $null=$process.StandardError.ReadToEndAsync()
  if(!$process.WaitForExit(300000)){
   try{$process.Kill()}catch{throw 'timeout'}
   throw 'timeout'
  }
  if($process.ExitCode -ne 0){throw 'node-failed'}
 }finally{$process.Dispose()}
}

function Add-ClientToRegistry([string]$ClientName){
 $lockPath=[IO.Path]::Combine($root,'skill-clients.lock')
 if($null -ne (Get-PathAttributes $lockPath)){Assert-TrustedItem $lockPath}
 $lock=$null
 for($attempt=0;$attempt -lt 40 -and !$lock;$attempt++){
  try{$lock=[IO.File]::Open($lockPath,'OpenOrCreate','ReadWrite','None')}
  catch{Start-Sleep -Milliseconds 250}
 }
 if(!$lock){throw 'registry-locked'}
 try{
  $registered=Read-ClientRegistry
  $exists=$null -ne $registered
  $names=@()
  if($exists){$names=$registered}
  if($names -ccontains $ClientName){return}
  $names=@($names)+$ClientName
  $json='{"version":1,"clients":[' + (@($names | ForEach-Object {'"' + $_ + '"'}) -join ',') + ']}'
  try{
   $temp=[IO.Path]::Combine($root,"skill-clients-$([guid]::NewGuid().ToString('N')).tmp")
   [IO.File]::WriteAllText($temp,$json,(New-Object Text.UTF8Encoding $false))
   if($exists){[IO.File]::Replace($temp,$registryPath,[NullString]::Value)}
   else{[IO.File]::Move($temp,$registryPath)}
  }catch{throw 'registry-save-failed'}
 }finally{$lock.Dispose()}
}

if($explicit){
 $targets=@($Client)
}else{
 try{$targets=Read-ClientRegistry}catch{throw "sync-skills failed: $(Get-Category $_)"}
 if($null -eq $targets){return}
}
$failed=$false
foreach($name in $targets){
 try{
  $modulePath=Get-ActiveVersionScript
  $node=Resolve-NodeExe
  Invoke-ProjectSkills $node $modulePath $name $Install.IsPresent
  if($explicit){Add-ClientToRegistry $name}
  Write-Output "sync-skills: ${name}: ok"
 }catch{
  $failed=$true
  Write-Output "sync-skills: ${name}: failed ($(Get-Category $_))"
 }
}
if($failed){throw 'sync-skills failed'}

param(
 [Parameter(Mandatory)][ValidateSet('codex','claude','cli')][string]$Client,
 [string]$Archive,
 [switch]$NoAutoUpdate,
 [string]$InstallRoot = (Join-Path $env:LOCALAPPDATA 'Zodchi')
)
$ErrorActionPreference='Stop'
if($env:OS -ne 'Windows_NT' -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne 'X64'){throw 'Windows x64 required'}
$version='1.0.15'
$file="zodchi-$version-windows-x64.zip"
$url="https://github.com/Inkasor/zodchi/releases/download/v$version/$file"
$InstallRoot=[IO.Path]::GetFullPath($InstallRoot)
$dest=Join-Path $InstallRoot $version
# sync-skills.ps1 accepts lowercase client names only.
$Client=$Client.ToLowerInvariant()
function Get-NormalizedBytesHash([byte[]]$Data){
 $buffer=New-Object IO.MemoryStream
 $sha=[Security.Cryptography.SHA256]::Create()
 try{
  for($i=0;$i -lt $Data.Length;$i++){
   if($Data[$i] -eq 13 -and ($i+1) -lt $Data.Length -and $Data[$i+1] -eq 10){continue}
   $buffer.WriteByte($Data[$i])
  }
  ([BitConverter]::ToString($sha.ComputeHash($buffer.ToArray())) -replace '-','')
 }finally{
  $sha.Dispose()
  $buffer.Dispose()
 }
}
function Get-NormalizedScriptHash([string]$Path){
 Get-NormalizedBytesHash ([IO.File]::ReadAllBytes($Path))
}
# Stable zodchi.ps1 from v1.0.12-v1.0.14 stays compatible and is not replaced:
# the project work (cycle) fallback lives in the versioned module.
$legacyZodchi=@(
 '43D6AAE0C058774E3052B4D54337C93EBC20EA932629BA636154E0E2DD5DEB5D',
 '4116A774F0F38782E4A75C935CB912820AE7EC15A72BDA66836163CDD855D56E'
)
# Stable update.ps1 of the official v1.0.12-v1.0.14; only this one is migrated.
$legacyUpdate='462B80798E7D90C1FC5D19B071ECCE46022F9CB949A596F7E1CE6CD922413234'
# Only these active versions are switched to $version by this installer.
$transitionFrom=@('1.0.12','1.0.13','1.0.14')
# Rejects missing paths, links and unexpected item types.
function Assert-PlainItem([string]$Path,[switch]$Directory){
 try{$attributes=[IO.File]::GetAttributes($Path)}
 catch{throw "Different script at $Path. No changes made."}
 $isLink=([int]$attributes -band [int][IO.FileAttributes]::ReparsePoint) -ne 0
 $isDirectory=([int]$attributes -band [int][IO.FileAttributes]::Directory) -ne 0
 if($isLink -or $isDirectory -ne $Directory.IsPresent){throw "Different script at $Path. No changes made."}
}
# A transition needs both stable scripts present and known; custom ones already throw.
function Assert-TransitionScripts{
 $zodchiPlan=Get-StablePlan 'zodchi.ps1'
 $updatePlan=Get-StablePlan 'update.ps1'
 if($zodchiPlan -cnotin 'legacy','same' -or $updatePlan -cnotin 'migrate','same'){throw "Different active version $active. Use the existing updater."}
}
# Returns $null when the file is missing; rejects links and directories.
function Get-StableState([string]$Path){
 try{$attributes=[IO.File]::GetAttributes($Path)}
 catch [IO.FileNotFoundException]{return $null}
 catch [IO.DirectoryNotFoundException]{return $null}
 $blocked=[int][IO.FileAttributes]::ReparsePoint -bor [int][IO.FileAttributes]::Directory
 if(([int]$attributes -band $blocked) -ne 0){throw "Different script at $Path. No changes made."}
 'file'
}
function Get-StablePlan([string]$Name){
 $checker=Join-Path $InstallRoot $Name
 if($null -eq (Get-StableState $checker)){return 'copy'}
 $normalized=Get-NormalizedScriptHash $checker
 if($normalized -ceq $stableHash[$Name]){return 'same'}
 if($Name -ceq 'zodchi.ps1' -and $legacyZodchi -ccontains $normalized){return 'legacy'}
 if($Name -ceq 'update.ps1' -and $normalized -ceq $legacyUpdate){return 'migrate'}
 throw "Different script at $checker. No changes made."
}
if($Client -ne 'cli'){
 Get-Command $Client -ErrorAction Stop | Out-Null
 $major=& node -p 'parseInt(process.versions.node)'
 if($LASTEXITCODE -or [int]$major -lt 24){throw 'Node.js 24 or newer required for the plugin'}
}
foreach($name in 'update.ps1','zodchi.ps1'){$null=Get-StableState (Join-Path $InstallRoot $name)}
if(!(Test-Path -LiteralPath $InstallRoot)){
 $rootPath=$InstallRoot.TrimEnd('\')
 $parent=[IO.Path]::GetDirectoryName($rootPath)
 if($parent){[IO.Directory]::CreateDirectory($parent) | Out-Null}
 $acl=New-Object Security.AccessControl.DirectorySecurity
 $acl.SetAccessRuleProtection($true,$false)
 $userSid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
 foreach($sid in $userSid,'S-1-5-18','S-1-5-32-544'){
  $id=New-Object Security.Principal.SecurityIdentifier($sid)
  $rule=New-Object Security.AccessControl.FileSystemAccessRule($id,'FullControl','ContainerInherit,ObjectInherit','None','Allow')
  $acl.AddAccessRule($rule)
 }
 if($PSVersionTable.PSVersion.Major -ge 6){
  [IO.FileSystemAclExtensions]::Create((New-Object IO.DirectoryInfo($rootPath)),$acl)
 }else{
  [IO.Directory]::CreateDirectory($rootPath,$acl) | Out-Null
 }
}
if(!$Archive){
 $cache=Join-Path $InstallRoot 'downloads'
 New-Item -ItemType Directory -Path $cache -Force | Out-Null
 $Archive=Join-Path $cache $file
 Invoke-WebRequest -UseBasicParsing -Uri "$url.sha256" -OutFile "$Archive.sha256"
 Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $Archive
}
$Archive=(Get-Item -LiteralPath $Archive).FullName
$digest=(Get-Content -LiteralPath "$Archive.sha256" -Raw).Trim()
$hash=(Get-FileHash -LiteralPath $Archive -Algorithm SHA256).Hash.ToLowerInvariant()
if($digest -cne "$hash  $file"){throw 'SHA-256 mismatch'}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$stableHash=@{}
$zip=[IO.Compression.ZipFile]::OpenRead($Archive)
try{
 foreach($name in 'update.ps1','zodchi.ps1'){
  $entries=@($zip.Entries | Where-Object {$_.FullName.Replace('\','/') -ceq "scripts/$name"})
  if($entries.Count -ne 1){throw "Missing scripts/$name in archive"}
  $stream=$entries[0].Open()
  $memory=New-Object IO.MemoryStream
  try{
   $stream.CopyTo($memory)
   $stableHash[$name]=Get-NormalizedBytesHash $memory.ToArray()
  }finally{
   $memory.Dispose()
   $stream.Dispose()
  }
  $null=Get-StablePlan $name
 }
}finally{$zip.Dispose()}
if(Test-Path -LiteralPath $dest){
 $zip=[IO.Compression.ZipFile]::OpenRead($Archive)
 try{
  foreach($item in $zip.Entries){
   if(!$item.Name){continue}
   $existing=Join-Path $dest $item.FullName
   $stream=$item.Open()
   try{$expected=(Get-FileHash -InputStream $stream).Hash}finally{$stream.Dispose()}
   if(!(Test-Path -LiteralPath $existing -PathType Leaf) -or (Get-FileHash -LiteralPath $existing).Hash -ne $expected){throw "Different installation at $dest. No overwrite."}
  }
 }finally{$zip.Dispose()}
}else{
 $unpacked=Join-Path $InstallRoot "setup-$([guid]::NewGuid())"
 [IO.Compression.ZipFile]::ExtractToDirectory($Archive,$unpacked)
 for($attempt=0;;$attempt++){
  try{
   [IO.Directory]::Move($unpacked,$dest)
   break
  }catch{
   if($attempt -ge 4 -or $_.Exception.GetBaseException().HResult -notin -2147024891,-2147024864,-2147024863){throw}
   Start-Sleep -Milliseconds (200 -shl $attempt)
  }
 }
}
$exe=Join-Path $dest 'bin\zodchi.exe'
if((& $exe version) -ne "zodchi $version" -or $LASTEXITCODE){throw 'CLI check failed'}
if((& "$dest\bin\zodchi-gateway.exe" --version) -ne "zodchi-gateway $version" -or $LASTEXITCODE){throw 'Gateway check failed'}
$rows=& $exe asset-lod "$dest\examples\lod-error.txt"
if($LASTEXITCODE -ne 1 -or ($rows -join ',') -ne 'castle ok,tower fail'){throw 'Example check failed'}
$rows=& $exe asset-lod "$dest\examples\lod-ok.txt"
if($LASTEXITCODE -ne 0 -or ($rows -join ',') -ne 'castle ok,tower ok'){throw 'Valid example failed'}
Write-Output "Verified $exe SHA-256 (ZIP) $hash"
$current=Join-Path $InstallRoot 'current.json'
$lock=$null
try{
# Same lock as update.ps1; released before the hooks run.
$lock=New-Object IO.FileStream((Join-Path $InstallRoot 'update.lock'),[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
if(!(Test-Path -LiteralPath $current)){
 $temp=Join-Path $InstallRoot "initial-$([guid]::NewGuid()).tmp"
 [IO.File]::WriteAllText($temp,(@{version=$version}|ConvertTo-Json -Compress))
 [IO.File]::Move($temp,$current)
}
Assert-PlainItem $current
$active=[string](Get-Content -LiteralPath $current -Raw | ConvertFrom-Json).version
if($active -cin $transitionFrom){
 Assert-TransitionScripts
 foreach($path in $InstallRoot,(Join-Path $InstallRoot $active),$dest,(Join-Path $dest 'scripts')){Assert-PlainItem $path -Directory}
 foreach($name in 'update.ps1','zodchi.ps1'){
  if((Get-NormalizedScriptHash (Join-Path $dest "scripts\$name")) -cne $stableHash[$name]){throw "Different installation at $dest. No overwrite."}
 }
 $id=[guid]::NewGuid().ToString('N')
 $tmp=Join-Path $InstallRoot "current-$id.tmp"
 $bak=Join-Path $InstallRoot "current-$id.bak"
 try{
  [IO.File]::WriteAllText($tmp,(@{version=$version}|ConvertTo-Json -Compress),(New-Object Text.UTF8Encoding $false))
  # Re-check the pointer and both scripts right before switching.
  Assert-PlainItem $current
  $recheck=[string](Get-Content -LiteralPath $current -Raw | ConvertFrom-Json).version
  if($recheck -cne $active){throw "Different active version $recheck. Use the existing updater."}
  Assert-TransitionScripts
  [IO.File]::Replace($tmp,$current,$bak)
 }finally{
  if([IO.File]::Exists($tmp)){[IO.File]::Delete($tmp)}
 }
 Write-Output "Switched active version from $active to $version, previous pointer saved as $bak"
 $active=[string](Get-Content -LiteralPath $current -Raw | ConvertFrom-Json).version
}
if($active -cne $version){throw "Different active version $active. Use the existing updater."}
foreach($name in 'update.ps1','zodchi.ps1'){
 $checker=Join-Path $InstallRoot $name
 $sourceFile=Join-Path $dest "scripts\$name"
 if((Get-NormalizedScriptHash $sourceFile) -cne $stableHash[$name]){throw "Different installation at $dest. No overwrite."}
 $state=Get-StablePlan $name
 if($state -ceq 'copy'){
  [IO.File]::Copy($sourceFile,$checker)
 }elseif($state -ceq 'migrate'){
  $temp=Join-Path $InstallRoot "update-$([guid]::NewGuid().ToString('N')).tmp"
  $backup=Join-Path $InstallRoot "update.ps1.$([guid]::NewGuid().ToString('N')).bak"
  try{
   [IO.File]::Copy($sourceFile,$temp)
   if((Get-FileHash -LiteralPath $temp).Hash -ne (Get-FileHash -LiteralPath $sourceFile).Hash){throw "Different script at $temp"}
   [IO.File]::Replace($temp,$checker,$backup)
  }finally{
   if([IO.File]::Exists($temp)){[IO.File]::Delete($temp)}
  }
  Write-Output "Updated $checker, previous script saved as $backup"
 }
}
}finally{
 if($lock){$lock.Dispose()}
}
if(!$NoAutoUpdate){
 try{& "$dest\scripts\schedule.ps1" -InstallRoot $InstallRoot}
 catch{Write-Warning "Installed, but scheduling failed: $($_.Exception.Message)"}
}
if($Client -ne 'cli'){& "$dest\scripts\sync-skills.ps1" -InstallRoot $InstallRoot -Client $Client -Install}

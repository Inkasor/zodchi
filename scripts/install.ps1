param(
 [Parameter(Mandatory)][ValidateSet('codex','claude','cli')][string]$Client,
 [string]$Archive,
 [switch]$NoAutoUpdate,
 [string]$InstallRoot = (Join-Path $env:LOCALAPPDATA 'Zodchi')
)
$ErrorActionPreference='Stop'
if($env:OS -ne 'Windows_NT' -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne 'X64'){throw 'Windows x64 required'}
$version='1.0.12'
$file="zodchi-$version-windows-x64.zip"
$url="https://github.com/Inkasor/zodchi/releases/download/v$version/$file"
$market='zodchi-local'
$plugin="zodchi@$market"
$InstallRoot=[IO.Path]::GetFullPath($InstallRoot)
$dest=Join-Path $InstallRoot $version
function Invoke-PluginCommand {
 $out=& $Client plugin @args
 if($LASTEXITCODE -ne 0){throw "$Client plugin $args failed"}
 $out
}
function Get-InstalledPlugin {
 if($Client -eq 'codex'){
  $list=(Invoke-PluginCommand list --marketplace $market --json | Out-String | ConvertFrom-Json).installed
  return $list | Where-Object pluginId -eq $plugin
 }
 (Invoke-PluginCommand list --json | Out-String | ConvertFrom-Json) | Where-Object id -eq $plugin
}
if($Client -ne 'cli'){
 Get-Command $Client -ErrorAction Stop | Out-Null
 $major=& node -p 'parseInt(process.versions.node)'
 if($LASTEXITCODE -or [int]$major -lt 24){throw 'Node.js 24 or newer required for the plugin'}
 $catalog=Invoke-PluginCommand marketplace list --json | Out-String | ConvertFrom-Json
 if($Client -eq 'codex'){$catalog=$catalog.marketplaces}
 $entry=$catalog | Where-Object name -eq $market
 if($entry){
  $source=if($Client -eq 'codex'){$entry.root}else{$entry.path}
  if(!$source -or $source -ne $dest){throw "Existing $market points elsewhere: $source. No changes made."}
 }
}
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
if(!(Test-Path -LiteralPath $current)){
 $temp=Join-Path $InstallRoot "initial-$([guid]::NewGuid()).tmp"
 [IO.File]::WriteAllText($temp,(@{version=$version}|ConvertTo-Json -Compress))
 [IO.File]::Move($temp,$current)
}
$active=(Get-Content -LiteralPath $current -Raw | ConvertFrom-Json).version
if($active -ne $version){throw "Different active version $active. Use the existing updater."}
if($Client -ne 'cli'){
 if(!$entry){Invoke-PluginCommand marketplace add $dest}
 if(!(Get-InstalledPlugin)){
  if($Client -eq 'codex'){Invoke-PluginCommand add $plugin}
  else{Invoke-PluginCommand install $plugin}
 }
 $installed=Get-InstalledPlugin
 if(!$installed.enabled -or $installed.version -ne $version){throw "Check $plugin version and enabled state in $Client"}
 Write-Output "$Client $plugin $version enabled. Open a new session and ask for zodchi-brief."
}
foreach($name in 'update.ps1','zodchi.ps1'){
 $checker=Join-Path $InstallRoot $name
 $sourceFile=Join-Path $dest "scripts\$name"
 if(!(Test-Path -LiteralPath $checker)){[IO.File]::Copy($sourceFile,$checker)}
 if((Get-FileHash -LiteralPath $checker).Hash -ne (Get-FileHash -LiteralPath $sourceFile).Hash){throw "Different script at $checker"}
}
if(!$NoAutoUpdate){
 try{& "$dest\scripts\schedule.ps1" -InstallRoot $InstallRoot}
 catch{Write-Warning "Installed, but scheduling failed: $($_.Exception.Message)"}
}

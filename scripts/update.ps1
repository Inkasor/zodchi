param([string]$InstallRoot=(Join-Path $env:LOCALAPPDATA 'Zodchi'))
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$lock=$null; $stage=$null; $tmp=$null
$syncMin=[version]'1.0.15'
$activated=$false; $retrying=$false
function Test-Exe([string]$Exe,[string]$Line,[string]$Expected){
 $info=New-Object Diagnostics.ProcessStartInfo
 $info.FileName=$Exe
 $info.Arguments=$Line
 $info.UseShellExecute=$false
 $info.CreateNoWindow=$true
 $info.RedirectStandardOutput=$true
 $info.RedirectStandardError=$true
 $p=[Diagnostics.Process]::Start($info)
 try{
  $out=$p.StandardOutput.ReadToEndAsync()
  $err=$p.StandardError.ReadToEndAsync()
  if(!$p.WaitForExit(30000)){$p.Kill(); throw "Timeout: $Exe"}
  if(!$out.Wait(5000) -or !$err.Wait(5000)){throw "Output timeout: $Exe"}
  $text=($out.Result.Trim() -split '\r?\n') -join ','
  if($p.ExitCode -ne 0 -or $text -cne $Expected){throw "Check failed: $Exe $Line"}
 }finally{$p.Dispose()}
}
function Assert-Version([string]$V){
 $parsed=$null
 if($V -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+\z' -or ![version]::TryParse($V,[ref]$parsed)){throw 'Invalid version'}
}
function Assert-NoReparse([string]$Root,[string]$Path){
 $base=[IO.Path]::GetFullPath($Root).TrimEnd('\')+'\'
 $part=[IO.Path]::GetFullPath($Path)
 if(!$part.StartsWith($base,[StringComparison]::OrdinalIgnoreCase)){throw 'Unsafe release path'}
 while($part.Length -gt $base.Length){
  if((Get-Item -LiteralPath $part -Force).Attributes -band [IO.FileAttributes]::ReparsePoint){throw 'Reparse point in release path'}
  $part=[IO.Path]::GetDirectoryName($part)
 }
}
function Get-SkillRegistration{
 $path=Join-Path $InstallRoot 'skill-clients.json'
 if(!(Test-Path -LiteralPath $path)){return $false}
 $item=Get-Item -LiteralPath $path -Force
 if($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)){throw 'Invalid skill registration'}
 return $true
}
function Invoke-SkillSync([string]$V){
 Assert-Version $V
 $sync=Join-Path $InstallRoot "$V\scripts\sync-skills.ps1"
 if(!(Test-Path -LiteralPath $sync -PathType Leaf)){
  if([version]$V -ge $syncMin){throw 'Missing sync-skills script'}
  return
 }
 Assert-NoReparse $InstallRoot $sync
 $global:LASTEXITCODE=0
 & $sync -InstallRoot $InstallRoot
 if($LASTEXITCODE -ne 0){throw 'Skill sync returned a nonzero exit code'}
}
try{
 $InstallRoot=$ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallRoot)
 $lock=[IO.File]::Open((Join-Path $InstallRoot 'update.lock'),'OpenOrCreate','ReadWrite','None')
 $currentPath=Join-Path $InstallRoot 'current.json'
 $current=[string](Get-Content -LiteralPath $currentPath -Raw | ConvertFrom-Json).version
 if($current -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+\z'){throw 'Invalid current version'}
 [Net.ServicePointManager]::SecurityProtocol=[Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
 $api='https://api.github.com/repos/Inkasor/zodchi/releases/latest'
 $release=Invoke-RestMethod -Method Get -Uri $api -Headers @{'User-Agent'='zodchi-updater'} -TimeoutSec 30
 if($release.draft -ne $false -or $release.prerelease -ne $false){return}
 $tag=[string]$release.tag_name
 if($tag -cnotmatch '\Av(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\z'){return}
 $version=$tag.Substring(1)
 if([version]$version -lt [version]$current){return}
 if([version]$version -eq [version]$current){
  # Same version: retry the skill refresh without downloading anything.
  $retrying=$true
  if(Get-SkillRegistration){Invoke-SkillSync $current}
  return
 }
 $name="zodchi-$version-windows-x64.zip"
 $assets=@{}
 foreach($wanted in $name,"$name.sha256"){
  $found=@($release.assets | Where-Object {$_.name -ceq $wanted})
  $url="https://github.com/Inkasor/zodchi/releases/download/$tag/$wanted"
  if($found.Count -ne 1 -or $found[0].browser_download_url -cne $url){throw "Invalid asset: $wanted"}
  $assets[$wanted]=$found[0]
 }
 if(!$assets[$name].digest -or $assets[$name].digest -cnotmatch '\Asha256:[0-9a-f]{64}\z'){throw 'Missing GitHub digest'}
 $stage=Join-Path $InstallRoot ('u-'+[guid]::NewGuid().ToString('N'))
 [IO.Directory]::CreateDirectory($stage) | Out-Null
 $zipPath=Join-Path $stage $name
 foreach($wanted in "$name.sha256",$name){
  Invoke-WebRequest -UseBasicParsing -Uri $assets[$wanted].browser_download_url -OutFile (Join-Path $stage $wanted) -TimeoutSec 300
 }
 $hash=(Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
 if($assets[$name].digest -cne "sha256:$hash"){throw 'GitHub digest mismatch'}
 $pattern='\A'+[regex]::Escape("$hash  $name")+'(\r?\n)?\z'
 if([IO.File]::ReadAllText("$zipPath.sha256") -cnotmatch $pattern){throw 'Sidecar mismatch'}
 Add-Type -AssemblyName System.IO.Compression.FileSystem
 $unpacked=Join-Path $stage 'x'
 $zip=[IO.Compression.ZipFile]::OpenRead($zipPath)
 try{
  foreach($entry in $zip.Entries){
   $full=[IO.Path]::GetFullPath([IO.Path]::Combine($unpacked,$entry.FullName))
   if($entry.FullName.Contains(':') -or !$full.StartsWith("$unpacked\",[StringComparison]::OrdinalIgnoreCase)){throw 'Unsafe ZIP entry'}
  }
 }finally{$zip.Dispose()}
 [IO.Compression.ZipFile]::ExtractToDirectory($zipPath,$unpacked)
 if(!(Test-Path -LiteralPath "$unpacked\plugins\zodchi\skills\zodchi-brief\scripts\brief.mjs" -PathType Leaf)){throw 'Missing brief script'}
 if(!(Test-Path -LiteralPath "$unpacked\plugins\zodchi\skills\zodchi-brief\SKILL.md" -PathType Leaf)){throw 'Missing brief skill'}
 Assert-Version $version
 if([version]$version -ge $syncMin){
  $packed=Join-Path $unpacked 'scripts\sync-skills.ps1'
  if(!(Test-Path -LiteralPath $packed -PathType Leaf)){throw 'Missing sync-skills script'}
  Assert-NoReparse $unpacked $packed
 }
 Test-Exe "$unpacked\bin\zodchi.exe" 'version' "zodchi $version"
 Test-Exe "$unpacked\bin\zodchi-gateway.exe" '--version' "zodchi-gateway $version"
 Test-Exe "$unpacked\bin\zodchi.exe" "asset-lod `"$unpacked\examples\lod-ok.txt`"" 'castle ok,tower ok'
 $dest=Join-Path $InstallRoot $version
 if(Test-Path -LiteralPath $dest){
  # Reuse an existing folder only if it is identical; never overwrite it.
  $files=@(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Force)
  if(@(Get-ChildItem -LiteralPath $dest -Recurse -File -Force).Count -ne $files.Count){throw "Different installation at $dest"}
  foreach($file in $files){
   $other=Join-Path $dest $file.FullName.Substring($unpacked.Length+1)
   if((Get-FileHash -LiteralPath $other).Hash -cne (Get-FileHash -LiteralPath $file.FullName).Hash){throw "Different installation at $dest"}
  }
 }else{[IO.Directory]::Move($unpacked,$dest)}
 if([version]$version -ge $syncMin){Assert-NoReparse $InstallRoot (Join-Path $dest 'scripts\sync-skills.ps1')}
 $id=[guid]::NewGuid().ToString('N')
 $tmp=Join-Path $InstallRoot "current-$id.tmp"
 [IO.File]::WriteAllText($tmp,(@{version=$version} | ConvertTo-Json -Compress),(New-Object Text.UTF8Encoding $false))
 [IO.File]::Replace($tmp,$currentPath,(Join-Path $InstallRoot "current-$id.bak"))
 $activated=$true
 if(Get-SkillRegistration){Invoke-SkillSync $version}
}catch{
 if($activated -or $retrying){
  $state=if($activated){"Update activated: CLI switched to $version"}else{"CLI already at $version"}
  $message="$state, but skill sync failed. Skills were not refreshed. The next normal update retries the same version."
  [Console]::Error.WriteLine($message)
  throw $message
 }
 [Console]::Error.WriteLine("Update failed: $($_.Exception.Message)")
 throw
}finally{
 if($tmp -and (Test-Path -LiteralPath $tmp)){Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue}
 if($stage -and (Test-Path -LiteralPath $stage)){
  $item=Get-Item -LiteralPath $stage -Force
  if($item.Parent.FullName -eq $InstallRoot -and $item.Name -cmatch '^u-[0-9a-f]{32}$' -and !($item.Attributes -band [IO.FileAttributes]::ReparsePoint)){
   Remove-Item -LiteralPath $item.FullName -Recurse -Force -ErrorAction SilentlyContinue
  }
 }
 if($lock){$lock.Dispose()}
}

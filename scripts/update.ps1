param([string]$InstallRoot=(Join-Path $env:LOCALAPPDATA 'Zodchi'))
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$lock=$null; $stage=$null; $tmp=$null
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
 if([version]$version -le [version]$current){return}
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
 $id=[guid]::NewGuid().ToString('N')
 $tmp=Join-Path $InstallRoot "current-$id.tmp"
 [IO.File]::WriteAllText($tmp,(@{version=$version} | ConvertTo-Json -Compress),(New-Object Text.UTF8Encoding $false))
 [IO.File]::Replace($tmp,$currentPath,(Join-Path $InstallRoot "current-$id.bak"))
}catch{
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

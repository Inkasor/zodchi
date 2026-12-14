param([Parameter(Mandatory)][string]$Archive)
$ErrorActionPreference='Stop'
$zipSource=(Resolve-Path -LiteralPath $Archive).ProviderPath
$zipName=[IO.Path]::GetFileName($zipSource)
if($zipName -cnotmatch '\Azodchi-([0-9]+\.[0-9]+\.[0-9]+)-windows-x64\.zip\z'){throw "Unexpected archive name: $zipName"}
$new=$Matches[1]; $old='0.0.2'
$sideSource="$zipSource.sha256"
$digest='sha256:'+(Get-FileHash -LiteralPath $zipSource -Algorithm SHA256).Hash.ToLowerInvariant()
$updater=Join-Path $PSScriptRoot 'update.ps1'
$root=[IO.Path]::GetFullPath((Join-Path $PWD.Path ('.agent-tmp/packaging/test-update-'+[guid]::NewGuid().ToString('N').Substring(0,12))))
New-Item -ItemType Directory -Path $root | Out-Null
$currentFile=Join-Path $root 'current.json'
Set-Content -LiteralPath $currentFile -Value "{`"version`":`"$old`"}" -Encoding ascii
$mock=@{}
function Invoke-RestMethod{
 param($Method,$Uri,$Headers,$TimeoutSec)
 if($Uri -cne 'https://api.github.com/repos/Inkasor/zodchi/releases/latest'){throw "Unexpected API URL: $Uri"}
 $mock.Api++
 $names=@($zipName); if(!$mock.NoSidecar){$names+="$zipName.sha256"}
 $list=foreach($n in $names){[pscustomobject]@{name=$n;browser_download_url="https://github.com/Inkasor/zodchi/releases/download/$($mock.Tag)/$n";digest=$mock.Digest}}
 [pscustomobject]@{draft=$false;prerelease=$mock.Pre;tag_name=$mock.Tag;assets=@($list)}
}
function Invoke-WebRequest{
 param([switch]$UseBasicParsing,$Uri,$OutFile,$TimeoutSec)
 $base="https://github.com/Inkasor/zodchi/releases/download/$($mock.Tag)/"
 $mock.Downloads++
 if($Uri -ceq "$base$zipName"){Copy-Item -LiteralPath $zipSource -Destination $OutFile}
 elseif($Uri -cne "$base$zipName.sha256"){throw "Unexpected download URL: $Uri"}
 elseif($mock.BadSidecar){Set-Content -LiteralPath $OutFile -Value (('0'*64)+"  $zipName") -Encoding ascii}
 else{Copy-Item -LiteralPath $sideSource -Destination $OutFile}
}
function Test-Case([string]$Case,[bool]$Fails,[string]$Expect,[int]$Downloads,[hashtable]$Change=@{},[string]$Message=''){
 $mock.Clear(); $mock.Tag="v$new"; $mock.Digest=$digest; $mock.Pre=$false; $mock.Api=0; $mock.Downloads=0
 foreach($key in $Change.Keys){$mock[$key]=$Change[$key]}
 $threw=$false; $err=''
 try{& $updater -InstallRoot $root}catch{$threw=$true; $err=$_.Exception.Message; Write-Host "$Case error: $($_.Exception.Message)"}
 $got=(Get-Content -LiteralPath $currentFile -Raw | ConvertFrom-Json).version
 if($threw -ne $Fails -or $got -cne $Expect -or $mock.Api -ne 1 -or $mock.Downloads -ne $Downloads){throw "FAIL $Case (threw=$threw version=$got api=$($mock.Api) downloads=$($mock.Downloads))"}
 if(Get-ChildItem -LiteralPath $root -Directory -Filter 'u-*'){throw "FAIL $Case (stage left)"}
 if($got -ceq $old -and (Test-Path -LiteralPath (Join-Path $root $new))){throw "FAIL $Case (unexpected install)"}
 if($Message -and !$err.Contains($Message)){throw "FAIL $Case (message=$err)"}
 Write-Host "PASS $Case"
}
Test-Case 'invalid tag' $false $old 0 @{Tag='v9.9.9-rc'}
Test-Case 'prerelease' $false $old 0 @{Pre=$true}
Test-Case 'downgrade' $false $old 0 @{Tag='v0.0.1'}
Test-Case 'bad digest' $true $old 2 @{Digest='sha256:'+('0'*64)}
Test-Case 'bad sidecar' $true $old 2 @{BadSidecar=$true}
Test-Case 'missing sidecar' $true $old 0 @{NoSidecar=$true}
Test-Case 'success' $false $new 2
if(!(Test-Path -LiteralPath (Join-Path $root "$new/bin/zodchi.exe") -PathType Leaf)){throw 'FAIL success (binary missing)'}
Test-Case 'repeat' $false $new 0
$registry=Join-Path $root 'skill-clients.json'
$hook=Join-Path $root "$new/scripts/sync-skills.ps1"
$marker=Join-Path $root 'sync-hook-marker.txt'
$utf8=New-Object Text.UTF8Encoding $false
if(!(Test-Path -LiteralPath $hook -PathType Leaf)){throw 'FAIL skill sync (packaged sync-skills.ps1 missing)'}
# The packaged script rejects this registry before it looks for node or any client.
[IO.File]::WriteAllText($registry,'{"version":1,"clients":["not-a-client"]}',$utf8)
Test-Case 'malformed registry' $true $new 0 @{} "CLI already at $new, but skill sync failed"
if(!(Test-Path -LiteralPath (Join-Path $root "$new/bin/zodchi.exe") -PathType Leaf)){throw 'FAIL malformed registry (binary missing)'}
# Replace only the fixture hook with a marker writer, so no client is ever run.
$savedBytes=[IO.File]::ReadAllBytes($hook)
$savedHash=(Get-FileHash -LiteralPath $hook -Algorithm SHA256).Hash
$sha=[Security.Cryptography.SHA256]::Create()
try{$bytesHash=[BitConverter]::ToString($sha.ComputeHash($savedBytes)).Replace('-','')}finally{$sha.Dispose()}
if($bytesHash -cne $savedHash){throw 'FAIL same-version hook (saved bytes mismatch)'}
if(Test-Path -LiteralPath $marker){Remove-Item -LiteralPath $marker -Force}
try{
 $hookText='param([string]$InstallRoot)'+"`n"+'[IO.File]::WriteAllText((Join-Path $InstallRoot ''sync-hook-marker.txt''),"invoked $InstallRoot",(New-Object Text.UTF8Encoding $false))'+"`n"
 [IO.File]::WriteAllText($hook,$hookText,$utf8)
 [IO.File]::WriteAllText($registry,'{"version":1,"clients":["codex"]}',$utf8)
 Test-Case 'same-version hook' $false $new 0
 if(!(Test-Path -LiteralPath $marker -PathType Leaf)){throw 'FAIL same-version hook (marker missing)'}
 if([IO.File]::ReadAllText($marker) -cne "invoked $root"){throw 'FAIL same-version hook (unexpected install root)'}
}finally{
 [IO.File]::WriteAllBytes($hook,$savedBytes)
 if((Get-FileHash -LiteralPath $hook -Algorithm SHA256).Hash -cne $savedHash){throw 'FAIL same-version hook (restore mismatch)'}
 foreach($path in $marker,$registry){if(Test-Path -LiteralPath $path){Remove-Item -LiteralPath $path -Force}}
}
Write-Host "All update tests passed: $root"

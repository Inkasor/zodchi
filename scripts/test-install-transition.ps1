param([Parameter(Mandatory)][string]$Archive)
$ErrorActionPreference='Stop'
# Offline test of install.ps1: fresh install, transition from 1.0.14 and two refusals.
# The stable scripts in the fixtures come from the passed archive (plan 'same').
# Fixtures are kept: the test deletes nothing.
$zipSource=(Resolve-Path -LiteralPath $Archive).ProviderPath
$zipName=[IO.Path]::GetFileName($zipSource)
if($zipName -cnotmatch '\Azodchi-([0-9]+\.[0-9]+\.[0-9]+)-windows-x64\.zip\z'){throw "Unexpected archive name: $zipName"}
$new=$Matches[1]
# Without the sidecar the installer cannot verify the archive.
if(!(Test-Path -LiteralPath "$zipSource.sha256" -PathType Leaf)){throw "Missing sidecar: $zipSource.sha256"}
$installer=Join-Path $PSScriptRoot 'install.ps1'
$utf8=New-Object Text.UTF8Encoding $false
Add-Type -AssemblyName System.IO.Compression.FileSystem

function New-RootPath([string]$Case){
 $leaf='.agent-tmp/packaging/install-'+$Case+'-'+[guid]::NewGuid().ToString('N').Substring(0,12)
 [IO.Path]::GetFullPath((Join-Path $PWD.ProviderPath $leaf))
}
function Save-ArchiveScript([string]$Name,[string]$Path){
 $zip=[IO.Compression.ZipFile]::OpenRead($zipSource)
 try{
  $entries=@($zip.Entries | Where-Object {$_.FullName.Replace('\','/') -ceq "scripts/$Name"})
  if($entries.Count -ne 1){throw "Missing scripts/$Name in archive"}
  [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0],$Path)
 }finally{$zip.Dispose()}
}
function Get-Sha([string]$Path){(Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash}
function Set-Pointer([string]$Root,[string]$Version){
 [IO.File]::WriteAllText((Join-Path $Root 'current.json'),('{"version":"'+$Version+'"}'),$utf8)
}
function Get-Pointer([string]$Root){
 [string](Get-Content -LiteralPath (Join-Path $Root 'current.json') -Raw | ConvertFrom-Json).version
}
function Get-Count([string]$Root,[string]$Filter){@(Get-ChildItem -LiteralPath $Root -Filter $Filter).Count}
function Assert-That([bool]$Ok,[string]$Case,[string]$What){
 if(!$Ok){throw "FAIL $Case ($What)"}
}
# Client cli without auto update: no external clients, no scheduled tasks, no network.
function Invoke-Install([string]$Root){
 $threw=$false; $err=''; $out=@()
 try{$out=@(& $installer -Client cli -Archive $zipSource -InstallRoot $Root -NoAutoUpdate)}
 catch{$threw=$true; $err=$_.Exception.Message}
 [pscustomobject]@{Threw=$threw;Error=$err;Output=$out}
}

# Fresh install: the installer creates the root itself.
$fresh=New-RootPath 'fresh'
$r=Invoke-Install $fresh
Assert-That (!$r.Threw) 'fresh' $r.Error
Assert-That ((Get-Pointer $fresh) -ceq $new) 'fresh' 'active version'
Assert-That (Test-Path -LiteralPath (Join-Path $fresh "$new/bin/zodchi.exe") -PathType Leaf) 'fresh' 'binary missing'
foreach($name in 'update.ps1','zodchi.ps1'){
 $expected=Join-Path $fresh "expected-$name"
 Save-ArchiveScript $name $expected
 Assert-That ((Get-Sha (Join-Path $fresh $name)) -ceq (Get-Sha $expected)) 'fresh' "$name differs from archive"
}
Assert-That (!(Test-Path -LiteralPath (Join-Path $fresh 'skill-clients.json'))) 'fresh' 'skill registry created'
Write-Host 'PASS fresh'

# Transition: same root, pointer and folder of an active 1.0.14, then run the installer again.
Set-Pointer $fresh '1.0.14'
New-Item -ItemType Directory -Path (Join-Path $fresh '1.0.14') | Out-Null
New-Item -ItemType Directory -Path (Join-Path $fresh 'presets') | Out-Null
$marker=Join-Path $fresh 'presets/user-marker.json'
[IO.File]::WriteAllText($marker,'{"preset":"user-marker"}',$utf8)
$zodchiHash=Get-Sha (Join-Path $fresh 'zodchi.ps1')
$updateHash=Get-Sha (Join-Path $fresh 'update.ps1')
$markerHash=Get-Sha $marker
$r=Invoke-Install $fresh
Assert-That (!$r.Threw) 'transition' $r.Error
$switched=@($r.Output | Where-Object {"$_".StartsWith("Switched active version from 1.0.14 to $new,")})
Assert-That ($switched.Count -eq 1) 'transition' 'switch message'
Assert-That ((Get-Pointer $fresh) -ceq $new) 'transition' 'active version'
$backups=@(Get-ChildItem -LiteralPath $fresh -Filter 'current-*.bak')
Assert-That ($backups.Count -eq 1) 'transition' 'pointer backup count'
$saved=[string](Get-Content -LiteralPath $backups[0].FullName -Raw | ConvertFrom-Json).version
Assert-That ($saved -ceq '1.0.14') 'transition' 'pointer backup version'
Assert-That ((Get-Count $fresh 'current-*.tmp') -eq 0) 'transition' 'temporary pointer left'
Assert-That (Test-Path -LiteralPath (Join-Path $fresh '1.0.14') -PathType Container) 'transition' 'old folder missing'
Assert-That ((Get-Sha (Join-Path $fresh 'zodchi.ps1')) -ceq $zodchiHash) 'transition' 'zodchi.ps1 changed'
Assert-That ((Get-Sha (Join-Path $fresh 'update.ps1')) -ceq $updateHash) 'transition' 'update.ps1 changed'
Assert-That ((Get-Count $fresh 'update.ps1.*.bak') -eq 0) 'transition' 'unexpected script backup'
Assert-That (Test-Path -LiteralPath $marker -PathType Leaf) 'transition' 'user marker missing'
Assert-That ((Get-Sha $marker) -ceq $markerHash) 'transition' 'user marker changed'
Assert-That (!(Test-Path -LiteralPath (Join-Path $fresh 'skill-clients.json'))) 'transition' 'skill registry created'
Write-Host 'PASS transition'

# Custom update.ps1 on an old root: refusal before unpacking, nothing changes.
$custom=New-RootPath 'custom'
New-Item -ItemType Directory -Path (Join-Path $custom '1.0.14') | Out-Null
Set-Pointer $custom '1.0.14'
Save-ArchiveScript 'zodchi.ps1' (Join-Path $custom 'zodchi.ps1')
[IO.File]::WriteAllText((Join-Path $custom 'update.ps1'),"# custom updater`n",$utf8)
$pointerHash=Get-Sha (Join-Path $custom 'current.json')
$updateHash=Get-Sha (Join-Path $custom 'update.ps1')
$r=Invoke-Install $custom
Assert-That ($r.Threw -and $r.Error.Contains('Different script at')) 'custom update' "threw=$($r.Threw) message=$($r.Error)"
Assert-That ((Get-Sha (Join-Path $custom 'current.json')) -ceq $pointerHash) 'custom update' 'pointer changed'
Assert-That ((Get-Sha (Join-Path $custom 'update.ps1')) -ceq $updateHash) 'custom update' 'update.ps1 changed'
Assert-That (!(Test-Path -LiteralPath (Join-Path $custom $new))) 'custom update' 'unexpected install'
Assert-That ((Get-Count $custom 'current-*.bak') -eq 0) 'custom update' 'unexpected pointer backup'
Assert-That ((Get-Count $custom 'update.ps1.*.bak') -eq 0) 'custom update' 'unexpected script backup'
Assert-That (!(Test-Path -LiteralPath (Join-Path $custom 'skill-clients.json'))) 'custom update' 'skill registry created'
Write-Host 'PASS custom update'

# Downgrade: a newer active version stays; the unpacked new folder is allowed.
$down=New-RootPath 'downgrade'
New-Item -ItemType Directory -Path $down | Out-Null
Set-Pointer $down '9.9.9'
foreach($name in 'update.ps1','zodchi.ps1'){Save-ArchiveScript $name (Join-Path $down $name)}
$hashes=@{}
foreach($name in 'current.json','update.ps1','zodchi.ps1'){$hashes[$name]=Get-Sha (Join-Path $down $name)}
$r=Invoke-Install $down
Assert-That ($r.Threw -and $r.Error.Contains('Different active version 9.9.9')) 'downgrade' "threw=$($r.Threw) message=$($r.Error)"
Assert-That ((Get-Pointer $down) -ceq '9.9.9') 'downgrade' 'active version'
foreach($name in 'current.json','update.ps1','zodchi.ps1'){
 Assert-That ((Get-Sha (Join-Path $down $name)) -ceq $hashes[$name]) 'downgrade' "$name changed"
}
Assert-That ((Get-Count $down 'current-*.bak') -eq 0) 'downgrade' 'unexpected pointer backup'
Assert-That (!(Test-Path -LiteralPath (Join-Path $down 'skill-clients.json'))) 'downgrade' 'skill registry created'
Write-Host 'PASS downgrade'

Write-Host "All install transition tests passed"

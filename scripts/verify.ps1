$ErrorActionPreference='Stop'
Set-Location (Split-Path $PSScriptRoot)
function Invoke-Checked([string]$Program,[string[]]$Arguments) {
 & $Program @Arguments
 if($LASTEXITCODE -ne 0){throw "$Program failed with $LASTEXITCODE"}
}
Invoke-Checked node @('scripts/check.mjs')
Invoke-Checked node @('scripts/gate.mjs','--policy')
foreach ($project in 'engine','gateway','cases/acceptance') {
 $manifest="$project/Cargo.toml"
 Invoke-Checked cargo @('fetch','--manifest-path',$manifest,'--locked')
 Invoke-Checked cargo @('fmt','--manifest-path',$manifest,'--all','--','--check')
 $target=if($project -eq 'engine'){'target'}else{"$project/target"}
 Invoke-Checked cargo @('clippy','--manifest-path',$manifest,'--target-dir',$target,'--locked','--offline','--all-targets','--','-D','warnings')
}
Invoke-Checked cargo @('build','--manifest-path','engine/Cargo.toml','--target-dir','target','--locked','--offline','--bins')
Invoke-Checked target/debug/z3-cases.exe @('cases','target/debug/zodchi.exe','--process')
Invoke-Checked cargo @('build','--manifest-path','engine/Cargo.toml','--target-dir','target','--locked','--offline','--release','--bin','zodchi')
Invoke-Checked cargo @('build','--manifest-path','gateway/Cargo.toml','--locked','--offline','--bins','--example','offline-worker')
Invoke-Checked cargo @('test','--manifest-path','gateway/Cargo.toml','--locked','--offline','--tests')
Invoke-Checked cargo @('build','--manifest-path','gateway/Cargo.toml','--locked','--offline','--release','--bin','zodchi-gateway')
$policy=Get-Content config/frames.json -Raw|ConvertFrom-Json -AsHashtable
if((Get-Item target/release/zodchi.exe).Length -gt $policy.frames.release_exe_bytes){throw 'Release size limit'}
$acceptance=@('run','--manifest-path','cases/acceptance/Cargo.toml','--locked','--offline','--quiet','--')
$names='ZODCHI_E2E_ENGINE','ZODCHI_E2E_GATEWAY','ZODCHI_E2E_ARCHIVE','ZODCHI_E2E_PACKAGE','ZODCHI_E2E_PREFIX','ZODCHI_E2E_TRIAL'
$saved=@{}
try {
 foreach($key in $names){
  $saved[$key]=[Environment]::GetEnvironmentVariable($key)
  Remove-Item -LiteralPath "Env:$key" -ErrorAction SilentlyContinue
 }
 $env:ZODCHI_E2E_ENGINE=(Resolve-Path -LiteralPath target/release/zodchi.exe).Path
 $env:ZODCHI_E2E_GATEWAY=(Resolve-Path -LiteralPath gateway/target/release/zodchi-gateway.exe).Path
 Invoke-Checked cargo ($acceptance+'--source')
 & "$PSScriptRoot/package.ps1"
 $version=(Get-Content plugins/zodchi/plugin.json -Raw|ConvertFrom-Json).version
 $env:ZODCHI_E2E_ARCHIVE=(Resolve-Path -LiteralPath "dist/zodchi-$version-windows-x64.zip").Path
 Invoke-Checked cargo ($acceptance+'--package')
} finally {
 foreach($key in $saved.Keys){
  if($null -eq $saved[$key]){Remove-Item -LiteralPath "Env:$key" -ErrorAction SilentlyContinue}
  else{[Environment]::SetEnvironmentVariable($key,$saved[$key])}
 }
}

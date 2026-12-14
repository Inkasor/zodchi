$ErrorActionPreference='Stop'
Set-Location (Split-Path $PSScriptRoot)
function Invoke-Checked([string]$Program,[string[]]$Arguments) {
 & $Program @Arguments
 if($LASTEXITCODE -ne 0){throw "$Program failed with $LASTEXITCODE"}
}
Invoke-Checked node @('scripts/check.mjs')
Invoke-Checked node @('--test','scripts/test-youtube.mjs')
Invoke-Checked node @('--test','scripts/test-marketing.mjs','scripts/test-marketing-flow.mjs','scripts/test-marketing-review.mjs','scripts/test-marketing-message.mjs','scripts/test-content-asset.mjs','scripts/test-content-encode.mjs')
Invoke-Checked node @('--test','scripts/test-work.mjs','scripts/test-work-policy.mjs','scripts/test-work-plan.mjs','scripts/test-personal.mjs','scripts/test-project-scope.mjs','scripts/test-project-history.mjs','scripts/test-unicode-profile.mjs')
Invoke-Checked node @('scripts/test-project.mjs')
Invoke-Checked node @('--test','scripts/test-guide.mjs','scripts/test-skills.mjs')
Invoke-Checked node @('scripts/test-staged.mjs')
Invoke-Checked pwsh @('-NoProfile','-File','scripts/test-project-wrapper.ps1')
Invoke-Checked node @('scripts/test-tools.mjs')
Invoke-Checked node @('scripts/test-onboard.mjs')
Invoke-Checked node @('scripts/test-recommend.mjs')
Invoke-Checked node @('scripts/test-game.mjs')
Invoke-Checked node @('scripts/test-deps.mjs')
Invoke-Checked node @('scripts/gate.mjs','--self-test')
Invoke-Checked cargo @('fmt','--manifest-path','engine/Cargo.toml','--all','--','--check')
Invoke-Checked cargo @('clippy','--manifest-path','engine/Cargo.toml','--target-dir','target','--offline','--locked','--bins','--lib','--','-D','warnings')
Invoke-Checked cargo @('test','--manifest-path','engine/Cargo.toml','--target-dir','target','--locked','--offline','--lib')
Invoke-Checked cargo @('build','--manifest-path','engine/Cargo.toml','--target-dir','target','--locked','--offline','--bins')
Invoke-Checked target/debug/z3-cases.exe @('cases','target/debug/zodchi.exe')
Invoke-Checked cargo @('build','--manifest-path','engine/Cargo.toml','--target-dir','target','--locked','--offline','--release','--bin','zodchi')
Invoke-Checked cargo @('build','--locked','--manifest-path','gateway/Cargo.toml','--release')
Invoke-Checked cargo @('test','--locked','--manifest-path','gateway/Cargo.toml')
Invoke-Checked cargo @('fmt','--manifest-path','gateway/Cargo.toml','--all','--','--check')
Invoke-Checked cargo @('clippy','--manifest-path','gateway/Cargo.toml','--locked','--all-targets','--','-D','warnings')
Invoke-Checked target/release/zodchi.exe @('capabilities','workflows')
Invoke-Checked gateway/target/release/zodchi-gateway.exe @('--version')
$policy=Get-Content config/frames.json -Raw|ConvertFrom-Json -AsHashtable
$actual=node scripts/gate.mjs --freeze|ConvertFrom-Json -AsHashtable
if($LASTEXITCODE -or $actual.Count -ne $policy.frozen.Count){throw 'Case count changed'}
foreach($file in $actual.Keys){if($actual[$file] -ne $policy.frozen[$file]){throw "Changed case $file"}}
if((Get-Item target/release/zodchi.exe).Length -gt $policy.frames.release_exe_bytes){throw 'Release size limit'}
Invoke-Checked node @('scripts/verify-output.mjs')
& "$PSScriptRoot/package.ps1"
$version=(Get-Content plugins/zodchi/plugin.json -Raw|ConvertFrom-Json).version
$archive="dist/zodchi-$version-windows-x64.zip"
$testRoot=Join-Path $PWD ".agent-tmp/packaging/install test $([guid]::NewGuid())"
1..2 | ForEach-Object { & "$PSScriptRoot/install.ps1" -Client cli -NoAutoUpdate -Archive $archive -InstallRoot $testRoot }

Invoke-Checked pwsh @('-NoProfile','-File',"$testRoot/zodchi.ps1",'marketing','build',"$testRoot/$version/docs/presentation.json","$testRoot/preview")
foreach($file in 'index.html','notes.md','youtube.json'){if(!(Test-Path -LiteralPath "$testRoot/preview/$file")){throw "Missing presentation file $file"}}
& "$PSScriptRoot/test-install-transition.ps1" -Archive $archive
& "$PSScriptRoot/test-update.ps1" -Archive $archive
& "$PSScriptRoot/test-schedule.ps1" -Archive $archive

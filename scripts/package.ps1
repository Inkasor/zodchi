$ErrorActionPreference='Stop'
Set-Location (Split-Path $PSScriptRoot)
$version=(Get-Content plugins/zodchi/plugin.json -Raw|ConvertFrom-Json).version
if($version -notmatch '^\d+\.\d+\.\d+$'){throw 'Invalid version'}
$base="zodchi-$version-windows-x64"
$dir=Join-Path (Get-Location).Path ".agent-tmp/packaging/package-$([guid]::NewGuid())"
$dist='dist'
$gateway='gateway/target/release/zodchi-gateway.exe'
$zip=Join-Path (Get-Location).Path "$dist/$base.zip"
New-Item -ItemType Directory -Force -Path "$dir/bin","$dir/roles","$dir/docs",$dist|Out-Null
& {
 Copy-Item -LiteralPath target/release/zodchi.exe -Destination "$dir/bin"
 Copy-Item -LiteralPath $gateway -Destination "$dir/bin/zodchi-gateway.exe"
 Copy-Item -LiteralPath LICENSE,README.md,CONTRIBUTING.md -Destination $dir
 Copy-Item -LiteralPath docs/marketing.md,docs/onboard.md,docs/presentation.json,docs/lod.md,docs/for-agents.md,docs/verify.md,docs/release.md,docs/try.md,docs/install.md,docs/layout.md,docs/privacy.md -Destination "$dir/docs"
 New-Item -ItemType Directory -Path "$dir/scripts"|Out-Null
 Copy-Item -LiteralPath scripts/install.ps1,scripts/schedule.ps1,scripts/sync-skills.ps1,scripts/update.ps1,scripts/zodchi.ps1,scripts/project-defaults.json -Destination "$dir/scripts"
 $modules=@(Get-ChildItem -LiteralPath scripts -File -Filter *.mjs|Where-Object{$_.Name -cmatch '^(content|content-asset|content-motion|content-encode|marketing|marketing-[a-z]+|youtube-(auth|upload)|tools|cycle|tool-.+|project-.+)\.mjs$' -and $_.Name -notmatch '[.-](test|spec)\.mjs$'})
 Copy-Item -LiteralPath $modules.FullName -Destination "$dir/scripts"
 New-Item -ItemType Directory -Path "$dir/examples"|Out-Null
 Copy-Item -LiteralPath docs/lod/lod-ok.txt,docs/lod/lod-error.txt -Destination "$dir/examples"
 Copy-Item -LiteralPath roles/text.json,roles/text.md,roles/decisions.json -Destination "$dir/roles"
 foreach($f in git ls-files -- plugins/zodchi .agents/plugins/marketplace.json .claude-plugin/marketplace.json){
  $dest=Join-Path $dir $f
  New-Item -ItemType Directory -Force (Split-Path $dest)|Out-Null
  Copy-Item -LiteralPath $f -Destination $dest -Force
 }
 if(!(Test-Path "$dir/plugins/zodchi/skills/zodchi-brief/SKILL.md")){throw 'Missing skill'}
 # Same standalone entry in the trial ZIP and the plugin caches of both clients.
 $trial="zodchi-$version-onboard.zip"
 $stage="$dir-onboard"
 $embedded="$dir/plugins/zodchi/skills/zodchi-brief/scripts/onboard"
 New-Item -ItemType Directory -Path "$stage/scripts",$embedded -Force | Out-Null
 foreach($id in 'onboard','anchor','catalog','doctor','drafts','entry','first','intro','kit','options','recommend','slots'){
  Copy-Item -LiteralPath "scripts/tool-$id.mjs" -Destination "$stage/scripts"
 }
 Copy-Item -LiteralPath scripts/project-profile.mjs -Destination "$stage/scripts"
 Copy-Item -LiteralPath LICENSE -Destination $stage
 Copy-Item -LiteralPath docs/onboard.md -Destination "$stage/README.md"
 Copy-Item -LiteralPath docs/onboard.md -Destination "$dir/docs"
 Get-ChildItem "$stage/scripts" -File | Copy-Item -Destination $embedded
 $files=[ordered]@{}
 foreach($name in 'text.json','text.md','decisions.json'){
  $files[$name]=(Get-FileHash -Algorithm SHA256 -LiteralPath "$dir/roles/$name").Hash.ToLowerInvariant()
 }
 @{version=$version;cli='bin/zodchi-gateway.exe';files=$files}|ConvertTo-Json|Set-Content "$dir/release.json" -Encoding utf8NoBOM
 if((& "$dir/bin/zodchi.exe" version) -ne "zodchi $version" -or (& "$dir/bin/zodchi-gateway.exe" --version) -ne "zodchi-gateway $version"){throw 'Version mismatch'}
 Add-Type -AssemblyName System.IO.Compression.FileSystem
 $trialZip=Join-Path (Get-Location).Path "$dist/$trial"
 [IO.Compression.ZipFile]::CreateFromDirectory($stage,"$stage.zip")
 [IO.Compression.ZipFile]::ExtractToDirectory("$stage.zip","$stage-check")
 foreach($source in "$stage-check/scripts",$embedded){
  $result=node "$source/tool-onboard.mjs" config/project-tools.json
  if($LASTEXITCODE){throw "Onboarding probe failed at $source"}
  $data=($result -join "`n")|ConvertFrom-Json
  if($data.status -ne 'selected' -or !$data.task.title -or !$data.kit.tools){throw 'Incomplete onboarding result'}
 }
 [IO.File]::Move("$stage.zip",$trialZip,$true)
 $trialHash=(Get-FileHash -LiteralPath $trialZip -Algorithm SHA256).Hash.ToLowerInvariant()
 "$trialHash  $trial"|Set-Content "$trialZip.sha256" -Encoding ascii
 $tmp="$dir.zip"
 [IO.Compression.ZipFile]::CreateFromDirectory($dir,$tmp)
 $extract="$dir-check"
 [IO.Compression.ZipFile]::ExtractToDirectory($tmp,$extract)
 foreach($item in 'README.md','docs/for-agents.md','CONTRIBUTING.md','docs/try.md','docs/install.md','scripts/install.ps1'){
  if(!(Test-Path -LiteralPath "$extract/$item" -PathType Leaf)){throw "Missing $item"}
 }
 foreach($name in 'content.mjs','content-asset.mjs','content-motion.mjs','content-encode.mjs','marketing.mjs','marketing-plan.mjs','marketing-render.mjs','marketing-brief.mjs','marketing-claims.mjs','marketing-art.mjs','marketing-story.mjs','marketing-presenter.mjs','marketing-languages.mjs','marketing-publish.mjs','marketing-metrics.mjs','marketing-assemble.mjs','marketing-flow.mjs','marketing-review.mjs','zodchi.ps1','tools.mjs','tool-catalog.mjs','tool-doctor.mjs','tool-install.mjs','tool-slots.mjs','project-profile.mjs','cycle.mjs'){
  if(!(Test-Path -LiteralPath "$extract/scripts/$name" -PathType Leaf)){throw "Missing scripts/$name"}
 }
 foreach($module in Get-ChildItem -LiteralPath "$extract/scripts" -File -Filter *.mjs){
  foreach($hit in [regex]::Matches((Get-Content -LiteralPath $module.FullName -Raw),'(?:\bfrom|\bimport)\s*\(?\s*[''"](\.{1,2}/[^''"]+)[''"]')){
   $target=$hit.Groups[1].Value
   if(!(Test-Path -LiteralPath (Join-Path $module.DirectoryName $target) -PathType Leaf)){throw "Missing import $target in $($module.Name)"}
  }
 }
 node "$extract/scripts/project-demo.mjs"
 if($LASTEXITCODE){throw 'Extracted project demo failed'}
 foreach($example in 'lod-ok','lod-error'){
  $rows=& "$extract/bin/zodchi.exe" asset-lod "$extract/examples/$example.txt"
  $expected=if($example -eq 'lod-ok'){0}else{1}
  $tower=if($expected){'tower fail'}else{'tower ok'}
  if($LASTEXITCODE -ne $expected -or ($rows -join ',') -ne "castle ok,$tower"){throw "Unexpected $example result"}
 }
 if(!(Test-Path "$extract/.agents/plugins/marketplace.json") -or !(Test-Path "$extract/.claude-plugin/marketplace.json")){throw 'Missing marketplace'}
 if(@(Get-ChildItem -LiteralPath $extract,"$stage-check" -Recurse -Force -File -Filter project-preset.json).Count){throw 'Personal project-preset.json in package'}
 foreach($name in 'project-work.mjs','project-history.mjs','project-defaults.json','sync-skills.ps1','project-skills.mjs','project-skill-client.mjs','project-guide.mjs'){
  if(!(Test-Path -LiteralPath "$extract/scripts/$name" -PathType Leaf)){throw "Missing scripts/$name"}
 }
 node scripts/verify-preset.mjs "$extract/scripts/cycle.mjs"
 if($LASTEXITCODE){throw 'Extracted project preset failed'}
 node scripts/verify-output.mjs "$extract/bin"
 if($LASTEXITCODE){throw 'Extracted CLI failed'}
 if((& "$extract/bin/zodchi-gateway.exe" --version) -ne "zodchi-gateway $version"){throw 'Extracted gateway failed'}
 $release=Get-Content -LiteralPath "$extract/release.json" -Raw|ConvertFrom-Json -AsHashtable
 if($release.version -cne $version -or $release.cli -cne 'bin/zodchi-gateway.exe' -or $release.files.Count -ne 3){throw 'Invalid release.json'}
 foreach($name in 'text.json','text.md','decisions.json'){
  if((Get-FileHash -Algorithm SHA256 -LiteralPath "$extract/roles/$name").Hash.ToLowerInvariant() -cne $release.files[$name]){throw "Role digest mismatch $name"}
 }
 [IO.File]::Move($tmp,$zip,$true)
 $hash=(Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
 "$hash  $base.zip"|Set-Content "$zip.sha256" -Encoding ascii
 Write-Output "$hash  $zip"
}

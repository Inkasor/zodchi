<#
.SYNOPSIS
Build and select the checked-out commit for local use.
.PARAMETER Full
Release installs must use -Full.
#>
param([switch]$RegisterClients, [switch]$Retest, [switch]$Full)

$ErrorActionPreference = 'Stop'
$source = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
Push-Location -LiteralPath $source
try {
  $changes = git status --porcelain
  if ($LASTEXITCODE -ne 0 -or $changes) { throw 'Commit the DEV revision before building it.' }
  $commit = git rev-parse HEAD
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  $packages = Join-Path $source '.agent-tmp/dev-builds'
  $output = Join-Path $packages $commit
  $marker = Join-Path $packages ($commit + '.tests-passed')
  $forceChecks = $Full -or $Retest
  $hasMarker = Test-Path -LiteralPath $marker -PathType Leaf
  if ($hasMarker -and -not $forceChecks) {
    Write-Host 'Checks skipped: this commit already has a test marker.'
  } else {
    if ($hasMarker) { Remove-Item -LiteralPath $marker -Force }
    $base = $null
    if (-not $forceChecks -and (Test-Path -LiteralPath $packages)) {
      $markers = @(Get-ChildItem -LiteralPath $packages -Filter '*.tests-passed' -File | ForEach-Object { $_.BaseName })
      $history = @(git rev-list --date-order HEAD)
      if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
      $base = $history | Where-Object { $markers -contains $_ } | Select-Object -First 1
    }
    if ($base) {
      $selection = & node scripts/ci-select.mjs affected $base | ConvertFrom-Json
      if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    } else {
      $selection = [pscustomobject]@{ base = $null; whole = $true; reason = 'full run'; packages = @(); node = $true }
    }
    $commands = @()
    if ($selection.node) {
      $commands += 'node scripts/check.mjs'
      & node scripts/check.mjs
      if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    $packageArgs = @()
    if ($selection.whole) { $packageArgs += '--workspace' }
    else { foreach ($name in $selection.packages) { $packageArgs += @('-p', $name) } }
    if ($selection.whole -or $selection.packages.Count -gt 0) {
      $previousNativePolicy = $PSNativeCommandUseErrorActionPreference
      $previousErrorActionPreference = $ErrorActionPreference
      try {
        $PSNativeCommandUseErrorActionPreference = $false
        $ErrorActionPreference = 'Continue'
        & cargo nextest --version 2>$null | Out-Null
        $nextestExitCode = $LASTEXITCODE
        if ($nextestExitCode -eq 0) {
          $runHelp = & cargo nextest run --help 2>$null
          $supportsNoTests = $LASTEXITCODE -eq 0 -and ($runHelp -match '^\s*--no-tests(?:[=\s]|$)')
        }
      } finally {
        $PSNativeCommandUseErrorActionPreference = $previousNativePolicy
        $ErrorActionPreference = $previousErrorActionPreference
      }
      if ($nextestExitCode -eq 0) {
        $testArgs = @('nextest', 'run', '--locked', '--manifest-path', 'rust/Cargo.toml', '--no-fail-fast')
        if ($supportsNoTests) { $testArgs += '--no-tests=pass' }
        $testArgs += $packageArgs
        $docArgs = @('test', '--doc', '--locked', '--manifest-path', 'rust/Cargo.toml') + $packageArgs
        foreach ($cargoArgs in @($testArgs, $docArgs)) {
          $commands += 'cargo ' + ($cargoArgs -join ' ')
          & cargo @cargoArgs
          if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        }
      } else {
        $cargoArgs = @('test', '--locked', '--manifest-path', 'rust/Cargo.toml') + $packageArgs
        $commands += 'cargo ' + ($cargoArgs -join ' ')
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
      }
    }
    $null = New-Item -ItemType Directory -Path $packages -Force
    $passed = @{ commit = $commit; timeUtc = [DateTime]::UtcNow.ToString('o'); selection = $selection; commands = $commands }
    [System.IO.File]::WriteAllText($marker, ($passed | ConvertTo-Json -Depth 10))
  }

  $null = New-Item -ItemType Directory -Path $packages -Force
  $staging = Join-Path $packages ('.prepare-' + [Guid]::NewGuid().ToString('N'))
  if (-not (Test-Path -LiteralPath $output)) {
    $null = New-Item -ItemType Directory -Path $staging
    $bundle = & (Join-Path $PSScriptRoot 'install.ps1') -Out (Join-Path $staging 'bundle') -Archive -Profile alpha | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $record = Get-Content -Raw -LiteralPath (Join-Path $bundle.root 'marketplace/plugins/zodchi/zodchi-build.json') | ConvertFrom-Json
    if ($record.sourceCommit -cne $commit) { throw 'The checkout changed while building.' }
    $archiveName = Split-Path -Leaf $bundle.archive
    [System.IO.File]::WriteAllText((Join-Path $staging 'archive-name.txt'), $archiveName)
    $stagePath = (Resolve-Path -LiteralPath $staging).Path
    $packagesPrefix = (Resolve-Path -LiteralPath $packages).Path + [System.IO.Path]::DirectorySeparatorChar
    if (-not $stagePath.StartsWith($packagesPrefix, [StringComparison]::OrdinalIgnoreCase) -or
        -not $output.StartsWith($packagesPrefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Unexpected DEV build location.' }
    [System.IO.Directory]::Move($stagePath, $output)
  }
  $archiveName = (Get-Content -Raw -LiteralPath (Join-Path $output 'archive-name.txt')).Trim()
  if ($archiveName -notmatch '^zodchi-win32-[a-z0-9_-]+\.bundle\.json\.gz$') { throw 'Unexpected DEV archive name.' }
  $archive = Join-Path $output $archiveName
  $digest = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
  $bootstrap = Join-Path $output 'bundle/bin/zodchi.exe'
  $selected = & $bootstrap release dev --archive $archive --sha256 $digest | ConvertFrom-Json
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  if ($RegisterClients) {
    $null = & $selected.cli release register --clients 'codex,claude'
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  }
  $selected | ConvertTo-Json
} finally {
  Pop-Location
}

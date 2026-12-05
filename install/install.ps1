# Build a portable Zodchi distribution from this checkout.
param(
  [Parameter(Mandatory = $true)]
  [string]$Out,
  [switch]$Archive,
  [string]$Profile = 'release'
)
$ErrorActionPreference = 'Stop'
$source = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
& cargo build --profile $Profile --locked --manifest-path (Join-Path $source 'rust/Cargo.toml')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$profileDir = switch ($Profile) {
  'dev' { 'debug' }
  'test' { 'debug' }
  'bench' { 'release' }
  default { $Profile }
}
$releaseArgs = @('release', 'build', '--source', $source, '--out', $Out)
if ($Archive) { $releaseArgs += '--archive' }
& (Join-Path $source ("rust/target/$profileDir/zodchi.exe")) @releaseArgs
if ($LASTEXITCODE -eq 0) {
  [Console]::Error.WriteLine('other agents: zodchi release skill --print | --into <dir>')
}
exit $LASTEXITCODE

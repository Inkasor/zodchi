$ErrorActionPreference = 'Stop'
$version = (Get-Content -LiteralPath (Join-Path $PSScriptRoot 'current.json') -Raw | ConvertFrom-Json).version
if ($version -isnot [string] -or $version -notmatch '\A(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\z') {
    throw 'Invalid version in current.json'
}
$command = if ($args.Count) { [string]$args[0] } else { '' }
$module = switch -CaseSensitive ($command) {
    'doctor' { 'tools.mjs' }
    'install-tool' { 'tools.mjs' }
    'recommend' { 'tools.mjs' }
    'onboard' { 'tools.mjs' }
    'marketing' { 'marketing.mjs' }
    'project' { 'cycle.mjs' }
}
$parts = if ($module) { $version, 'scripts', $module } else { $version, 'bin', 'zodchi.exe' }
$exe = $PSScriptRoot
foreach ($part in $parts) {
    $exe = Join-Path $exe $part
    $item = Get-Item -LiteralPath $exe -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point rejected: $exe" }
}
if ($item.PSIsContainer) { throw "Executable not found: $exe" }
$defaults = @{}
if ($command -ceq 'project' -and $args.Count -gt 1 -and [string]$args[1] -cin 'run', 'staged', 'work') {
    $targets = @{
        Z3_GATEWAY = $version, 'bin', 'zodchi-gateway.exe'
        ZODCHI_ROLES = $version, 'roles'
    }
    foreach ($name in $targets.Keys) {
        if ($null -ne [Environment]::GetEnvironmentVariable($name)) { continue }
        $path = $PSScriptRoot
        foreach ($part in $targets[$name]) {
            $path = Join-Path $path $part
            $target = Get-Item -LiteralPath $path -Force
            if ($target.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point rejected: $path" }
        }
        $isRoles = $name -ceq 'ZODCHI_ROLES'
        if ($target.PSIsContainer -ne $isRoles) { throw "Unexpected item type: $path" }
        if ($isRoles) {
            foreach ($child in Get-ChildItem -LiteralPath $path -Force) {
                if ($child.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point rejected: $($child.FullName)" }
            }
        }
        $defaults[$name] = $path
    }
}
$ErrorActionPreference = 'Continue'
$PSNativeCommandUseErrorActionPreference = $false
if (-not $module) {
    & $exe @args
    exit $LASTEXITCODE
}
$node = Get-Command -Name node.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
$nodeVersion = if ($node) { [string](& $node.Source --version) } else { '' }
if ($nodeVersion -notmatch '\Av([0-9]+)\.' -or [int]$Matches[1] -lt 24) {
    [Console]::Error.WriteLine('Node.js 24 or newer is required for this command.')
    [Console]::Error.WriteLine('To install it, run')
    [Console]::Error.WriteLine('  winget install --id OpenJS.NodeJS.LTS --exact --source winget')
    [Console]::Error.WriteLine('To upgrade an existing winget installation, run')
    [Console]::Error.WriteLine('  winget upgrade --id OpenJS.NodeJS.LTS --exact --source winget')
    [Console]::Error.WriteLine('Then open a new terminal and repeat the command.')
    exit 1
}
$verb = if ($command -ceq 'install-tool') { 'install' } else { $command }
$rest = @($args | Select-Object -Skip 1)
try {
    foreach ($name in $defaults.Keys) { [Environment]::SetEnvironmentVariable($name, $defaults[$name]) }
    & $node.Source $exe $verb @rest
} finally {
    foreach ($name in $defaults.Keys) { Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue }
}
exit $LASTEXITCODE

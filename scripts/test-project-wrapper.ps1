$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$source = Join-Path $PSScriptRoot 'zodchi.ps1'
if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Не найден wrapper: $source" }

$fixtureName = "zodchi-wrapper-test-$([guid]::NewGuid().ToString('N'))"
$root = Join-Path ([IO.Path]::GetTempPath()) $fixtureName
$created = $false

function Invoke-Wrapper {
    param(
        [string[]]$Arguments,
        [hashtable]$Overrides = @{}
    )
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = Join-Path $PSHOME 'pwsh.exe'
    $info.WorkingDirectory = $root
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($item in @('-NoProfile', '-NonInteractive', '-File', (Join-Path $root 'zodchi.ps1')) + $Arguments) {
        $info.ArgumentList.Add($item)
    }
    # Меняется только окружение дочернего процесса.
    foreach ($name in 'Z3_GATEWAY', 'ZODCHI_ROLES', 'NODE_OPTIONS') { [void]$info.Environment.Remove($name) }
    foreach ($name in $Overrides.Keys) { $info.Environment[$name] = $Overrides[$name] }

    $process = [Diagnostics.Process]::Start($info)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(60000)) {
            $process.Kill($true)
            $process.WaitForExit()
            throw "Превышено время ожидания: $($Arguments -join ' ')"
        }
        $output = $stdout.GetAwaiter().GetResult()
        $errors = $stderr.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) {
            throw "Wrapper завершился с кодом $($process.ExitCode): $errors $output"
        }
        return $output | ConvertFrom-Json
    } finally {
        $process.Dispose()
    }
}

function Assert-Defaults {
    param(
        [string]$Case,
        $Actual,
        $Gateway,
        $Roles
    )
    $names = @($Actual.PSObject.Properties.Name) -join ','
    if ($names -cne 'Z3_GATEWAY,ZODCHI_ROLES') { throw "${Case}: неожиданные поля JSON: $names" }
    $expected = @{ Z3_GATEWAY = $Gateway; ZODCHI_ROLES = $Roles }
    foreach ($name in $expected.Keys) {
        if ($Actual.$name -ne $expected[$name]) {
            throw "${Case}: $name = '$($Actual.$name)', ожидалось '$($expected[$name])'"
        }
    }
    Write-Output "ok  $Case"
}

try {
    New-Item -ItemType Directory -Path $root | Out-Null
    $created = $true
    $root = [IO.Path]::GetFullPath($root)

    $version = '1.2.3'
    $release = Join-Path $root $version
    $bin = Join-Path $release 'bin'
    $roles = Join-Path $release 'roles'
    $scripts = Join-Path $release 'scripts'
    $overrideBin = Join-Path $root 'override' 'bin'
    $overrideRoles = Join-Path $root 'override' 'roles'
    New-Item -ItemType Directory -Path $bin, $roles, $scripts, $overrideBin, $overrideRoles | Out-Null

    Copy-Item -LiteralPath $source -Destination (Join-Path $root 'zodchi.ps1')
    @{ version = $version } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'current.json') -Encoding utf8NoBOM

    $gateway = Join-Path $bin 'zodchi-gateway.exe'
    $overrideGateway = Join-Path $overrideBin 'zodchi-gateway.exe'
    foreach ($file in $gateway, $overrideGateway, (Join-Path $roles 'text.json'), (Join-Path $overrideRoles 'text.json')) {
        Set-Content -LiteralPath $file -Value '{}' -Encoding utf8NoBOM
    }

    $stub = @'
const selected = {
  Z3_GATEWAY: process.env.Z3_GATEWAY ?? null,
  ZODCHI_ROLES: process.env.ZODCHI_ROLES ?? null,
};
const ascii = (c) => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0');
console.log(JSON.stringify(selected).replace(/[\u007f-\uffff]/g, ascii));
'@
    Set-Content -LiteralPath (Join-Path $scripts 'cycle.mjs') -Value $stub -Encoding utf8NoBOM

    $both = @{ Z3_GATEWAY = $overrideGateway; ZODCHI_ROLES = $overrideRoles }

    Assert-Defaults 'project run: значения по умолчанию' (Invoke-Wrapper 'project', 'run') $gateway $roles
    Assert-Defaults 'project check: без значений по умолчанию' (Invoke-Wrapper 'project', 'check') $null $null
    Assert-Defaults 'project run: переопределены обе переменные' (Invoke-Wrapper 'project', 'run' $both) $overrideGateway $overrideRoles
    Assert-Defaults 'project run: переопределён только Z3_GATEWAY' (Invoke-Wrapper 'project', 'run' @{ Z3_GATEWAY = $overrideGateway }) $overrideGateway $roles
    Assert-Defaults 'project run: переопределён только ZODCHI_ROLES' (Invoke-Wrapper 'project', 'run' @{ ZODCHI_ROLES = $overrideRoles }) $gateway $overrideRoles
    Assert-Defaults 'project check: окружение передано без изменений' (Invoke-Wrapper 'project', 'check' $both) $overrideGateway $overrideRoles
    Assert-Defaults 'project work: defaults' (Invoke-Wrapper 'project', 'work') $gateway $roles
    Assert-Defaults 'project work: overrides kept' (Invoke-Wrapper 'project', 'work' $both) $overrideGateway $overrideRoles
    Assert-Defaults 'project preset: no defaults' (Invoke-Wrapper 'project', 'preset') $null $null
    Assert-Defaults 'project history: no defaults' (Invoke-Wrapper 'project', 'history') $null $null
} finally {
    if ($created -and (Split-Path $root -Leaf) -ceq $fixtureName -and (Test-Path -LiteralPath $root)) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}

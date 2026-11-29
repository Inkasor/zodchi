param(
    [Parameter(Mandatory)][string] $Harness,
    [Parameter(Mandatory)][string] $Bin,
    [Parameter(Mandatory)][string] $Trace,
    [Parameter(Mandatory)][string] $Scratch,
    [Parameter(Mandatory)][string] $Scenario
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    $env:RUNNER_OS -ne 'Windows') {
    throw 'This test account is only created on a disposable GitHub-hosted Windows runner.'
}

$tempPrefix = (Resolve-Path -LiteralPath $env:RUNNER_TEMP).Path.TrimEnd('\') + '\'
foreach ($path in @($Bin, $Trace, $Scratch)) {
    if (-not (Resolve-Path -LiteralPath $path).Path.StartsWith($tempPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'The scenario directories must be inside the runner temporary directory.'
    }
}

function Grant-FixtureAccess($path, $sid, $rights) {
    $acl = Get-Acl -LiteralPath $path
    $rule = [Security.AccessControl.FileSystemAccessRule]::new($sid, $rights,
        'ContainerInherit,ObjectInherit', 'None', 'Allow')
    $acl.AddAccessRule($rule)
    Set-Acl -LiteralPath $path -AclObject $acl
}

# The product refuses elevated callers. Run the real fixture and let the parent
# validate its normal command and assertion receipt with the other scenarios.
$name = 'zdci' + [Guid]::NewGuid().ToString('N').Substring(0, 12)
$password = ConvertTo-SecureString ('Aa1!' + [Convert]::ToHexString(
    [Security.Cryptography.RandomNumberGenerator]::GetBytes(32))) -AsPlainText -Force
$account = New-LocalUser -Name $name -Password $password -Description 'Temporary Zodchi CI test user'
try {
    $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
    if ($account.SID.Value -notin (Get-LocalGroupMember -SID $users).SID.Value) {
        Add-LocalGroupMember -SID $users -Member $account
    }
    $temp = Join-Path (Split-Path -Parent $Scratch) 'user-temp'
    $null = New-Item -ItemType Directory -Path $temp
    foreach ($path in @($temp, $Trace, $Scratch)) {
        Grant-FixtureAccess $path $account.SID 'Modify'
    }
    $runner = Join-Path $Bin 'zodchi-e2e.exe'
    if (-not (Test-Path -LiteralPath $runner)) { Copy-Item -LiteralPath $Harness -Destination $runner }
    Grant-FixtureAccess $Bin $account.SID 'ReadAndExecute'

    $start = [Diagnostics.ProcessStartInfo]::new($runner)
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.WindowStyle = 'Hidden'
    $start.Domain = $env:COMPUTERNAME
    $start.UserName = $name
    $start.Password = $password
    $start.LoadUserProfile = $true
    $start.WorkingDirectory = $env:GITHUB_WORKSPACE
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.Environment.Clear()
    foreach ($key in @('SystemRoot','SystemDrive','WINDIR','ComSpec','OS','PATH','PATHEXT',
                         'ProgramFiles','ProgramFiles(x86)','ProgramData','PROCESSOR_ARCHITECTURE',
                         'NUMBER_OF_PROCESSORS','RUNNER_TRACKING_ID')) {
        $value = [Environment]::GetEnvironmentVariable($key)
        if ($value) { $start.Environment[$key] = $value }
    }
    $start.Environment['TEMP'] = $temp
    $start.Environment['TMP'] = $temp
    $start.Environment['ZODCHI_E2E_ROOT'] = $env:GITHUB_WORKSPACE
    $start.Environment['ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS'] = '1'
    foreach ($arg in @('--bin-dir',$Bin,'--out',$Trace,'--scratch-root',$Scratch,$Scenario)) {
        $start.ArgumentList.Add($arg)
    }
    $process = [Diagnostics.Process]::Start($start)
    try {
        $output = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        $process.WaitForExit()
        [Console]::Out.Write($output.GetAwaiter().GetResult())
        [Console]::Error.Write($errors.GetAwaiter().GetResult())
        $code = $process.ExitCode
    } finally {
        $process.Dispose()
    }
} finally {
    Remove-LocalUser -SID $account.SID
    $password.Dispose()
}
exit $code

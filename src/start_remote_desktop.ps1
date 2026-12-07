param(
    [Parameter(Mandatory)][string]$CodexHome,
    [Parameter(Mandatory)][string]$RemoteHostConfig,
    [Parameter(Mandatory)][string]$RemoteAdapter,
    [Parameter(Mandatory)][ValidateRange(1024,65535)][int]$RemotePort
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1')
$packages = @(Get-AppxPackage -Name OpenAI.Codex | Where-Object PackageFamilyName -eq 'OpenAI.Codex_2p2nqsd0c76g0')
if ($packages.Count -ne 1) { throw 'Expected one official ChatGPT package.' }
$desktop = Join-Path $packages[0].InstallLocation 'app\ChatGPT.exe'
$runtime = Join-Path $packages[0].InstallLocation 'app\resources\codex.exe'
foreach ($binary in @($desktop, $runtime)) {
    if ((Get-AuthenticodeSignature -LiteralPath $binary).Status -ne 'Valid') {
        throw 'The ChatGPT and Codex executable signatures must validate.'
    }
}
if (-not (Test-Path -LiteralPath $RemoteAdapter -PathType Leaf)) { throw 'The Remote adapter is missing.' }
$hostDocument = @{schemaVersion=1; realCodexBinary=$runtime; port=$RemotePort; codexHome=$CodexHome}
$pending = $RemoteHostConfig + '.' + [Guid]::NewGuid().ToString('N')
try {
    [IO.File]::WriteAllText($pending, ($hostDocument | ConvertTo-Json -Compress), [Text.UTF8Encoding]::new($false))
    if ([IO.File]::Exists($RemoteHostConfig)) {
        [IO.File]::Replace($pending, $RemoteHostConfig, [NullString]::Value)
    } else {
        [IO.File]::Move($pending, $RemoteHostConfig)
    }
} finally {
    if ([IO.File]::Exists($pending)) { [IO.File]::Delete($pending) }
}
$start = [Diagnostics.ProcessStartInfo]::new($desktop)
$start.UseShellExecute = $false
$start.WorkingDirectory = $env:WINDIR
if ($env:CODEX_ELECTRON_USER_DATA_PATH) {
    $start.Arguments = '--user-data-dir="' + [IO.Path]::GetFullPath($env:CODEX_ELECTRON_USER_DATA_PATH).TrimEnd('\') + '"'
} else {
    $userTemp = [Environment]::GetEnvironmentVariable('TEMP', 'User')
    if (-not $userTemp) { $userTemp = Join-Path $env:LOCALAPPDATA 'Temp' }
    $userTemp = [Environment]::ExpandEnvironmentVariables($userTemp)
    if (Test-Path -LiteralPath $userTemp -PathType Container) {
        $start.EnvironmentVariables['TEMP'] = $userTemp
        $start.EnvironmentVariables['TMP'] = $userTemp
    }
}
$start.EnvironmentVariables['CODEX_HOME'] = $CodexHome
$start.EnvironmentVariables['CODEX_CLI_PATH'] = $RemoteAdapter
$start.EnvironmentVariables['CODEX_TPP_LOCAL_EXECUTOR_CLI_PATH'] = $runtime
$start.EnvironmentVariables['CHATGPT_REMOTE_DESKTOP_HOST_CONFIG'] = $RemoteHostConfig
$instance = [Diagnostics.Process]::Start($start)
if (-not $instance) { throw 'ChatGPT failed to launch.' }
$instance.Dispose()

param(
    [Parameter(Mandatory=$true)] [string]$Profiles,
    [string]$Profile,
    [Parameter(ValueFromRemainingArguments=$true)] [string[]]$CodexArgs
)
$ErrorActionPreference = 'Stop'
$profilesRoot = [IO.Path]::GetFullPath($Profiles)
$selection = Join-Path $profilesRoot 'active-profile'
$requestedProfile = [bool]$Profile
if (-not $requestedProfile) {
    $Profile = [IO.File]::ReadAllText($selection).Trim()
}
if ($Profile -cnotmatch '^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$') {
    throw 'Use a profile name with letters, digits, dots, underscores or hyphens.'
}
$terminalDirectory = Join-Path (Join-Path $profilesRoot 'profiles') $Profile
$terminalSessions = Join-Path $terminalDirectory 'sessions'
$sharedSessions = Join-Path $profilesRoot 'sessions'
if ($requestedProfile) {
    $null = [IO.Directory]::CreateDirectory($terminalDirectory)
    if (-not (Test-Path -LiteralPath $terminalSessions)) {
        $null = [IO.Directory]::CreateDirectory($sharedSessions)
        $null = New-Item -ItemType Junction -Path $terminalSessions -Target $sharedSessions
    }
}
if (-not (Test-Path -LiteralPath $terminalDirectory -PathType Container)) {
    throw 'The selected terminal profile directory is missing.'
}
$codexCommand = Get-Command codex -CommandType Application,ExternalScript | Select-Object -First 1
$previousCodexDirectory = $env:CODEX_HOME
try {
    $env:CODEX_HOME = $terminalDirectory
    & $codexCommand.Source @CodexArgs
    $codexExitCode = $LASTEXITCODE
} finally {
    $env:CODEX_HOME = $previousCodexDirectory
}
if ($requestedProfile -and $codexExitCode -eq 0 -and
    (Test-Path -LiteralPath (Join-Path $terminalDirectory 'auth.json') -PathType Leaf) -and
    -not (Test-Path -LiteralPath $selection)) {
    $pointer = $null
    try {
        $pointer = [IO.File]::Open($selection, [IO.FileMode]::CreateNew)
        $bytes = [Text.Encoding]::UTF8.GetBytes($Profile + [Environment]::NewLine)
        $pointer.Write($bytes, 0, $bytes.Length)
    } catch [IO.IOException] {
        if ($pointer -or -not (Test-Path -LiteralPath $selection)) { throw }
    } finally {
        if ($pointer) { $pointer.Dispose() }
    }
}
exit $codexExitCode

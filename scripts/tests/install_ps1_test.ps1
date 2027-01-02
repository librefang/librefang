# Run with pwsh -NoProfile -File scripts/tests/install_ps1_test.ps1.
# Only source the installer. No downloads, real daemon or user PATH changes.
$ErrorActionPreference = 'Stop'
$env:LIBREFANG_INSTALLER_SOURCE_ONLY = '1'
if (-not $env:USERPROFILE) { $env:USERPROFILE = $HOME }
. (Join-Path $PSScriptRoot '../../web/public/install.ps1')

function Assert-InstallerResult($Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

# Simulate a native command, including its exit code and localized text.
function Invoke-FixtureDaemon {
    switch ($args[0]) {
        'start' {
            $global:LASTEXITCODE = 1
            return $startMessage
        }
        'status' {
            if ($args[1] -ne '--json') { throw 'Expected status --json' }
            $global:LASTEXITCODE = $statusCode
            return $payload
        }
        default { throw "Unexpected command $args" }
    }
}

foreach ($locale in 'en', 'zh-CN', 'es') {
    $strings = Join-Path $PSScriptRoot "../../crates/librefang-cli/locales/$locale/main.ftl"
    $startMessage = (Get-Content -LiteralPath $strings -Encoding UTF8 |
        Where-Object { $_ -match '^daemon-already-running = ' }) -replace '^daemon-already-running = ', ''
    Assert-InstallerResult $startMessage "Missing translation for $locale"
    $payload = '{"daemon":true}'
    foreach ($statusCode in 0, 2) {
        Assert-InstallerResult (Start-DaemonIfNeeded 'Invoke-FixtureDaemon') "Running daemon missed in $locale"
    }
}
$startMessage = 'Daemon already running'
foreach ($statusCode in 1, 3) {
    Assert-InstallerResult (-not (Start-DaemonIfNeeded 'Invoke-FixtureDaemon')) "Ignored status $statusCode"
}
$statusCode = 0
foreach ($payload in '{"daemon":false}', 'invalid json') {
    Assert-InstallerResult (-not (Start-DaemonIfNeeded 'Invoke-FixtureDaemon')) "Accepted invalid state $payload"
}

# A broken replacement must never overwrite the old program or a matching
# sibling (PowerShell treats [Dev] as a wildcard unless the path is literal).
$root = Join-Path ([IO.Path]::GetTempPath()) ("librefang-test-" + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($root)
try {
    $win = $env:OS -eq 'Windows_NT'
    $name = if ($win) { 'librefang.cmd' } else { 'librefang' }

    # A function mock never triggers PowerShell's native exit-code handling.
    & {
        $PSNativeCommandUseErrorActionPreference = $true
        $daemon = Join-Path $root $name
        foreach ($code in 2, 3) {
            $lines = if ($win) {
                '@echo off'
                'if "%~1"=="start" exit /b 1'
                'if not "%~1 %~2"=="status --json" exit /b 4'
                'echo {"daemon":true}'
                "exit /b $code"
            } else {
                '#!/bin/sh'
                '[ "$1" = start ] && exit 1'
                '[ "$*" = "status --json" ] || exit 4'
                'echo ''{"daemon":true}'''
                "exit $code"
            }
            [IO.File]::WriteAllText($daemon, ($lines -join "`n") + "`n")
            if (-not $win) { chmod +x $daemon }
            $running = Start-DaemonIfNeeded $daemon
            Assert-InstallerResult ($running -eq ($code -eq 2)) "Wrong result for native status $code"
            Assert-InstallerResult $PSNativeCommandUseErrorActionPreference 'Changed caller native error handling'
        }
    }

    $sourceDir = Join-Path $root 'source [test]'
    [void][IO.Directory]::CreateDirectory($sourceDir)
    $source = Join-Path $sourceDir $name
    $broken = if ($win) { '@exit /b 1' } else { "#!/bin/sh" + [char]10 + 'exit 1' }
    $working = $broken.Replace('1', '0')
    $neighbor = Join-Path $root 'Libre D'
    [void][IO.Directory]::CreateDirectory($neighbor)
    [IO.File]::WriteAllText((Join-Path $neighbor $name), 'neighbor')
    foreach ($dir in 'Libre Dev', 'Libre [Dev]') {
        $install = Join-Path $root $dir
        [void][IO.Directory]::CreateDirectory($install)
        $dest = Join-Path $install $name
        [IO.File]::WriteAllText($source, $broken)
        if (-not $win) { chmod +x $source }
        Assert-InstallerResult (-not (Install-WithRollback $source $dest)) 'Accepted a broken first install'
        Assert-InstallerResult (-not (Test-Path -LiteralPath $dest)) 'Left a broken binary behind'
        [IO.File]::WriteAllText($dest, 'previous')
        Assert-InstallerResult (-not (Install-WithRollback $source $dest)) 'Accepted a broken upgrade'
        Assert-InstallerResult ([IO.File]::ReadAllText($dest) -eq 'previous') 'Rollback lost the previous binary'
        [IO.File]::WriteAllText($source, $working)
        Assert-InstallerResult (Install-WithRollback $source $dest) 'Good upgrade failed'
        Assert-InstallerResult ([IO.File]::ReadAllText($dest) -eq $working) 'Wrong binary installed'
        Assert-InstallerResult (-not (Test-Path -LiteralPath "$dest.bak")) 'Backup not cleaned up'
    }
    Assert-InstallerResult ([IO.File]::ReadAllText((Join-Path $neighbor $name)) -eq 'neighbor') 'Modified adjacent file'
}
finally {
    [IO.Directory]::Delete($root, $true)
}
Write-Host 'PowerShell installer regression tests passed.'

param([int]$PreviousPid, [string]$Program, [string]$DataDirectory)
$ErrorActionPreference = 'Stop'
$payload = Join-Path $PSScriptRoot 'payload'
$rollback = Join-Path $PSScriptRoot 'previous'
# Keep the marker name compatible with older payloads. New builds write it
# only immediately before a schema upgrade can commit.
$started = Join-Path $PSScriptRoot 'profile-access'
$ready = Join-Path $PSScriptRoot 'ready'
$failed = Join-Path $PSScriptRoot 'failed'
$notice = Join-Path $DataDirectory 'portable-update-error.txt'
function Launch-WeRC([switch]$Handshake) {
    $tail = if ($DataDirectory.EndsWith('\')) { '\' } else { '' }
    $prior = $env:WERC_PORTABLE_UPDATE_DIR
    try {
        $env:WERC_PORTABLE_UPDATE_DIR = if ($Handshake) { $PSScriptRoot } else { $null }
        Start-Process -FilePath (Join-Path $Program 'werc-desktop.exe') -WorkingDirectory $Program -ArgumentList @('--data-directory', ('"' + $DataDirectory + $tail + '"')) -PassThru
    } finally {
        $env:WERC_PORTABLE_UPDATE_DIR = $prior
    }
}
function Save-Notice([string]$Code) {
    [IO.File]::WriteAllText($notice, $Code)
}
$parent = Split-Path -Parent $Program
$backupName = (Split-Path -Leaf $Program) + '.previous'
$backup = Join-Path $parent $backupName
try {
    $previous = Get-Process -Id $PreviousPid -ErrorAction SilentlyContinue
    if ($previous -and -not $previous.WaitForExit(30000)) { throw 'WeRC did not exit' }
    try { [IO.Directory]::Move($Program, $rollback) } catch { Save-Notice 'rollback'; $null = Launch-WeRC; throw }
    $updated = $null
    try {
        [IO.Directory]::Move($payload, $Program)
        $updated = Launch-WeRC -Handshake
        $timer = [Diagnostics.Stopwatch]::StartNew()
        while ($timer.Elapsed.TotalSeconds -lt 60) {
            if ($updated.WaitForExit(250) -or [IO.File]::Exists($failed)) { break }
            if ([IO.File]::Exists($ready)) { break }
        }
        if (-not [IO.File]::Exists($ready) -or $updated.HasExited) { throw 'Updated WeRC did not report ready' }
    } catch {
        if (-not [IO.File]::Exists($started)) {
            if ($updated -and -not $updated.HasExited) {
                $updated.Kill()
                if (-not $updated.WaitForExit(5000)) { throw 'Updated process could not be stopped' }
            }
            # Recheck after the process stops; an upgrade may have reached COMMIT.
            if (-not [IO.File]::Exists($started)) {
                if ([IO.Directory]::Exists($Program)) { [IO.Directory]::Move($Program, $payload) }
                [IO.Directory]::Move($rollback, $Program)
                Save-Notice 'rollback'
                $null = Launch-WeRC
                throw
            }
        }
        # A migration may already have committed. Keep both builds and leave the data alone.
        Save-Notice 'profile-access'
        throw
    }
    if ([IO.Directory]::Exists($backup)) {
        $backup = Join-Path $parent ($backupName + '-' + [Guid]::NewGuid().ToString('N'))
    }
    [IO.Directory]::Move($rollback, $backup)
} catch {
    [IO.File]::WriteAllText((Join-Path $PSScriptRoot 'update-error.txt'), $_.ToString())
} finally {
    if (-not [IO.Directory]::Exists($payload) -and -not [IO.Directory]::Exists($rollback) -and -not [IO.File]::Exists((Join-Path $PSScriptRoot 'update-error.txt'))) {
        foreach ($file in @($started, $ready, $failed, (Join-Path $PSScriptRoot 'apply.ps1'))) { [IO.File]::Delete($file) }
        Set-Location -LiteralPath $parent
        try { [IO.Directory]::Delete($PSScriptRoot) } catch { }
    }
}

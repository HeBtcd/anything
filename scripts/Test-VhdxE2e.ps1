[CmdletBinding()]
param(
    [int]$SizeMB = 256,
    [int]$JournalMB = 8,
    [string]$WorkDir = (Join-Path $env:TEMP "anything-vhdx-e2e"),
    [switch]$KeepArtifacts
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "Test-VhdxE2e.ps1 must run elevated."
    }
}

function Find-Binary {
    param([Parameter(Mandatory=$true)][string]$Name)
    $repo = Split-Path -Parent $PSScriptRoot
    foreach $profile in @("release", "debug") {
        $candidate = Join-Path $repo ("target\" + $profile + "\" + $Name + ".exe")
        if (Test-Path -LiteralPath $candidate) { return $candidate }
    }
    throw "Missing binary $Name; run cargo build --release --workspace first."
}

function Invoke-Checked {
    param(
        [Parameter(Mandatory=$true)][string]$File,
        [Parameter(Mandatory=$true)][string[]]$Arguments,
        [Parameter(Mandatory=$true)][string]$StdoutPath
    )
    & $File @Arguments | Out-File -LiteralPath $StdoutPath -Encoding utf8
    if ($LASTEXITCODE -ne 0) {
        throw "$File failed with exit code $LASTEXITCODE"
    }
}

function Get-VolumeGuidForMount {
    param([Parameter(Mandatory=$true)][string]$MountDir)
    $wanted = [System.IO.Path]::GetFullPath($MountDir)
    if (-not $wanted.EndsWith("\")) { $wanted += "\" }
    for ($attempt = 0; $attempt -lt 20; $attempt++) {
        foreach ($partition in @(Get-Partition -ErrorAction SilentlyContinue)) {
            $matched = $false
            foreach ($accessPath in @($partition.AccessPaths)) {
                if ([string]::IsNullOrWhiteSpace($accessPath)) { continue }
                $normalized = $accessPath
                if (-not $normalized.EndsWith("\")) { $normalized += "\" }
                if ($normalized -ieq $wanted) { $matched = $true }
            }
            if ($matched) {
                foreach ($accessPath in @($partition.AccessPaths)) {
                    if ($accessPath.StartsWith('\\?\Volume{', [System.StringComparison]::OrdinalIgnoreCase)) {
                        return $accessPath.TrimEnd('\')
                    }
                }
            }
        }
        Start-Sleep -Milliseconds 250
    }
    throw "No volume GUID access path found for $wanted"
}

Assert-Administrator

$repoRoot = Split-Path -Parent $PSScriptRoot
$anything = Find-Binary "anything"
$lab = Find-Binary "anything-lab"
$oracleDump = Find-Binary "anything-oracle-dump"
$oracleDiff = Find-Binary "anything-oracle-diff"
$work = [System.IO.Path]::GetFullPath($WorkDir)
$mountDir = Join-Path $work "mount"
$vhdx = Join-Path $work "test.vhdx"
$seedLog = Join-Path $work "seed.jsonl"
$scanJson = Join-Path $work "scan.json"
$indexSnapshot = Join-Path $work "index.jsonl"
$oracleSnapshot = Join-Path $work "oracle.jsonl"
$oracleDumpLog = Join-Path $work "oracle-dump.stdout"
$diffJson = Join-Path $work "diff.json"
$resultJson = Join-Path $work "result.json"

New-Item -ItemType Directory -Path $work -Force | Out-Null
$setupSucceeded = $false
try {
    & (Join-Path $PSScriptRoot "New-TestVhdx.ps1") -SizeMB $SizeMB -JournalMB $JournalMB -Path $vhdx -MountDir $mountDir -Force | Out-Null
    $setupSucceeded = $true
    $mountAccess = [System.IO.Path]::GetFullPath($mountDir)
    if (-not $mountAccess.EndsWith("\")) { $mountAccess += "\" }
    $volumeSpec = Get-VolumeGuidForMount -MountDir $mountAccess

    Invoke-Checked -File $lab -Arguments @("seed", $mountAccess, "--seed", "12345", "--scenario", "all", "--hardlink-count", "16", "--deep-levels", "24", "--wide-count", "256", "--frag-files", "4", "--frag-chunks", "8", "--frag-chunk-bytes", "4096") -StdoutPath $seedLog
    Invoke-Checked -File $anything -Arguments @("scan", "--vol", $volumeSpec) -StdoutPath $scanJson

    Push-Location $repoRoot
    try {
        & cargo run --quiet -p anything-core --example export_snap --release -- $volumeSpec $indexSnapshot
        if ($LASTEXITCODE -ne 0) { throw "export_snap failed with exit code $LASTEXITCODE" }
    }
    finally {
        Pop-Location
    }
    Invoke-Checked -File $oracleDump -Arguments @($mountAccess, $oracleSnapshot) -StdoutPath $oracleDumpLog
    Invoke-Checked -File $oracleDiff -Arguments @($indexSnapshot, $oracleSnapshot, "--exclude-timestamps", "--quiet-summary") -StdoutPath $diffJson

    $diff = Get-Content -LiteralPath $diffJson -Raw | ConvertFrom-Json
    $indexByPath = @{}
    foreach ($line in @(Get-Content -LiteralPath $indexSnapshot)) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $record = $line | ConvertFrom-Json
        $indexByPath[$record.path] = $record
    }
    $expected = 0
    $unexpected = @()
    foreach ($mismatch in @($diff.mismatches)) {
        $path = [string]$mismatch.path
        $isMetafile = $path.StartsWith('\$')
        $record = $indexByPath[$path]
        $isDirectorySizeSemantics = $mismatch.kind -eq "size_mismatch" -and $null -ne $record -and [bool]$record.is_dir
        $isKnownReparseGap = $mismatch.kind -eq "reparse_mismatch"
        if ($isMetafile -or $isDirectorySizeSemantics -or $isKnownReparseGap) {
            $expected++
        }
        else {
            $unexpected += $mismatch
        }
    }
    $result = [ordered]@{
        status = if ($unexpected.Count -eq 0) { "ok" } else { "failed" }
        records_in_index = $diff.records_in_a
        records_in_oracle = $diff.records_in_b
        compared = $diff.compared
        expected_classified_mismatches = $expected
        unexpected_mismatches = $unexpected.Count
        diff = $diffJson
        scan = $scanJson
    }
    ($result | ConvertTo-Json -Compress) | Set-Content -LiteralPath $resultJson -Encoding UTF8
    $result | ConvertTo-Json -Compress
    if ($unexpected.Count -ne 0) {
        throw "VHDX oracle diff produced $($unexpected.Count) unexpected mismatches; see $resultJson"
    }
}
finally {
    if ($setupSucceeded -and -not $KeepArtifacts) {
        & (Join-Path $PSScriptRoot "Remove-TestVhdx.ps1") -Path $vhdx -MountDir $mountDir | Out-Null
    }
}

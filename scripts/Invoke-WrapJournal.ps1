[CmdletBinding()]
param(
    [string]$MountDir = "C:\mnt\ntfs-lab",
    [int]$TimeoutSeconds = 300,
    [int]$OperationsPerBatch = 250,
    [switch]$KeepChurnFiles
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "Invoke-WrapJournal.ps1 must run elevated."
    }
}

function Get-NormalizedAccessPath {
    param([Parameter(Mandatory=$true)][string]$AccessPath)
    $full = [System.IO.Path]::GetFullPath($AccessPath)
    if (-not $full.EndsWith("\")) { $full += "\" }
    return $full
}

function Find-PartitionByAccessPath {
    param([Parameter(Mandatory=$true)][string]$AccessPath)
    $wanted = Get-NormalizedAccessPath $AccessPath
    foreach ($partition in @(Get-Partition -ErrorAction SilentlyContinue)) {
        foreach ($candidate in @($partition.AccessPaths)) {
            if ([string]::IsNullOrWhiteSpace($candidate)) { continue }
            $normalized = $candidate
            if (-not $normalized.EndsWith("\")) { $normalized += "\" }
            if ($normalized -ieq $wanted) {
                Write-Output $partition
                break
            }
        }
    }
}

function Get-VolumeGuidAccessPath {
    param([Parameter(Mandatory=$true)]$Partition)
    foreach ($candidate in @($Partition.AccessPaths)) {
        if ([string]::IsNullOrWhiteSpace($candidate)) { continue }
        if ($candidate.StartsWith('\\?\Volume{', [System.StringComparison]::OrdinalIgnoreCase)) {
            if ($candidate.EndsWith("\")) { return $candidate }
            return ($candidate + "\")
        }
    }
    throw "Partition DiskNumber=$($Partition.DiskNumber) PartitionNumber=$($Partition.PartitionNumber) has no volume GUID access path."
}

function Get-UsnJournalState {
    param([Parameter(Mandatory=$true)][string]$VolumePath)
    $text = & fsutil.exe usn queryjournal $VolumePath 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        throw "fsutil usn queryjournal failed for ${VolumePath}:`n$text"
    }
    $state = [ordered]@{
        Raw = $text
        JournalId = $null
        FirstUsn = $null
        NextUsn = $null
        MaximumSize = $null
        AllocationDelta = $null
    }
    if ($text -match 'Usn Journal ID\s*:\s*0x([0-9a-fA-F]+)') { $state.JournalId = [Convert]::ToUInt64($Matches[1], 16) }
    if ($text -match 'First Usn\s*:\s*0x([0-9a-fA-F]+)') { $state.FirstUsn = [Convert]::ToUInt64($Matches[1], 16) }
    if ($text -match 'Next Usn\s*:\s*0x([0-9a-fA-F]+)') { $state.NextUsn = [Convert]::ToUInt64($Matches[1], 16) }
    if ($text -match 'Maximum Size\s*:\s*0x([0-9a-fA-F]+)') { $state.MaximumSize = [Convert]::ToUInt64($Matches[1], 16) }
    if ($text -match 'Allocation Delta\s*:\s*0x([0-9a-fA-F]+)') { $state.AllocationDelta = [Convert]::ToUInt64($Matches[1], 16) }
    foreach ($name in @('JournalId', 'FirstUsn', 'NextUsn', 'MaximumSize', 'AllocationDelta')) {
        if ($null -eq $state[$name]) { throw "Could not parse $name from fsutil output:`n$text" }
    }
    return [pscustomobject]$state
}

function Invoke-ReadJournalProbe {
    param(
        [Parameter(Mandatory=$true)][string]$VolumePath,
        [Parameter(Mandatory=$true)][uint64]$StartUsn
    )
    $hex = "0x{0:x}" -f $StartUsn
    $output = & fsutil.exe usn readjournal $VolumePath "startUsn=$hex" 2>&1 | Out-String
    return [pscustomobject]@{
        StartUsn = $StartUsn
        ExitCode = $LASTEXITCODE
        OutputSample = if ($output.Length -gt 1200) { $output.Substring(0, 1200) } else { $output }
    }
}

Assert-Administrator
if ($TimeoutSeconds -lt 5) { throw "TimeoutSeconds must be at least 5." }
if ($OperationsPerBatch -lt 10) { throw "OperationsPerBatch must be at least 10." }

$volume = Get-NormalizedAccessPath $MountDir
if (-not (Test-Path -LiteralPath $volume)) {
    throw "MountDir $volume does not exist. Run New-TestVhdx.ps1 first."
}
$mountedPartition = @(Find-PartitionByAccessPath -AccessPath $volume | Select-Object -First 1)
if ($mountedPartition.Count -eq 0) {
    throw "$volume is not an active volume mountpoint. Run New-TestVhdx.ps1 first."
}
$fsutilVolume = Get-VolumeGuidAccessPath -Partition $mountedPartition[0]

$work = Join-Path $volume "wrap-journal-churn"
if (Test-Path -LiteralPath $work) {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction Stop
}
New-Item -ItemType Directory -Path $work -Force | Out-Null

$initial = Get-UsnJournalState -VolumePath $fsutilVolume

# Create one sentinel after the initial watermark so the pre-wrap readjournal
# probe is known to have data available at or after initial.FirstUsn.
$sentinel = Join-Path $work "sentinel.bin"
[System.IO.File]::WriteAllText($sentinel, "sentinel")
[System.IO.File]::Delete($sentinel)
$beforeProbe = Invoke-ReadJournalProbe -VolumePath $fsutilVolume -StartUsn $initial.FirstUsn

$started = Get-Date
$deadline = $started.AddSeconds($TimeoutSeconds)
$counter = 0
$wrapped = $false
$final = $null

while ((Get-Date) -lt $deadline) {
    for ($i = 0; $i -lt $OperationsPerBatch; $i++) {
        $counter++
        $a = Join-Path $work ("w" + ($counter % 32) + ".tmp")
        $b = Join-Path $work ("w" + ($counter % 32) + ".renamed")
        [System.IO.File]::WriteAllText($a, "wrap churn $counter")
        if ([System.IO.File]::Exists($b)) { [System.IO.File]::Delete($b) }
        [System.IO.File]::Move($a, $b)
        [System.IO.File]::AppendAllText($b, " more")
        [System.IO.File]::Delete($b)
    }
    $final = Get-UsnJournalState -VolumePath $fsutilVolume
    if ($final.FirstUsn -gt $initial.FirstUsn) {
        $wrapped = $true
        break
    }
}

$afterProbe = Invoke-ReadJournalProbe -VolumePath $fsutilVolume -StartUsn $initial.FirstUsn
if (-not $KeepChurnFiles) {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction Stop
}

if (-not $wrapped) {
    throw "Journal did not wrap within $TimeoutSeconds seconds. Initial FirstUsn=$($initial.FirstUsn), final FirstUsn=$($final.FirstUsn), NextUsn=$($final.NextUsn). Create a smaller journal with New-TestVhdx.ps1 -JournalMB 1 or increase the timeout."
}

[pscustomobject]@{
    Status = "ok"
    MountDir = $volume
    JournalVolumePath = $fsutilVolume
    Operations = $counter
    ElapsedSeconds = [Math]::Round(((Get-Date) - $started).TotalSeconds, 3)
    Initial = $initial
    Final = $final
    FirstUsnAdvanced = ($final.FirstUsn -gt $initial.FirstUsn)
    BeforeWrapReadJournalProbe = $beforeProbe
    AfterWrapReadJournalProbe = $afterProbe
    Verification = "fsutil usn queryjournal showed FirstUsn advance beyond the initial start USN; fsutil usn readjournal was probed at that stale start USN before and after the wrap."
}

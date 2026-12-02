[CmdletBinding()]
param(
    [int]$SizeMB = 512,
    [string]$MountDir = "C:\mnt\ntfs-lab",
    [string]$Path = (Join-Path $env:TEMP "ntfs-agent-lab.vhdx"),
    [int]$JournalMB = 0,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "New-TestVhdx.ps1 must run elevated."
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

function Invoke-DiskpartText {
    param([Parameter(Mandatory=$true)][string]$Text)
    $temp = Join-Path $env:TEMP ("ntfs-agent-diskpart-" + [guid]::NewGuid().ToString("N") + ".txt")
    try {
        Set-Content -Path $temp -Value $Text -Encoding ASCII
        $output = & diskpart.exe /s $temp 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) {
            throw "diskpart failed with exit code $LASTEXITCODE`n$output"
        }
        return $output
    }
    finally {
        Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
    }
}

function Wait-DiskImageAttached {
    param([Parameter(Mandatory=$true)][string]$ImagePath)
    for ($i = 0; $i -lt 20; $i++) {
        $image = Get-DiskImage -ImagePath $ImagePath -ErrorAction SilentlyContinue
        if ($null -ne $image -and $image.Attached) { return $image }
        Start-Sleep -Milliseconds 250
    }
    throw "Disk image did not attach: $ImagePath"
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
    return [pscustomobject]$state
}

function Set-UsnJournalSize {
    param(
        [Parameter(Mandatory=$true)][string]$VolumePath,
        [Parameter(Mandatory=$true)][uint64]$MaximumSize,
        [Parameter(Mandatory=$true)][uint64]$AllocationDelta
    )
    $query = & fsutil.exe usn queryjournal $VolumePath 2>&1 | Out-String
    if ($LASTEXITCODE -eq 0) {
        if ($query -match 'Maximum Size\s*:\s*0x([0-9a-fA-F]+)' -and [Convert]::ToUInt64($Matches[1], 16) -eq $MaximumSize) {
            # Preserve the journal ID and existing watermarks when the requested
            # size is already active; that is the useful idempotent behavior for
            # repeated harness setup.
            return (Get-UsnJournalState -VolumePath $VolumePath)
        }
        $deleteOutput = & fsutil.exe usn deletejournal /D $VolumePath 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) {
            throw "fsutil usn deletejournal failed for ${VolumePath}:`n$deleteOutput"
        }
    }
    $createOutput = & fsutil.exe usn createjournal $VolumePath "m=$MaximumSize" "a=$AllocationDelta" 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        throw "fsutil usn createjournal failed for ${VolumePath}:`n$createOutput"
    }
    $state = Get-UsnJournalState -VolumePath $VolumePath
    if ($null -eq $state.MaximumSize -or $state.MaximumSize -ne $MaximumSize) {
        throw "USN journal size verification failed for $VolumePath. Requested maximum $MaximumSize bytes; state:`n$($state.Raw)"
    }
    return $state
}

Assert-Administrator

if ($SizeMB -lt 32) { throw "SizeMB must be at least 32 for a useful NTFS test volume." }
if ($JournalMB -lt 0) { throw "JournalMB cannot be negative." }

$VhdxPath = [System.IO.Path]::GetFullPath($Path)
$MountDirFull = [System.IO.Path]::GetFullPath($MountDir)
$MountAccessPath = Get-NormalizedAccessPath $MountDirFull
$parent = Split-Path -Parent $VhdxPath
if (-not (Test-Path -LiteralPath $parent)) {
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
}

$alreadyMountedPartition = @(Find-PartitionByAccessPath -AccessPath $MountAccessPath | Select-Object -First 1)
if ($alreadyMountedPartition.Count -eq 0) {
    if (-not (Test-Path -LiteralPath $MountDirFull)) {
        New-Item -ItemType Directory -Path $MountDirFull -Force | Out-Null
    }
    $existingItems = @(Get-ChildItem -LiteralPath $MountDirFull -Force -ErrorAction SilentlyContinue)
    if ($existingItems.Count -ne 0) {
        throw "MountDir $MountDirFull is not empty. Directory mountpoints require an empty directory."
    }
}

if (-not (Test-Path -LiteralPath $VhdxPath)) {
    if (Get-Command New-VHD -ErrorAction SilentlyContinue) {
        New-VHD -Path $VhdxPath -SizeBytes ([uint64]$SizeMB * 1MB) -Dynamic -ErrorAction Stop | Out-Null
    }
    else {
        $diskpartText = "create vdisk file=`"$VhdxPath`" maximum=$SizeMB type=expandable`nexit`n"
        Invoke-DiskpartText -Text $diskpartText | Out-Null
    }
    if (-not (Test-Path -LiteralPath $VhdxPath)) {
        throw "VHDX creation did not produce $VhdxPath"
    }
}

$image = Get-DiskImage -ImagePath $VhdxPath -ErrorAction SilentlyContinue
if ($null -eq $image) {
    throw "Get-DiskImage cannot see $VhdxPath"
}
$imageWasAttached = [bool]$image.Attached
if ($alreadyMountedPartition.Count -ne 0 -and -not $imageWasAttached) {
    throw "$MountAccessPath is already a volume mountpoint, but $VhdxPath is not attached. Refusing to reuse or format a volume belonging to someone else."
}
if (-not $image.Attached) {
    Mount-DiskImage -ImagePath $VhdxPath -ErrorAction Stop | Out-Null
    $image = Wait-DiskImageAttached -ImagePath $VhdxPath
}

$disk = $image | Get-Disk -ErrorAction SilentlyContinue
if ($null -eq $disk) {
    throw "Attached image $VhdxPath did not expose a disk object."
}
if ($alreadyMountedPartition.Count -ne 0 -and $alreadyMountedPartition[0].DiskNumber -ne $disk.Number) {
    throw "$MountAccessPath is already mounted by disk $($alreadyMountedPartition[0].DiskNumber), while $VhdxPath is disk $($disk.Number). Refusing to reuse another volume."
}
if ($disk.IsOffline) {
    Set-Disk -Number $disk.Number -IsOffline:$false -ErrorAction Stop | Out-Null
    $disk = Get-Disk -Number $disk.Number
}
if ($disk.IsReadOnly) {
    Set-Disk -Number $disk.Number -IsReadOnly:$false -ErrorAction Stop | Out-Null
    $disk = Get-Disk -Number $disk.Number
}
if ($disk.PartitionStyle -eq "RAW") {
    Initialize-Disk -Number $disk.Number -PartitionStyle GPT -ErrorAction Stop | Out-Null
    $disk = Get-Disk -Number $disk.Number
}
elseif ($disk.PartitionStyle -notin @("GPT", "MBR")) {
    throw "Disk $($disk.Number) has unsupported partition style $($disk.PartitionStyle)."
}

$partition = @(Get-Partition -DiskNumber $disk.Number -ErrorAction SilentlyContinue |
    Where-Object { $_.Type -notin @("Reserved", "System", "Unknown") } |
    Sort-Object PartitionNumber |
    Select-Object -First 1) | Select-Object -First 1
if ($null -eq $partition) {
    $partition = New-Partition -DiskNumber $disk.Number -UseMaximumSize -ErrorAction Stop
    Start-Sleep -Milliseconds 500
    $partition = Get-Partition -DiskNumber $disk.Number -PartitionNumber $partition.PartitionNumber -ErrorAction Stop
}

$volume = $null
try { $volume = $partition | Get-Volume -ErrorAction Stop } catch { $volume = $null }
if ($null -eq $volume -or [string]::IsNullOrWhiteSpace($volume.FileSystem) -or $volume.FileSystem -ieq "RAW") {
    $volume = $partition | Format-Volume -FileSystem NTFS -NewFileSystemLabel "NTFSAGENTLAB" -ShortFileNameSupport $true -Force -Confirm:$false -ErrorAction Stop
}
elseif ($volume.FileSystem -ine "NTFS") {
    if (-not $Force) {
        throw "Volume in $VhdxPath is $($volume.FileSystem), not NTFS. Refusing to format without -Force."
    }
    $volume = $partition | Format-Volume -FileSystem NTFS -NewFileSystemLabel "NTFSAGENTLAB" -ShortFileNameSupport $true -Force -Confirm:$false -ErrorAction Stop
}

Start-Sleep -Milliseconds 500
$partition = Get-Partition -DiskNumber $disk.Number -PartitionNumber $partition.PartitionNumber -ErrorAction Stop
$mounted = @(Find-PartitionByAccessPath -AccessPath $MountAccessPath | Select-Object -First 1)
if ($mounted.Count -eq 0) {
    Add-PartitionAccessPath -DiskNumber $disk.Number -PartitionNumber $partition.PartitionNumber -AccessPath $MountDirFull -ErrorAction Stop | Out-Null
    Start-Sleep -Milliseconds 500
}

$mounted = @(Find-PartitionByAccessPath -AccessPath $MountAccessPath | Select-Object -First 1)
if ($mounted.Count -eq 0) {
    throw "Failed to verify $MountAccessPath as a volume access path."
}
if (-not (Test-Path -LiteralPath $MountAccessPath)) {
    throw "Mounted access path $MountAccessPath is not visible after mounting."
}

$markerPath = Join-Path $MountAccessPath ".ntfs-agent-lab"
$marker = [ordered]@{
    created_by = "New-TestVhdx.ps1"
    vhdx = $VhdxPath
    mount_dir = $MountAccessPath
    size_mb = $SizeMB
    updated_utc = [DateTime]::UtcNow.ToString("o")
}
($marker | ConvertTo-Json -Compress) | Set-Content -LiteralPath $markerPath -Encoding UTF8

$journalState = $null
if ($JournalMB -gt 0) {
    $maximum = [uint64]$JournalMB * 1MB
    $allocation = [uint64]([Math]::Max(64KB, [Math]::Min(1MB, [int64]($maximum / 8))))
    # fsutil accepts directory mountpoints for some query operations but is
    # inconsistent for create/delete. Use the canonical volume GUID path.
    $journalVolumePath = Get-VolumeGuidAccessPath -Partition $mounted[0]
    $journalState = Set-UsnJournalSize -VolumePath $journalVolumePath -MaximumSize $maximum -AllocationDelta $allocation
}

[pscustomobject]@{
    Status = "ok"
    VhdxPath = $VhdxPath
    MountDir = $MountAccessPath
    DiskNumber = $disk.Number
    PartitionNumber = $partition.PartitionNumber
    FileSystem = "NTFS"
    JournalMB = $JournalMB
    Journal = $journalState
}

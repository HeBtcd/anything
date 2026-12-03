[CmdletBinding()]
param(
    [string]$MountDir = (Join-Path $env:TEMP "anything-ntfs-lab"),
    [string]$Path = (Join-Path $env:TEMP "anything-lab.vhdx")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Assert-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "Remove-TestVhdx.ps1 must run elevated."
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

Assert-Administrator
$VhdxPath = [System.IO.Path]::GetFullPath($Path)
$MountDirFull = [System.IO.Path]::GetFullPath($MountDir)
$MountAccessPath = Get-NormalizedAccessPath $MountDirFull

$removedAccessPaths = 0
$matching = @(Find-PartitionByAccessPath -AccessPath $MountAccessPath)
foreach ($partition in $matching) {
    Remove-PartitionAccessPath -DiskNumber $partition.DiskNumber -PartitionNumber $partition.PartitionNumber -AccessPath $MountDirFull -Confirm:$false -ErrorAction Stop
    $removedAccessPaths++
}

if ($removedAccessPaths -eq 0 -and (Test-Path -LiteralPath $MountDirFull)) {
    $item = Get-Item -LiteralPath $MountDirFull -Force
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        $output = & mountvol.exe $MountDirFull /d 2>&1 | Out-String
        if ($LASTEXITCODE -ne 0) {
            throw "mountvol /d failed for ${MountDirFull}:`n$output"
        }
        $removedAccessPaths++
    }
}

$stillMounted = @(Find-PartitionByAccessPath -AccessPath $MountAccessPath)
if ($stillMounted.Count -ne 0) {
    throw "Failed to remove access path $MountAccessPath"
}

$dismounted = $false
if (Test-Path -LiteralPath $VhdxPath) {
    $image = Get-DiskImage -ImagePath $VhdxPath -ErrorAction SilentlyContinue
    if ($null -ne $image -and $image.Attached) {
        Dismount-DiskImage -ImagePath $VhdxPath -ErrorAction Stop | Out-Null
        $dismounted = $true
        for ($i = 0; $i -lt 20; $i++) {
            $image = Get-DiskImage -ImagePath $VhdxPath -ErrorAction SilentlyContinue
            if ($null -eq $image -or -not $image.Attached) { break }
            Start-Sleep -Milliseconds 250
        }
        $image = Get-DiskImage -ImagePath $VhdxPath -ErrorAction SilentlyContinue
        if ($null -ne $image -and $image.Attached) {
            throw "Timed out waiting for $VhdxPath to dismount."
        }
    }
    Remove-Item -LiteralPath $VhdxPath -Force -ErrorAction Stop
}

if (Test-Path -LiteralPath $VhdxPath) {
    throw "Failed to delete $VhdxPath"
}

$removedMountDir = $false
if (Test-Path -LiteralPath $MountDirFull) {
    $item = Get-Item -LiteralPath $MountDirFull -Force
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "$MountDirFull is still a reparse point after dismount; refusing to delete it."
    }
    $children = @(Get-ChildItem -LiteralPath $MountDirFull -Force -ErrorAction SilentlyContinue)
    if ($children.Count -eq 0) {
        Remove-Item -LiteralPath $MountDirFull -Force -ErrorAction Stop
        $removedMountDir = $true
    }
    else {
        throw "$MountDirFull is not empty on the host filesystem; refusing to delete host data."
    }
}

[pscustomobject]@{
    Status = "ok"
    VhdxPath = $VhdxPath
    MountDir = $MountAccessPath
    RemovedAccessPaths = $removedAccessPaths
    DismountedImage = $dismounted
    DeletedVhdx = -not (Test-Path -LiteralPath $VhdxPath)
    RemovedMountDir = $removedMountDir
}

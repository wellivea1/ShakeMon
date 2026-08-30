Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$nativeSource = @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public sealed class EewRt0VolumeFacts
{
    public UInt64 AllocationUnitBytes { get; set; }
    public UInt32 VolumeSerial { get; set; }
    public UInt32 VolumeFlags { get; set; }
    public string FileSystem { get; set; }
}

public static class EewRt0Native
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Auto)]
    private sealed class MemoryStatusEx
    {
        public UInt32 Length = (UInt32)Marshal.SizeOf(typeof(MemoryStatusEx));
        public UInt32 MemoryLoad;
        public UInt64 TotalPhysical;
        public UInt64 AvailablePhysical;
        public UInt64 TotalPageFile;
        public UInt64 AvailablePageFile;
        public UInt64 TotalVirtual;
        public UInt64 AvailableVirtual;
        public UInt64 AvailableExtendedVirtual;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FileTime
    {
        public UInt32 Low;
        public UInt32 High;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ByHandleFileInformation
    {
        public UInt32 FileAttributes;
        public FileTime CreationTime;
        public FileTime LastAccessTime;
        public FileTime LastWriteTime;
        public UInt32 VolumeSerialNumber;
        public UInt32 FileSizeHigh;
        public UInt32 FileSizeLow;
        public UInt32 NumberOfLinks;
        public UInt32 FileIndexHigh;
        public UInt32 FileIndexLow;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GlobalMemoryStatusEx([In, Out] MemoryStatusEx status);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetDiskFreeSpaceW(
        string rootPath,
        out UInt32 sectorsPerCluster,
        out UInt32 bytesPerSector,
        out UInt32 freeClusters,
        out UInt32 totalClusters);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetVolumeInformationW(
        string rootPath,
        StringBuilder volumeName,
        UInt32 volumeNameLength,
        out UInt32 volumeSerial,
        out UInt32 maximumComponentLength,
        out UInt32 fileSystemFlags,
        StringBuilder fileSystemName,
        UInt32 fileSystemNameLength);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(
        string fileName,
        UInt32 desiredAccess,
        UInt32 shareMode,
        IntPtr securityAttributes,
        UInt32 creationDisposition,
        UInt32 flagsAndAttributes,
        IntPtr templateFile);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool FlushFileBuffers(SafeFileHandle handle);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetFileInformationByHandle(
        SafeFileHandle handle,
        out ByHandleFileInformation information);

    public static UInt64 TotalPhysicalMemory()
    {
        var status = new MemoryStatusEx();
        if (!GlobalMemoryStatusEx(status))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error());
        }
        return status.TotalPhysical;
    }

    public static EewRt0VolumeFacts VolumeFacts(string rootPath)
    {
        UInt32 sectorsPerCluster;
        UInt32 bytesPerSector;
        UInt32 freeClusters;
        UInt32 totalClusters;
        if (!GetDiskFreeSpaceW(
            rootPath,
            out sectorsPerCluster,
            out bytesPerSector,
            out freeClusters,
            out totalClusters))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error());
        }

        var volumeName = new StringBuilder(261);
        var fileSystemName = new StringBuilder(261);
        UInt32 volumeSerial;
        UInt32 maximumComponentLength;
        UInt32 fileSystemFlags;
        if (!GetVolumeInformationW(
            rootPath,
            volumeName,
            (UInt32)volumeName.Capacity,
            out volumeSerial,
            out maximumComponentLength,
            out fileSystemFlags,
            fileSystemName,
            (UInt32)fileSystemName.Capacity))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error());
        }

        return new EewRt0VolumeFacts
        {
            AllocationUnitBytes = checked((UInt64)sectorsPerCluster * bytesPerSector),
            VolumeSerial = volumeSerial,
            VolumeFlags = fileSystemFlags,
            FileSystem = fileSystemName.ToString()
        };
    }

    public static bool DirectoryFlushSupported(string path)
    {
        const UInt32 GenericWrite = 0x40000000;
        const UInt32 ShareRead = 0x00000001;
        const UInt32 ShareWrite = 0x00000002;
        const UInt32 ShareDelete = 0x00000004;
        const UInt32 OpenExisting = 3;
        const UInt32 BackupSemantics = 0x02000000;

        using (var handle = CreateFileW(
            path,
            GenericWrite,
            ShareRead | ShareWrite | ShareDelete,
            IntPtr.Zero,
            OpenExisting,
            BackupSemantics,
            IntPtr.Zero))
        {
            return !handle.IsInvalid && FlushFileBuffers(handle);
        }
    }

    public static UInt32 FileLinkCount(string path)
    {
        using (var file = new FileStream(
            path,
            FileMode.Open,
            FileAccess.Read,
            FileShare.ReadWrite | FileShare.Delete))
        {
            ByHandleFileInformation information;
            if (!GetFileInformationByHandle(file.SafeFileHandle, out information))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            return information.NumberOfLinks;
        }
    }
}
'@

Add-Type -TypeDefinition $nativeSource -Language CSharp

$decodedRequests = $env:EEW_RT0_PROBE_ROOTS_JSON | ConvertFrom-Json
$requests = @()
foreach ($request in $decodedRequests) {
    $requests += $request
}
if ($requests.Count -ne 4) {
    throw "exactly four root requests are required"
}

$runtimeIdentity = [Security.Principal.WindowsIdentity]::GetCurrent()
$runtimeSid = $runtimeIdentity.User.Value
$ramBytes = [EewRt0Native]::TotalPhysicalMemory()
$rootFacts = @()

foreach ($request in $requests) {
    $item = Get-Item -LiteralPath $request.path -Force
    if (-not $item.PSIsContainer) {
        throw "a requested root is not a directory"
    }

    $rootPath = [IO.Path]::GetPathRoot($item.FullName)
    $drive = [IO.DriveInfo]::new($rootPath)
    $volume = [EewRt0Native]::VolumeFacts($rootPath)
    $acl = [IO.Directory]::GetAccessControl($item.FullName)
    $ownerSid = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    $sections = [Security.AccessControl.AccessControlSections]::Owner -bor
        [Security.AccessControl.AccessControlSections]::Group -bor
        [Security.AccessControl.AccessControlSections]::Access
    $sddl = $acl.GetSecurityDescriptorSddlForm($sections)
    $rules = @()
    foreach ($rule in $acl.GetAccessRules(
        $true,
        $true,
        [Security.Principal.SecurityIdentifier])) {
        $rules += [pscustomobject]@{
            sid = $rule.IdentityReference.Value
            rights = [int64]$rule.FileSystemRights
            access_control_type = $rule.AccessControlType.ToString()
            inherited = [bool]$rule.IsInherited
        }
    }

    $rootFacts += [pscustomobject]@{
        role = [string]$request.role
        path = $item.FullName
        probe_file_path = [string]$request.probe_file_path
        filesystem = [string]$volume.FileSystem
        drive_type = $drive.DriveType.ToString()
        volume_total_bytes = [uint64]$drive.TotalSize
        volume_available_bytes = [uint64]$drive.AvailableFreeSpace
        allocation_unit_bytes = [uint64]$volume.AllocationUnitBytes
        volume_serial = [uint32]$volume.VolumeSerial
        volume_flags = [uint32]$volume.VolumeFlags
        directory_flush_supported = [EewRt0Native]::DirectoryFlushSupported($item.FullName)
        probe_file_link_count = [uint32][EewRt0Native]::FileLinkCount([string]$request.probe_file_path)
        attributes = [uint32]$item.Attributes
        acl_sddl = $sddl
        acl_owner_sid = $ownerSid
        acl_inheritance_protected = [bool]$acl.AreAccessRulesProtected
        acl_rules = $rules
    }
}

$clockOutput = @()
$clockExitCode = -1
$clockExecutable = Join-Path $env:SystemRoot "System32\w32tm.exe"
if (Test-Path -LiteralPath $clockExecutable -PathType Leaf) {
    $clockOutput = @(& $clockExecutable /query /status /verbose 2>&1 |
        ForEach-Object { $_.ToString() })
    $clockExitCode = $LASTEXITCODE
}
$clockService = Get-Service -Name W32Time -ErrorAction SilentlyContinue

[pscustomobject]@{
    schema_version = "eew.rt0-windows-private-probe-snapshot/1"
    os_description = [Runtime.InteropServices.RuntimeInformation]::OSDescription
    architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    logical_cpu_count = [uint64][Environment]::ProcessorCount
    ram_bytes = [uint64]$ramBytes
    runtime_sid = $runtimeSid
    roots = $rootFacts
    clock = [pscustomobject]@{
        executable_present = Test-Path -LiteralPath $clockExecutable -PathType Leaf
        exit_code = [int]$clockExitCode
        service_present = $null -ne $clockService
        service_status = if ($null -eq $clockService) { $null } else { $clockService.Status.ToString() }
        output_lines = $clockOutput
    }
} | ConvertTo-Json -Compress -Depth 10

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$stage = 10
trap { exit $stage }

if (-not ('EewRt0VerifyNative' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class EewRt0VerifyNative
{
    private const uint GENERIC_WRITE = 0x40000000;
    private const uint FILE_SHARE_READ = 0x00000001;
    private const uint FILE_SHARE_WRITE = 0x00000002;
    private const uint FILE_SHARE_DELETE = 0x00000004;
    private const uint OPEN_EXISTING = 3;
    private const uint FILE_FLAG_BACKUP_SEMANTICS = 0x02000000;
    private static readonly IntPtr InvalidHandle = new IntPtr(-1);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFileW(
        string fileName,
        uint desiredAccess,
        uint shareMode,
        IntPtr securityAttributes,
        uint creationDisposition,
        uint flagsAndAttributes,
        IntPtr templateFile);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool FlushFileBuffers(IntPtr handle);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseHandle(IntPtr handle);

    public static bool FlushDirectory(string path)
    {
        IntPtr handle = CreateFileW(
            path,
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            IntPtr.Zero,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            IntPtr.Zero);
        if (handle == InvalidHandle) {
            return false;
        }
        try {
            return FlushFileBuffers(handle);
        }
        finally {
            CloseHandle(handle);
        }
    }
}
'@
}

$stage = 20
$decodedRequests = $env:EEW_RT0_VERIFY_ROOTS_JSON | ConvertFrom-Json
$requests = @()
foreach ($request in $decodedRequests) {
    $requests += $request
}
$stage = 21
if ($requests.Count -ne 4) {
    throw 'exactly four root requests are required'
}

$stage = 30
$runtimeSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$roots = foreach ($request in $requests) {
    $item = Get-Item -LiteralPath ([string]$request.path) -Force
    if (-not $item.PSIsContainer) {
        throw 'a requested root is not a directory'
    }
    $path = $item.FullName
    $stage = 40
    $acl = [System.IO.Directory]::GetAccessControl($path)
    $stage = 41
    $rules = @(
        $acl.GetAccessRules(
            $true,
            $true,
            [System.Security.Principal.SecurityIdentifier]
        ) | ForEach-Object {
            [pscustomobject][ordered]@{
                sid = $_.IdentityReference.Value
                rights = [int64]$_.FileSystemRights
                access_control_type = $_.AccessControlType.ToString().ToLowerInvariant()
                inherited = [bool]$_.IsInherited
                inheritance_flags = $_.InheritanceFlags.ToString()
                propagation_flags = $_.PropagationFlags.ToString()
            }
        } | Sort-Object sid, rights, access_control_type, inherited, inheritance_flags, propagation_flags
    )
    $stage = 42
    $attributes = [uint32][int64][System.IO.File]::GetAttributes($path)
    $directoryFlushSupported = [EewRt0VerifyNative]::FlushDirectory($path)
    $stage = 43
    $ownerSid = $acl.GetOwner(
        [System.Security.Principal.SecurityIdentifier]
    ).Value
    $sddl = $acl.GetSecurityDescriptorSddlForm(
        [System.Security.AccessControl.AccessControlSections]::All
    )
    [pscustomobject][ordered]@{
        root = [string]$request.root
        path = $path
        directory_flush_supported = $directoryFlushSupported
        attributes = $attributes
        acl_sddl = $sddl
        acl_owner_sid = $ownerSid
        acl_inheritance_protected = [bool]$acl.AreAccessRulesProtected
        acl_rules = $rules
    }
}

$stage = 50
[pscustomobject][ordered]@{
    schema_version = 'eew.rt0-windows-host-verification-platform-snapshot-private/1'
    runtime_sid = $runtimeSid
    roots = @($roots)
} | ConvertTo-Json -Compress -Depth 8

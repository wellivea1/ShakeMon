[CmdletBinding()]
param(
    [ValidateSet(
        'configuration',
        'provider_audit',
        'inventory_text',
        'http_response',
        'capture_envelope',
        'capture_manifest',
        'capture_run_ledger',
        'acquisition_exposure',
        'stationxml',
        'context_manifest',
        'context_source_inventory',
        'context_package',
        'raw_capture_activation',
        'capture_v2',
        'rt0_control',
        'rt0_windows_host_verifier'
    )]
    [string[]] $Target = @(
        'configuration',
        'provider_audit',
        'inventory_text',
        'http_response',
        'capture_envelope',
        'capture_manifest',
        'capture_run_ledger',
        'acquisition_exposure',
        'stationxml',
        'context_manifest',
        'context_source_inventory',
        'context_package',
        'raw_capture_activation',
        'capture_v2',
        'rt0_control',
        'rt0_windows_host_verifier'
    ),

    [ValidateRange(1, 100000000)]
    [int] $Runs = 100000
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$pinnedNightly = 'nightly-2026-08-11'
$pinnedCargoFuzz = 'cargo-fuzz 0.13.2'
$targetPolicy = @{
    configuration = [pscustomobject]@{
        Corpus = 'fuzz\corpus\configuration'
        MaxLength = 65537
    }
    provider_audit = [pscustomobject]@{
        Corpus = 'fuzz\corpus\provider_audit'
        MaxLength = 524292
    }
    inventory_text = [pscustomobject]@{
        Corpus = 'fuzz\corpus\inventory_text'
        MaxLength = 262144
    }
    http_response = [pscustomobject]@{
        Corpus = 'fuzz\corpus\http_response'
        MaxLength = 262144
    }
    capture_envelope = [pscustomobject]@{
        Corpus = 'fuzz\corpus\capture_envelope'
        MaxLength = 16842775
    }
    capture_manifest = [pscustomobject]@{
        Corpus = 'fuzz\corpus\capture_manifest'
        MaxLength = 262144
    }
    capture_run_ledger = [pscustomobject]@{
        Corpus = 'fuzz\corpus\capture_run_ledger'
        MaxLength = 66048
    }
    acquisition_exposure = [pscustomobject]@{
        Corpus = 'fuzz\corpus\acquisition_exposure'
        MaxLength = 66048
    }
    stationxml = [pscustomobject]@{
        Corpus = 'fuzz\corpus\stationxml'
        MaxLength = 16777217
    }
    context_manifest = [pscustomobject]@{
        Corpus = 'fuzz\corpus\context_manifest'
        MaxLength = 65537
    }
    context_source_inventory = [pscustomobject]@{
        Corpus = 'fuzz\corpus\context_source_inventory'
        MaxLength = 16385
    }
    context_package = [pscustomobject]@{
        Corpus = 'fuzz\corpus\context_package'
        MaxLength = 2097153
    }
    raw_capture_activation = [pscustomobject]@{
        Corpus = 'fuzz\corpus\raw_capture_activation'
        MaxLength = 262656
    }
    capture_v2 = [pscustomobject]@{
        Corpus = 'fuzz\corpus\capture_v2'
        MaxLength = 524288
    }
    rt0_control = [pscustomobject]@{
        Corpus = 'fuzz\corpus\rt0_control'
        MaxLength = 262146
    }
    rt0_windows_host_verifier = [pscustomobject]@{
        Corpus = 'fuzz\corpus\rt0_windows_host_verifier'
        MaxLength = 1048577
    }
}

function Invoke-Checked {
    param(
        [Parameter(Mandatory)]
        [string] $Program,

        [Parameter(Mandatory)]
        [string[]] $Arguments
    )

    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program exited with code $LASTEXITCODE"
    }
}

$repositoryRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$previousPath = $env:PATH
$campaignParent = $null

Push-Location -LiteralPath $repositoryRoot
try {
    $gitRoot = & git rev-parse --show-toplevel
    if ($LASTEXITCODE -ne 0) {
        throw 'the sanitizer runner requires a Git worktree'
    }
    $resolvedGitRoot = [System.IO.Path]::GetFullPath($gitRoot.Trim())
    if (-not $resolvedGitRoot.Equals(
            $repositoryRoot,
            [System.StringComparison]::OrdinalIgnoreCase
        )) {
        throw 'the sanitizer runner must execute from its owning repository'
    }

    $workingTree = @(& git status --porcelain --untracked-files=all)
    if ($LASTEXITCODE -ne 0) {
        throw 'the sanitizer runner could not inspect the Git worktree'
    }
    if ($workingTree.Count -ne 0) {
        throw 'the sanitizer runner requires an exact clean committed tree'
    }

    $sourceCommit = (& git rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0) {
        throw 'the sanitizer runner could not resolve the source commit'
    }
    $sourceTree = (& git show -s --format=%T HEAD).Trim()
    if ($LASTEXITCODE -ne 0) {
        throw 'the sanitizer runner could not resolve the source tree'
    }

    $rustcVersion = (& rustc "+$pinnedNightly" --version).Trim()
    if ($LASTEXITCODE -ne 0) {
        throw "the pinned $pinnedNightly toolchain is unavailable"
    }
    $cargoFuzzVersion = (& cargo fuzz --version).Trim()
    if ($LASTEXITCODE -ne 0 -or $cargoFuzzVersion -ne $pinnedCargoFuzz) {
        throw "the sanitizer runner requires $pinnedCargoFuzz"
    }

    $vswhere = 'C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
        throw 'Visual Studio Installer vswhere.exe is unavailable'
    }
    $installationPath = (& $vswhere `
            -latest `
            -products '*' `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
            -property installationPath).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($installationPath)) {
        throw 'an x64 Visual Studio C++ toolchain is unavailable'
    }

    $msvcRoot = Join-Path $installationPath 'VC\Tools\MSVC'
    $runtimeDll = Get-ChildItem -LiteralPath $msvcRoot -Directory |
        Sort-Object -Property Name -Descending |
        ForEach-Object {
            $candidate = Join-Path $_.FullName `
                'bin\Hostx64\x64\clang_rt.asan_dynamic-x86_64.dll'
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                Get-Item -LiteralPath $candidate
            }
        } |
        Select-Object -First 1
    if ($null -eq $runtimeDll) {
        throw 'the x64 MSVC AddressSanitizer runtime is unavailable'
    }
    $env:PATH = "$($runtimeDll.DirectoryName);$previousPath"

    $campaignParent = Join-Path $repositoryRoot 'target\windows-rt0-sanitizer'
    New-Item -ItemType Directory -Path $campaignParent -Force | Out-Null
    $campaignParent = [System.IO.Path]::GetFullPath($campaignParent)
    $campaignPrefix = $campaignParent.TrimEnd('\') + '\'

    Write-Output "source_commit=$sourceCommit"
    Write-Output "source_tree=$sourceTree"
    Write-Output "rustc=$rustcVersion"
    Write-Output "cargo_fuzz=$cargoFuzzVersion"
    Write-Output "asan_runtime=$($runtimeDll.Name)"
    Write-Output "asan_runtime_sha256=$((Get-FileHash -LiteralPath $runtimeDll.FullName -Algorithm SHA256).Hash.ToLowerInvariant())"

    foreach ($targetName in $Target) {
        $policy = $targetPolicy[$targetName]
        $sourceCorpus = Join-Path $repositoryRoot $policy.Corpus
        $campaignRoot = Join-Path $campaignParent `
            "$targetName-$([guid]::NewGuid().ToString('N'))"
        $campaignRoot = [System.IO.Path]::GetFullPath($campaignRoot)
        if (-not $campaignRoot.StartsWith(
                $campaignPrefix,
                [System.StringComparison]::OrdinalIgnoreCase
            )) {
            throw 'the generated campaign path escaped its target directory'
        }

        New-Item -ItemType Directory -Path $campaignRoot | Out-Null
        try {
            Get-ChildItem -LiteralPath $sourceCorpus -File | ForEach-Object {
                Copy-Item -LiteralPath $_.FullName -Destination $campaignRoot
            }
            $seedCount = (Get-ChildItem -LiteralPath $campaignRoot -File).Count
            if ($seedCount -eq 0) {
                throw "$targetName has no reviewed seed corpus"
            }

            Write-Output "target=$targetName"
            Write-Output "seed_files=$seedCount"
            Write-Output "runs=$Runs"
            Write-Output "max_len=$($policy.MaxLength)"
            Invoke-Checked -Program 'cargo' -Arguments @(
                "+$pinnedNightly",
                'fuzz',
                'build',
                $targetName
            )
            Invoke-Checked -Program 'cargo' -Arguments @(
                "+$pinnedNightly",
                'fuzz',
                'run',
                $targetName,
                $campaignRoot,
                '--',
                "-runs=$Runs",
                "-max_len=$($policy.MaxLength)",
                '-timeout=5',
                '-rss_limit_mb=1024',
                '-print_final_stats=1',
                '-verbosity=0'
            )
            Write-Output "target_result=${targetName}:pass"
        }
        finally {
            if (Test-Path -LiteralPath $campaignRoot -PathType Container) {
                Remove-Item -LiteralPath $campaignRoot -Recurse -Force
            }
        }
    }
}
finally {
    $env:PATH = $previousPath
    if ($null -ne $campaignParent -and
        (Test-Path -LiteralPath $campaignParent -PathType Container)) {
        $remainingCampaignEntries = @(
            Get-ChildItem -LiteralPath $campaignParent -Force
        )
        if ($remainingCampaignEntries.Count -eq 0) {
            Remove-Item -LiteralPath $campaignParent -Force
        }
    }
    Pop-Location
}

<#
.SYNOPSIS
Builds a Stinkshot release: tests, release exe, portable zip, per-user installer, SBOM,
SHA256SUMS and the signed update manifest. Publishes nothing.

.DESCRIPTION
Runs on Windows PowerShell 5.1 and PowerShell 7. Everything lands in -OutDir
(default dist\<version>); docs/RELEASING.md has the full procedure and the publish steps.
Last, scripts/site-media.ps1 renders the site's clips and screenshots from the same commit
into the site repo's media-staging\ (not live) and the Store screenshots into
dist\store\listing\ (English) and dist\store\listing-es\ (Spanish). -SkipMedia skips that.

Release builds go to -TargetDir (default target-dist next to the repo's target folder),
never to target\ itself, so a running target\release\stinkshot.exe is not touched.

Tools are looked up in this order: the parameter, an environment variable (both must be full
paths), the pinned copies under C:\dev\stinkshot-bench\tools (where the dev box keeps them),
then PATH:
  ISCC.exe          Inno Setup 7          -Iscc       STINKSHOT_ISCC
  minisign.exe      minisign 0.11+        -Minisign   STINKSHOT_MINISIGN
  cargo-cyclonedx   cargo-cyclonedx 0.5+  -Cyclonedx  STINKSHOT_CYCLONEDX

Code signing is optional (-Sign none is the default and produces unsigned artifacts):
  -Sign signtool  -CertThumbprint <sha1>   signs with a certificate in the user's store
  -Sign signpath  -SignPathOrganizationId ... -SignPathProjectSlug ... -SignPathPolicySlug ...
                  (API token in SIGNPATH_API_TOKEN; needs the SignPath PowerShell module)

-AllowDirty is for dry runs only. It builds from a tree with changes and lets an unfinished
changelog through, so the result is never a release: the output folder gets a -dirty suffix,
nothing is signed (no minisign, no code signing), and publish-forgejo.ps1 and the site's
update-site.ps1 refuse the folder.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts/release.ps1

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts/release.ps1 -TargetDir C:/dev/stinkshot-bench/target-dryrun -OutDir C:/dev/stinkshot-bench/dist/dryrun -AllowDirty
#>
[CmdletBinding()]
param(
    [string]$Version,
    [ValidateSet('x64', 'arm64')]
    [string[]]$Arch = @('x64'),
    [string]$TargetDir,
    [string]$OutDir,
    [switch]$SkipTests,
    # Skip rendering the site media and Store screenshots (scripts/site-media.ps1).
    [switch]$SkipMedia,
    # Caps parallel rustc jobs (CARGO_BUILD_JOBS); lower it when the box is short on memory.
    [int]$Jobs,
    [switch]$AllowDirty,
    [string]$Iscc,
    [string]$Minisign,
    [string]$Cyclonedx,
    # Default: the key in %USERPROFILE%\.stinkshot-release (see Find-SigningKey).
    [string]$SigningKey,
    [ValidateSet('none', 'signtool', 'signpath')]
    [string]$Sign = 'none',
    [string]$CertThumbprint,
    [string]$TimestampUrl = 'http://timestamp.digicert.com',
    [string]$SignTool,
    [string]$SignPathOrganizationId,
    [string]$SignPathProjectSlug,
    [string]$SignPathPolicySlug,
    [string]$SignPathArtifactConfigurationSlug
)

Set-StrictMode -Version 3
$ErrorActionPreference = 'Stop'

$Repo = Split-Path -Parent $PSScriptRoot
$ProjectUrl = 'https://code.mccullough.dev/christian/stinkshot'
$PublicKeyFile = Join-Path $Repo 'crates\app\assets\release-key.pub'
$BenchTools = 'C:\dev\stinkshot-bench\tools'
$Utf8 = New-Object System.Text.UTF8Encoding($false)
$Triples = @{ x64 = 'x86_64-pc-windows-msvc'; arm64 = 'aarch64-pc-windows-msvc' }

$script:StepClock = [Diagnostics.Stopwatch]::StartNew()
$script:StepTimes = New-Object System.Collections.ArrayList
$script:StepName = $null
function Step([string]$Text) {
    if ($script:StepName) { [void]$script:StepTimes.Add([pscustomobject]@{ Step = $script:StepName; Seconds = [math]::Round($script:StepClock.Elapsed.TotalSeconds, 1) }) }
    $script:StepName = $Text
    $script:StepClock.Restart()
    Write-Host "==> $Text" -ForegroundColor Cyan
}
function Fail([string]$Text) { throw "release: $Text" }

function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments)
    # Windows PowerShell 5.1 turns a native tool's stderr (cargo's progress lines) into error
    # records when output is redirected; with 'Stop' that would end the script. Judge by the
    # exit code only.
    $ErrorActionPreference = 'Continue'
    & $Exe @Arguments 2>&1 | ForEach-Object { if ($_ -is [System.Management.Automation.ErrorRecord]) { Write-Host $_.Exception.Message } else { $_ } }
    if ($LASTEXITCODE -ne 0) { Fail "$([IO.Path]::GetFileName($Exe)) $($Arguments -join ' ') exited with $LASTEXITCODE" }
}

# Runs a native tool and returns its stdout lines; fails on a non-zero exit code.
function Get-NativeOutput {
    param([string]$Exe, [string[]]$Arguments)
    $ErrorActionPreference = 'Continue'
    $out = @(& $Exe @Arguments)
    if ($LASTEXITCODE -ne 0) { Fail "$Exe $($Arguments -join ' ') exited with $LASTEXITCODE" }
    return $out
}

# The minisign secret key: the one given, or the only one in the key folder. During a key
# rotation there are two and the wrong one would only fail at the end of the build.
function Find-SigningKey([string]$Given) {
    if ($Given) {
        if (Test-Path -LiteralPath $Given -PathType Leaf) { return $Given }
        Fail "signing key $Given not found."
    }
    $folder = Join-Path $env:USERPROFILE '.stinkshot-release'
    $found = @('stinkshot-release.key', 'stinkshot-release-next.key' |
            ForEach-Object { Join-Path $folder $_ } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf })
    if ($found.Count -eq 1) { return $found[0] }
    if ($found.Count -eq 0) { Fail "no signing key in $folder. Pass -SigningKey, or -AllowDirty for an unsigned dry run." }
    Fail "two signing keys in $folder. Pass the one that belongs to $PublicKeyFile with -SigningKey."
}

function Find-Tool {
    param([string]$Given, [string]$EnvName, [string]$ExeName, [string[]]$Fallbacks, [switch]$Optional)
    $candidates = @()
    if ($Given) { $candidates += $Given }
    $fromEnv = [Environment]::GetEnvironmentVariable($EnvName)
    if ($fromEnv) { $candidates += $fromEnv }
    # The pinned copies before PATH: whatever else is on PATH (or in the current folder) never
    # signs or packages a release by accident.
    $candidates += $Fallbacks
    $onPath = Get-Command $ExeName -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($onPath) { $candidates += $onPath.Source }
    foreach ($c in $candidates) {
        if (-not $c) { continue }
        if (-not [IO.Path]::IsPathRooted($c)) { Write-Warning "$ExeName`: ignoring relative path '$c' (give a full path)."; continue }
        if (Test-Path -LiteralPath $c -PathType Leaf) { return (Resolve-Path -LiteralPath $c).Path }
    }
    if ($Optional) { return $null }
    Fail "$ExeName not found. Pass -$($EnvName -replace '^STINKSHOT_','') or set $EnvName (docs/RELEASING.md lists where to get it)."
}

function Write-TextLf([string]$Path, [string]$Text) {
    [IO.File]::WriteAllText($Path, ($Text -replace "`r`n", "`n"), $Utf8)
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

function Find-SignTool {
    if ($SignTool) { return $SignTool }
    $kits = 'C:\Program Files (x86)\Windows Kits\10\bin'
    $found = Get-ChildItem -Path $kits -Filter signtool.exe -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $found) { Fail 'signtool.exe not found (Windows SDK). Pass -SignTool.' }
    return $found.FullName
}

# Signs files in place. No-op for -Sign none.
function Invoke-CodeSign([string[]]$Files) {
    if ($Sign -eq 'none') { return }
    foreach ($f in $Files) {
        if ($Sign -eq 'signtool') {
            if (-not $CertThumbprint) { Fail '-Sign signtool needs -CertThumbprint.' }
            $st = Find-SignTool
            Invoke-Native $st @('sign', '/sha1', $CertThumbprint, '/fd', 'SHA256', '/tr', $TimestampUrl, '/td', 'SHA256', '/d', 'Stinkshot', '/du', $ProjectUrl, $f)
            Invoke-Native $st @('verify', '/pa', $f)
        } else {
            $token = $env:SIGNPATH_API_TOKEN
            if (-not $token) { Fail 'SIGNPATH_API_TOKEN is not set.' }
            foreach ($p in 'SignPathOrganizationId', 'SignPathProjectSlug', 'SignPathPolicySlug') {
                if (-not (Get-Variable $p -ValueOnly)) { Fail "-Sign signpath needs -$p." }
            }
            if (-not (Get-Command Submit-SigningRequest -ErrorAction SilentlyContinue)) {
                Fail 'SignPath module missing: Install-Module SignPath -Scope CurrentUser'
            }
            $signed = "$f.signed"
            $req = @{
                InputArtifactPath  = $f
                OutputArtifactPath = $signed
                ApiToken           = $token
                OrganizationId     = $SignPathOrganizationId
                ProjectSlug        = $SignPathProjectSlug
                SigningPolicySlug  = $SignPathPolicySlug
                WaitForCompletion  = $true
                Force              = $true
            }
            if ($SignPathArtifactConfigurationSlug) { $req.ArtifactConfigurationSlug = $SignPathArtifactConfigurationSlug }
            Submit-SigningRequest @req | Out-Null
            Move-Item -LiteralPath $signed -Destination $f -Force
        }
        $sig = Get-AuthenticodeSignature -LiteralPath $f
        if ($sig.Status -ne 'Valid') { Fail "$f is not validly signed after signing ($($sig.Status))." }
    }
}

# ------------------------------------------------------------------ inputs

$savedEnv = @{}
foreach ($n in 'CARGO_TARGET_DIR', 'CARGO_BUILD_JOBS', 'STINKSHOT_PROFILE', 'SOURCE_DATE_EPOCH', 'CARGO_ENCODED_RUSTFLAGS', 'PATH') { $savedEnv[$n] = [Environment]::GetEnvironmentVariable($n) }

Push-Location $Repo
try {
    $cargoToml = Get-Content -Raw (Join-Path $Repo 'Cargo.toml')
    $m = [regex]::Match($cargoToml, '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { Fail 'workspace.package version not found in Cargo.toml' }
    $cargoVersion = $m.Groups[1].Value
    if (-not $Version) { $Version = $cargoVersion }
    if ($Version -ne $cargoVersion) { Fail "-Version $Version does not match Cargo.toml ($cargoVersion). Bump Cargo.toml first." }
    $Tag = "v$Version"

    if (-not $TargetDir) { $TargetDir = Join-Path $Repo 'target-dist' }
    if (-not $OutDir) { $OutDir = Join-Path $Repo "dist\$Version" }
    $TargetDir = [IO.Path]::GetFullPath($TargetDir).TrimEnd('\')
    $OutDir = [IO.Path]::GetFullPath($OutDir).TrimEnd('\')
    if ($TargetDir -ieq (Join-Path $Repo 'target')) {
        Fail "-TargetDir must not be the repo's target folder (a running stinkshot.exe may live there)."
    }
    # A dry run is never a release: its own folder, and nothing in it is signed.
    if ($AllowDirty) {
        if ($OutDir -notmatch '-dirty$') { $OutDir = "$OutDir-dirty" }
        if ($Sign -ne 'none') { Fail "-AllowDirty builds are never signed. Drop -Sign $Sign or -AllowDirty." }
    }

    $dirty = Get-NativeOutput git @('status', '--porcelain')
    if ($dirty -and -not $AllowDirty) { Fail 'working tree has changes. Commit them or pass -AllowDirty (for dry runs).' }
    $commit = "$(Get-NativeOutput git @('rev-parse', 'HEAD'))".Trim()
    if ($commit -notmatch '^[0-9a-f]{40}$') { Fail "git rev-parse HEAD returned '$commit'." }
    $today = Get-Date -Format 'yyyy-MM-dd'

    $changelog = Get-Content -Raw -Encoding UTF8 (Join-Path $Repo 'CHANGELOG.md')
    $section = [regex]::Match($changelog, "(?ms)^## \[$([regex]::Escape($Version))\][^\n]*\n(.*?)(?=^## \[|\z)")
    if (-not $section.Success) {
        if ($AllowDirty) { Write-Warning "CHANGELOG.md has no [$Version] section; release notes will be empty." }
        else { Fail "CHANGELOG.md has no ## [$Version] section." }
    }
    $changes = if ($section.Success) { $section.Groups[1].Value.Trim() } else { '' }
    $heading = [regex]::Match($changelog, "(?m)^## \[$([regex]::Escape($Version))\][^\r\n]*").Value
    $unfinished = @()
    if ($heading -match 'Unreleased') { $unfinished += "the heading says Unreleased (set the date: $heading)" }
    if ($changes -match '\bTODO\b') { $unfinished += 'it still has TODO placeholders' }
    # The manifest's "released" and the winget ReleaseDate are today's date; the changelog
    # must say the same.
    if ($heading -and $heading -notmatch 'Unreleased') {
        $dateMatch = [regex]::Match($heading, '\]\s*-\s*(\d{4}-\d{2}-\d{2})\s*$')
        if (-not $dateMatch.Success) { $unfinished += "the heading has no date (expected '## [$Version] - $today': $heading)" }
        elseif ($dateMatch.Groups[1].Value -ne $today) { $unfinished += "the heading date is $($dateMatch.Groups[1].Value) but today is $today" }
    }
    foreach ($u in $unfinished) {
        if ($AllowDirty) { Write-Warning "CHANGELOG.md [$Version]: $u." } else { Fail "CHANGELOG.md [$Version]: $u." }
    }

    $isccExe = Find-Tool $Iscc 'STINKSHOT_ISCC' 'ISCC.exe' @("$BenchTools\innosetup\ISCC.exe", "$env:LOCALAPPDATA\Programs\Inno Setup 7\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe", "$env:ProgramFiles\Inno Setup 7\ISCC.exe")
    $minisignExe = Find-Tool $Minisign 'STINKSHOT_MINISIGN' 'minisign.exe' @("$BenchTools\minisign\minisign-win64\x86_64\minisign.exe")
    $cyclonedxExe = Find-Tool $Cyclonedx 'STINKSHOT_CYCLONEDX' 'cargo-cyclonedx.exe' @("$BenchTools\cargo\bin\cargo-cyclonedx.exe", "$env:USERPROFILE\.cargo\bin\cargo-cyclonedx.exe")
    # Settled before the long build: a release nothing can sign is not worth building.
    $haveKey = -not $AllowDirty
    if ($AllowDirty) {
        Write-Warning "-AllowDirty: dry run. Output goes to $OutDir and nothing is signed. Never publish it."
    } else {
        $SigningKey = Find-SigningKey $SigningKey
    }

    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $env:CARGO_TARGET_DIR = $TargetDir
    if ($Jobs -gt 0) { $env:CARGO_BUILD_JOBS = "$Jobs" }
    # The tests check default paths, so no dev profile may leak in. The script never runs
    # the built exe (the version check reads its resource), so the real instance is safe.
    $env:STINKSHOT_PROFILE = $null

    Step "Stinkshot $Version ($commit) -> $OutDir"

    # -------------------------------------------------------------- checks
    if (-not $SkipTests) {
        Step 'cargo fmt --check'
        Invoke-Native cargo @('fmt', '--all', '--', '--check')
        Step 'cargo clippy'
        Invoke-Native cargo @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings')
        Step 'cargo test'
        Invoke-Native cargo @('test', '--workspace', '--locked')
    }

    # Keep this PC's paths (and the Windows user name in them) out of the exe: panic messages
    # and debug info otherwise carry the full path of every source file.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
    $remap = @("--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$rustupHome=rustup", "--remap-path-prefix=$Repo=stinkshot", "--remap-path-prefix=$TargetDir=target")
    # This variable replaces the flags in .cargo\config.toml, so repeat the one from there.
    $flags = @('-Ctarget-feature=+crt-static') + $remap
    $sep = [string][char]0x1f
    $env:CARGO_ENCODED_RUSTFLAGS = (@(@($env:CARGO_ENCODED_RUSTFLAGS -split $sep | Where-Object { $_ }) + $flags) -join $sep)

    $artifacts = @()
    foreach ($a in $Arch) {
        $triple = $Triples[$a]
        Step "cargo build --release --target $triple"
        $installed = @(Get-NativeOutput rustup @('target', 'list', '--installed')) | ForEach-Object { "$_".Trim() }
        if ($installed -notcontains $triple) { Fail "Rust target $triple missing: rustup target add $triple" }
        if ($a -eq 'arm64') {
            # ring's build script needs clang for aarch64 Windows; the MSVC ARM64 build tools
            # (VS component Microsoft.VisualStudio.Component.VC.Tools.ARM64) provide the CRT.
            $llvm = Join-Path $env:ProgramFiles 'LLVM\bin'
            if (-not (Get-Command clang -ErrorAction SilentlyContinue) -and (Test-Path $llvm)) { $env:PATH = "$llvm;$env:PATH" }
        }
        Invoke-Native cargo @('build', '--release', '--locked', '-p', 'stinkshot', '--target', $triple)
        $exe = Join-Path $TargetDir "$triple\release\stinkshot.exe"
        $info = (Get-Item -LiteralPath $exe).VersionInfo
        if ($info.ProductVersion -ne $Version) { Fail "exe ProductVersion is '$($info.ProductVersion)', expected $Version" }
        # The remap above must have worked: no trace of this PC's user folder in the exe.
        $exeText = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($exe))
        foreach ($leak in @($env:USERPROFILE, $env:USERPROFILE.Replace('\', '/'), $Repo, $TargetDir) | Select-Object -Unique) {
            if ($leak -and $exeText.IndexOf($leak, [StringComparison]::OrdinalIgnoreCase) -ge 0) { Fail "the exe contains the local path '$leak' (--remap-path-prefix did not apply)" }
        }
        # A clean Windows has no Visual C++ runtime, so the exe must not import it.
        if ($exeText -match '(?i)(vcruntime|msvcp)\d+\w*\.dll') { Fail "the exe needs $($Matches[0]), which a clean Windows does not have (crt-static did not apply)" }
        $exeText = $null

        $stage = Join-Path $OutDir "stage-$a"
        if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
        New-Item -ItemType Directory -Force -Path $stage | Out-Null
        Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'stinkshot.exe')
        Copy-Item -LiteralPath (Join-Path $Repo 'LICENSE') -Destination (Join-Path $stage 'LICENSE.txt')
        Copy-Item -LiteralPath (Join-Path $Repo 'README.md') -Destination (Join-Path $stage 'README.md')
        Invoke-CodeSign @((Join-Path $stage 'stinkshot.exe'))

        Step "portable zip ($a)"
        $zip = Join-Path $OutDir "Stinkshot-$Version-$a-portable.zip"
        if (Test-Path $zip) { Remove-Item -Force $zip }
        Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
        $artifacts += $zip

        Step "installer ($a)"
        $ico = Get-ChildItem -Path (Join-Path $TargetDir "$triple\release\build") -Filter stinkshot.ico -Recurse -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1
        # Without it the installer would silently get Inno's default icon.
        if (-not $ico) { Fail "stinkshot.ico not found under $TargetDir\$triple\release\build (the app's build.rs writes it)." }
        $isccArgs = @('/Q', "/DAppVersion=$Version", "/DArch=$a", "/DStageDir=$stage", "/DOutputDir=$OutDir")
        $isccArgs += "/DIconFile=$($ico.FullName)"
        if ($Sign -eq 'signtool') {
            $st = Find-SignTool
            $isccArgs += "/Ssigntool=`$q$st`$q sign /sha1 $CertThumbprint /fd SHA256 /tr $TimestampUrl /td SHA256 /d `$qStinkshot Setup`$q `$f"
            $isccArgs += '/DSignTool=1'
        }
        $isccArgs += (Join-Path $Repo 'packaging\inno\stinkshot.iss')
        Invoke-Native $isccExe $isccArgs
        $setup = Join-Path $OutDir "Stinkshot-$Version-$a-setup.exe"
        if ($Sign -eq 'signpath') { Invoke-CodeSign @($setup) }
        $artifacts += $setup

        # Smoke-test installer (own AppId, name and shortcut; docs/RELEASING.md step 3). Not a
        # release artifact: never hashed, signed or uploaded.
        Step "smoke-test installer ($a)"
        $testArgs = @('/Q', '/DTestBuild=1', "/DAppVersion=$Version", "/DArch=$a", "/DStageDir=$stage", "/DOutputDir=$(Join-Path $OutDir 'test')")
        $testArgs += "/DIconFile=$($ico.FullName)"
        $testArgs += (Join-Path $Repo 'packaging\inno\stinkshot.iss')
        Invoke-Native $isccExe $testArgs
    }

    # ----------------------------------------------------------------- SBOM
    Step 'SBOM (CycloneDX)'
    $sbomName = "Stinkshot-$Version.cdx"
    $env:SOURCE_DATE_EPOCH = "$(Get-NativeOutput git @('log', '-1', '--format=%ct'))".Trim()
    Invoke-Native $cyclonedxExe @('cyclonedx', '--manifest-path', (Join-Path $Repo 'crates\app\Cargo.toml'), '--format', 'json', '--spec-version', '1.5', '--target', $Triples[$Arch[0]], '--override-filename', $sbomName, '-q')
    $sbomSrc = Join-Path $Repo "crates\app\$sbomName.json"
    $sbom = Join-Path $OutDir "$sbomName.json"
    Move-Item -LiteralPath $sbomSrc -Destination $sbom -Force
    # cargo-cyclonedx writes one file per workspace member; the app's covers the whole tree.
    Get-ChildItem -Path (Join-Path $Repo 'crates') -Filter "$sbomName.json" -Recurse | Remove-Item -Force
    $artifacts += $sbom

    # ------------------------------------------------- checksums + manifest
    Step 'SHA256SUMS'
    $sums = Join-Path $OutDir 'SHA256SUMS'
    $lines = foreach ($f in $artifacts) { "$(Get-Sha256 $f)  $([IO.Path]::GetFileName($f))" }
    Write-TextLf $sums (($lines -join "`n") + "`n")

    Step 'update manifest'
    $files = foreach ($f in $artifacts) {
        [ordered]@{ name = [IO.Path]::GetFileName($f); size = (Get-Item -LiteralPath $f).Length; sha256 = (Get-Sha256 $f) }
    }
    # Clients from 0.1.7 on refuse the manifest after this date (UTC), so a replayed old one
    # cannot hide newer releases for long; older clients ignore the field. Ship a release (or
    # re-sign the manifest, docs/RELEASING.md) before it passes.
    $expires = [DateTime]::UtcNow.AddDays(365).ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture)
    $manifest = [ordered]@{
        schema   = 1
        product  = 'stinkshot'
        version  = $Version
        tag      = $Tag
        released = $today
        expires  = $expires
        page     = "https://stinkshot.com/download"
        commit   = $commit
        files    = @($files)
    }
    $manifestPath = Join-Path $OutDir 'stinkshot-release.json'
    Write-TextLf $manifestPath (($manifest | ConvertTo-Json -Depth 5) + "`n")

    if ($haveKey) {
        Step 'minisign: manifest and SHA256SUMS'
        foreach ($f in @($manifestPath, $sums)) {
            $name = [IO.Path]::GetFileName($f)
            # minisign asks for the key password here if the key has one.
            Invoke-Native $minisignExe @('-S', '-s', $SigningKey, '-m', $f, '-t', "stinkshot $Tag $name")
            # Must verify with the key the app embeds, or every installed copy rejects it.
            Invoke-Native $minisignExe @('-V', '-q', '-p', $PublicKeyFile, '-m', $f)
        }
    }

    # ------------------------------------------------- winget (filled draft)
    $x64Setup = Join-Path $OutDir "Stinkshot-$Version-x64-setup.exe"
    if (Test-Path -LiteralPath $x64Setup) {
        Step 'winget manifest (not submitted)'
        # Templates with explicit placeholders: {{VERSION}}, {{INSTALLER_SHA256}}, {{RELEASE_DATE}}.
        $src = Join-Path $Repo 'packaging\winget\template'
        $dst = Join-Path $OutDir "winget\manifests\s\Stinkshot\Stinkshot\$Version"
        if (Test-Path -LiteralPath $dst) { Remove-Item -Recurse -Force -LiteralPath $dst }
        New-Item -ItemType Directory -Force -Path $dst | Out-Null
        $setupHash = (Get-Sha256 $x64Setup).ToUpperInvariant()
        $templates = @(Get-ChildItem -LiteralPath $src -Filter *.yaml)
        if ($templates.Count -ne 3) { Fail "expected 3 winget templates in $src, found $($templates.Count)." }
        foreach ($y in $templates) {
            $text = (Get-Content -Raw -LiteralPath $y.FullName).Replace('{{VERSION}}', $Version).
                Replace('{{INSTALLER_SHA256}}', $setupHash).Replace('{{RELEASE_DATE}}', $today)
            $text = $text -replace '(?m)^# Template.*\r?\n', ''
            if ($text -match '\{\{[^}]*\}\}') { Fail "winget template $($y.Name) has an unknown placeholder: $($Matches[0])" }
            Write-TextLf (Join-Path $dst $y.Name) $text
        }
    }

    # ------------------------------------------------------- release notes
    $template = Get-Content -Raw (Join-Path $Repo 'packaging\release-notes-template.md')
    $pubKey = (Get-Content -LiteralPath $PublicKeyFile)[1].Trim()
    $notes = $template.Replace('{{VERSION}}', $Version).Replace('{{TAG}}', $Tag).Replace('{{CHANGES}}', $changes).
        Replace('{{SHA256SUMS}}', ((Get-Content -Raw $sums).Trim())).Replace('{{PUBLIC_KEY}}', $pubKey).Replace('{{COMMIT}}', $commit)
    Write-TextLf (Join-Path $OutDir 'RELEASE_NOTES.md') $notes

    foreach ($a in $Arch) { Remove-Item -Recurse -Force (Join-Path $OutDir "stage-$a") }

    # ------------------------------------------------------------ self-check
    # Read back what was written and hash every listed file again, so a file that changed
    # after it was hashed (or a wrong line) never leaves this script.
    Step 'self-check'
    $expected = @($artifacts | ForEach-Object { [IO.Path]::GetFileName($_) } | Sort-Object)
    $sumNames = @()
    foreach ($line in [IO.File]::ReadAllLines($sums)) {
        if (-not $line.Trim()) { continue }
        $sm = [regex]::Match($line, '^([0-9a-f]{64})  (\S.*)$')
        if (-not $sm.Success) { Fail "SHA256SUMS has a malformed line: $line" }
        $p = Join-Path $OutDir $sm.Groups[2].Value
        if (-not (Test-Path -LiteralPath $p)) { Fail "SHA256SUMS lists $($sm.Groups[2].Value), which is not in $OutDir." }
        if ((Get-Sha256 $p) -ne $sm.Groups[1].Value) { Fail "SHA256SUMS does not match $($sm.Groups[2].Value)." }
        $sumNames += $sm.Groups[2].Value
    }
    if (($expected -join '|') -ne (@($sumNames | Sort-Object) -join '|')) { Fail "SHA256SUMS lists [$($sumNames -join ', ')], expected [$($expected -join ', ')]." }

    $checkText = [IO.File]::ReadAllText($manifestPath)
    $check = $checkText | ConvertFrom-Json
    # "released" is matched as text: PowerShell 7 may turn date strings into DateTime.
    if ($check.version -ne $Version -or $check.tag -ne $Tag -or $check.commit -ne $commit -or $checkText -notmatch ('"released":\s*"' + $today + '"')) {
        Fail 'stinkshot-release.json does not carry this version, tag, commit and date.'
    }
    if ($checkText -notmatch ('"expires":\s*"' + $expires + '"')) { Fail 'stinkshot-release.json does not carry its expiry date.' }
    $manifestNames = @()
    foreach ($entry in @($check.files)) {
        $p = Join-Path $OutDir $entry.name
        if (-not (Test-Path -LiteralPath $p)) { Fail "stinkshot-release.json lists $($entry.name), which is not in $OutDir." }
        if ((Get-Item -LiteralPath $p).Length -ne [int64]$entry.size) { Fail "stinkshot-release.json has the wrong size for $($entry.name)." }
        if ((Get-Sha256 $p) -ne $entry.sha256) { Fail "stinkshot-release.json has the wrong SHA-256 for $($entry.name)." }
        $manifestNames += $entry.name
    }
    if (($expected -join '|') -ne (@($manifestNames | Sort-Object) -join '|')) { Fail "stinkshot-release.json lists [$($manifestNames -join ', ')], expected [$($expected -join ', ')]." }

    if ($haveKey) {
        foreach ($f in @($manifestPath, $sums)) {
            if (-not (Test-Path -LiteralPath "$f.minisig")) { Fail "$([IO.Path]::GetFileName($f)).minisig is missing." }
            Invoke-Native $minisignExe @('-V', '-q', '-p', $PublicKeyFile, '-m', $f)
        }
    } else {
        # A stale signature from an earlier run must not sit beside unsigned files.
        foreach ($f in @($manifestPath, $sums)) { if (Test-Path -LiteralPath "$f.minisig") { Remove-Item -Force -LiteralPath "$f.minisig" } }
    }

    if (Test-Path -LiteralPath $x64Setup) {
        $wingetInstaller = Join-Path $OutDir "winget\manifests\s\Stinkshot\Stinkshot\$Version\Stinkshot.Stinkshot.installer.yaml"
        $wingetText = [IO.File]::ReadAllText($wingetInstaller)
        if ($wingetText -notmatch "(?m)^\s*InstallerSha256: $((Get-Sha256 $x64Setup).ToUpperInvariant())\s*$") { Fail 'the winget manifest does not carry the setup hash.' }
        if ($wingetText -notmatch "(?m)^PackageVersion: $([regex]::Escape($Version))\s*$") { Fail 'the winget manifest does not carry the version.' }
        if ($wingetText -notmatch "(?m)^\s*InstallerUrl: https://stinkshot\.com/download/Stinkshot-$([regex]::Escape($Version))-x64-setup\.exe\s*$") { Fail 'the winget manifest does not point at this setup file.' }
    }

    # ------------------------------------------- site media + Store screenshots
    # The app's own UI from this commit, rendered offscreen (debug harness build). Staged
    # only: the site's update-site.ps1 publishes it with the downloads.
    if ($SkipMedia) {
        Write-Warning '-SkipMedia: site media and Store screenshots not rendered. update-site.ps1 needs them (or its -SkipMedia).'
    } elseif ($AllowDirty) {
        Write-Host 'Dry run: site media not rendered (scripts/site-media.ps1 -Ref HEAD -ShotsOnly tries the screenshots).'
    } else {
        Step 'site media and Store screenshots (scripts/site-media.ps1)'
        $env:CARGO_ENCODED_RUSTFLAGS = $savedEnv['CARGO_ENCODED_RUSTFLAGS']
        $mediaJobs = if ($Jobs -gt 0) { $Jobs } else { 2 }
        $ps = (Get-Process -Id $PID).Path
        Invoke-Native $ps @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'site-media.ps1'),
            '-Version', $Version, '-Ref', $commit, '-Jobs', "$mediaJobs")
        # The Spanish Store set: same harness build, Store stills only.
        Invoke-Native $ps @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'site-media.ps1'),
            '-Version', $Version, '-Ref', $commit, '-Jobs', "$mediaJobs", '-StoreOnly', '-Lang', 'es')
    }

    Step 'done'
    Get-ChildItem -LiteralPath $OutDir | Select-Object Name, Length | Format-Table -AutoSize | Out-String | Write-Host
    if ($Sign -eq 'none') { Write-Host 'Artifacts are not Authenticode-signed (-Sign none).' }
    if ($AllowDirty) {
        Write-Host "Dry run (-AllowDirty): nothing in $OutDir is signed. Do not publish it." -ForegroundColor Yellow
    } else {
        Write-Host 'Next steps (docs/RELEASING.md):'
        Write-Host "  1. Smoke test:  powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1 -DistDir `"$OutDir`" -TargetDir `"$TargetDir`""
        Write-Host "  2. Tag $commit as $Tag and push the branch and the tag."
        Write-Host "  3. Look at the staged media (stinkshot-site\media-staging), dist\store\listing and listing-es. Site: in the stinkshot-site repo, tools/update-site.ps1 -DistDir `"$OutDir`" (dry run), then again with -Apply."
        Write-Host '  4. Run the checks in the site''s DEPLOY.md (step 4).'
        Write-Host "  5. Forgejo release:  powershell -ExecutionPolicy Bypass -File scripts/publish-forgejo.ps1 -Version $Version -DistDir `"$OutDir`""
        Write-Host "  6. GitHub release on the mirror: gh release create $Tag (docs/RELEASING.md, step 8)."
        Write-Host "  7. winget: submit $OutDir\winget\manifests\s\Stinkshot\Stinkshot\$Version once the setup URL downloads."
    }
}
finally {
    if ($script:StepName -and $script:StepName -ne 'done') {
        [void]$script:StepTimes.Add([pscustomobject]@{ Step = "$($script:StepName) (stopped)"; Seconds = [math]::Round($script:StepClock.Elapsed.TotalSeconds, 1) })
    }
    if ($script:StepTimes.Count) { $script:StepTimes | Format-Table -AutoSize | Out-String | Write-Host }
    foreach ($n in $savedEnv.Keys) { [Environment]::SetEnvironmentVariable($n, $savedEnv[$n]) }
    Pop-Location
}

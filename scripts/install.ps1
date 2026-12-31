# Install the `forge` binary from a GitHub release, on Windows.
#
#   irm https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.ps1 | iex
#
# Options (environment variables):
#   FORGE_VERSION      tag to install, e.g. v0.1.2 (default: latest release)
#   FORGE_INSTALL_DIR  where to put forge.exe (default: %LOCALAPPDATA%\Programs\forge)
#   FORGE_TARGET       build to fetch instead of the detected one
#   FORGE_RELEASE_URL  base URL holding forge-<target>.zip (for testing; file:// and paths work)
#
# Same trust model as install.sh: HTTPS from GitHub plus a sha256 published next
# to the zip. That catches a corrupted download, NOT a compromised release.
# Production installers sign releases (Authenticode on Windows).

$ErrorActionPreference = 'Stop'
# Windows PowerShell draws a slow progress bar for downloads, and emits it as
# XML when run non-interactively. Neither is wanted.
$ProgressPreference = 'SilentlyContinue'
$Repo = 'adeshboudh/forge-agent'

function Fail($message) {
    [Console]::Error.WriteLine("forge install: $message")
    exit 1
}

if (-not [Environment]::Is64BitOperatingSystem) { Fail 'a 64-bit Windows is required' }
# PROCESSOR_ARCHITECTURE is the machine's CPU as this process sees it: ARM64 on
# an ARM PC (a 32-bit-ARM or x86 PowerShell would say otherwise, but a 64-bit
# Windows has just been checked for).
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
switch ($arch) {
    'AMD64' { $target = 'x86_64-pc-windows-msvc' }
    'ARM64' { $target = 'aarch64-pc-windows-msvc' }
    default { Fail "unsupported CPU '$arch'" }
}
if ($env:FORGE_TARGET) { $target = $env:FORGE_TARGET }

if ($env:FORGE_RELEASE_URL) { $base = $env:FORGE_RELEASE_URL.TrimEnd('/') }
elseif ($env:FORGE_VERSION) { $base = "https://github.com/$Repo/releases/download/$($env:FORGE_VERSION)" }
else { $base = "https://github.com/$Repo/releases/latest/download" }

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("forge-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $name = "forge-$target.zip"
    $zip = Join-Path $tmp $name
    $sum = "$zip.sha256"
    Write-Host "downloading $base/$name"
    # curl.exe, part of Windows 10 since 1803, before Invoke-WebRequest. GitHub's
    # download host has four addresses. When the first does not answer, .NET waits
    # out the TCP timeout (21 s) before it tries the next; curl does not. And curl
    # draws a bar. If it is missing or fails (a proxy it was not told about, say),
    # Invoke-WebRequest has a go and reports the error.
    # Neither reads plain paths, which the tests use.
    $curl = Get-Command curl.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    function Get-Release($from, $to, [switch]$Bar) {
        if ($from -notmatch '^https?://') {
            Copy-Item -LiteralPath ($from -replace '^file:///?', '') -Destination $to
            return
        }
        if ($curl) {
            # A bar for a person to watch; quiet in a pipe or a log.
            $show = if ($Bar -and -not [Console]::IsErrorRedirected) { '--progress-bar' } else { '-s' }
            & $curl.Source -fL $show -o $to $from
            if ($LASTEXITCODE -eq 0) { return }
        }
        Invoke-WebRequest -UseBasicParsing -Uri $from -OutFile $to
    }
    try {
        Get-Release "$base/$name" $zip -Bar
        Get-Release "$base/$name.sha256" $sum
    } catch {
        Fail "download failed (is there a release for ${target}?): $($_.Exception.Message)"
    }

    $want = ((Get-Content -Raw $sum).Trim() -split '\s+')[0].ToLower()
    $got = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
    if ($want -ne $got) { Fail "checksum mismatch (wanted $want, got $got). Nothing was installed." }

    $out = Join-Path $tmp 'out'
    Expand-Archive -Path $zip -DestinationPath $out
    $exe = Join-Path $out 'forge.exe'
    if (-not (Test-Path $exe)) { Fail "the archive has no 'forge.exe'" }

    if ($env:FORGE_INSTALL_DIR) { $dir = $env:FORGE_INSTALL_DIR }
    else { $dir = Join-Path $env:LOCALAPPDATA 'Programs\forge' }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $dest = Join-Path $dir 'forge.exe'
    $old = Join-Path $dir 'forge.exe.old'

    # A running forge.exe cannot be overwritten, but it can be renamed. So move
    # the old one aside, put the new one in its place, and let the next install
    # delete what was moved. This is what makes `forge update` work from inside
    # forge itself.
    Remove-Item -Force -ErrorAction SilentlyContinue $old
    if (Test-Path $dest) { Move-Item -Force $dest $old }
    Copy-Item -Force $exe $dest

    Write-Host "installed $dest"

    # Put the folder on the user's PATH, once, without touching the machine's.
    # Read and written through the registry, not [Environment], so entries such
    # as %USERPROFILE%\bin stay unexpanded and stay expandable.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $userPath = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $entries = @(($userPath -split ';') | Where-Object { $_ })
        if ($entries -notcontains $dir) {
            $key.SetValue('Path', (($entries + $dir) -join ';'), 'ExpandString')
            # Tell running programs (Explorer, new terminals) to re-read it.
            Add-Type -Namespace Forge -Name Env -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Auto)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr h, uint m, System.UIntPtr w, string l, uint f, uint t, out System.UIntPtr r);
'@
            $result = [UIntPtr]::Zero
            [void][Forge.Env]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, 'Environment', 2, 2000, [ref]$result)
            Write-Host "added $dir to your PATH. Open a new terminal to use forge."
        }
    } finally { $key.Close() }
    # ASCII on purpose: a script has no way to know the console can draw more.
    Write-Host "`n \`n  \    *`n  /`n /    ___   forge`n"
    Write-Host 'next: run `forge`, then type /connect to add a provider key.'
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
}

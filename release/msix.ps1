# msix.ps1: pack the MSIX on Windows from the layout release/build-windows.sh wrote, check it, and prove it installs, as
# the release workflow's build-msix job runs it (windows-2025, which carries the Windows SDK). release/README.md, section Windows.
#
#   pwsh release/msix.ps1 -Layout DIR -Out FILE.msix [-WingetDir DIR]
#   pwsh release/msix.ps1 -WingetDir DIR        winget validate only: a release without an MSIX (release/channels.ts
#                                               msix-plan said skip, so build-windows wrote no layout)
#
# 1. makeappx pack: the SDK validates AppxManifest.xml against its schema while packing, so a bad manifest fails here.
# 2. makeappx unpack of the result, compared file by file with the layout (what the Store receives is what was built).
# 3. A test install: a COPY of the package is signed with a throwaway certificate whose subject is the manifest's
#    Publisher (trusted for this runner only), installed with Add-AppxPackage, its executable started once through the
#    package's alias with `version`, and removed. The release asset stays unsigned: the Microsoft Store signs it.
# 4. With -WingetDir: `winget validate` on the rendered winget manifests.
# Exit 0 only when every step passed.
param(
  [string]$Layout = "",
  [string]$Out = "",
  [string]$WingetDir = ""
)
$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

function Find-SdkTool([string]$name) {
  $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
  $hit = Get-ChildItem -Path $kits -Filter $name -Recurse -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending | Select-Object -First 1
  if (-not $hit) { throw "$name not found under $kits (the Windows SDK)" }
  return $hit.FullName
}
function Invoke-Checked([string]$exe, [string[]]$arguments) {
  & $exe @arguments
  if ($LASTEXITCODE -ne 0) { throw "$([IO.Path]::GetFileName($exe)) exited $LASTEXITCODE" }
}

if (($Layout -eq "") -ne ($Out -eq "")) { throw "pass -Layout and -Out together, or neither (winget validate only)" }
if ($Layout -eq "" -and $WingetDir -eq "") { throw "nothing to do: pass -Layout and -Out, -WingetDir, or both" }
if ($Layout) {
  $makeappx = Find-SdkTool "makeappx.exe"
  $signtool = Find-SdkTool "signtool.exe"
  $Out = [IO.Path]::GetFullPath($Out)
  $Layout = [IO.Path]::GetFullPath($Layout)

  # 1. Pack (validates the manifest).
  Invoke-Checked $makeappx @("pack", "/d", $Layout, "/p", $Out, "/o")
  Write-Host "msix.ps1: packed $Out ($((Get-Item $Out).Length) bytes)"

  # 2. Unpack and compare with the layout.
  $unpacked = Join-Path $env:RUNNER_TEMP "msix-unpacked"
  if (Test-Path $unpacked) { Remove-Item -Recurse -Force $unpacked }
  Invoke-Checked $makeappx @("unpack", "/p", $Out, "/d", $unpacked, "/o")
  foreach ($f in Get-ChildItem -Path $Layout -Recurse -File) {
    $rel = $f.FullName.Substring($Layout.Length).TrimStart('\')
    $other = Join-Path $unpacked $rel
    if (-not (Test-Path $other)) { throw "the package lacks $rel" }
    if ((Get-FileHash $f.FullName).Hash -ne (Get-FileHash $other).Hash) { throw "$rel differs inside the package" }
  }
  Write-Host "msix.ps1: the package holds exactly the layout's files"

  # 3. Test install from a signed copy.
  [xml]$manifest = Get-Content (Join-Path $Layout "AppxManifest.xml")
  $publisher = $manifest.Package.Identity.Publisher
  $name = $manifest.Package.Identity.Name
  $exeName = $manifest.Package.Applications.Application.Executable
  $cert = New-SelfSignedCertificate -Type Custom -Subject $publisher -KeyUsage DigitalSignature -FriendlyName "msix test install (throwaway)" `
    -CertStoreLocation "Cert:\CurrentUser\My" -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
  $pfx = Join-Path $env:RUNNER_TEMP "msix-test.pfx"
  $password = ConvertTo-SecureString -String ([guid]::NewGuid().ToString()) -Force -AsPlainText
  Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $password | Out-Null
  Import-PfxCertificate -FilePath $pfx -CertStoreLocation "Cert:\LocalMachine\TrustedPeople" -Password $password | Out-Null
  $copy = Join-Path $env:RUNNER_TEMP "msix-test-signed.msix"
  Copy-Item $Out $copy -Force
  $plain = [Runtime.InteropServices.Marshal]::PtrToStringAuto([Runtime.InteropServices.Marshal]::SecureStringToBSTR($password))
  Invoke-Checked $signtool @("sign", "/fd", "SHA256", "/f", $pfx, "/p", $plain, $copy)
  Add-AppxPackage -Path $copy
  $pkg = Get-AppxPackage -Name $name
  if (-not $pkg) { throw "Add-AppxPackage reported success but $name is not installed" }
  Write-Host "msix.ps1: installed $($pkg.PackageFullName)"
  $alias = Join-Path $env:LOCALAPPDATA "Microsoft\WindowsApps\$exeName"
  $started = & $alias version 2>&1
  if ($LASTEXITCODE -ne 0) { throw "$exeName version exited $LASTEXITCODE inside the package: $started" }
  Write-Host "msix.ps1: $exeName version -> $started"
  Remove-AppxPackage -Package $pkg.PackageFullName
  Remove-Item -Path "Cert:\LocalMachine\TrustedPeople\$($cert.Thumbprint)", "Cert:\CurrentUser\My\$($cert.Thumbprint)" -ErrorAction SilentlyContinue
  Remove-Item $copy, $pfx -Force
} else {
  Write-Host "msix.ps1: no layout, so no MSIX this release; winget validate only"
}

# 4. winget's own validation of the rendered manifests.
if ($WingetDir) {
  if (-not (Get-Command winget -ErrorAction SilentlyContinue)) { throw "winget is not installed on this runner" }
  Write-Host "msix.ps1: winget $(winget --version)"
  $report = winget validate --manifest $WingetDir --disable-interactivity 2>&1 | Out-String
  $code = $LASTEXITCODE
  Write-Host $report
  # 0x8A150028 is winget's "Manifest validation succeeded with warnings". The one warning accepted is the schema header's
  # URL, which a winget older than the manifest's schema version cannot match (it compares with the newest schema it
  # ships; the first dry run, 2026-12-01: the header equals the 1.12.0 schema's own $id). Any other warning fails.
  $warnings = @($report -split "`n" | Where-Object { $_ -match '^Manifest Warning:' })
  $other = @($warnings | Where-Object { $_ -notmatch 'schema header URL does not match the expected pattern' })
  if ($code -eq 0) { Write-Host "msix.ps1: winget validate passed" }
  elseif ($code -eq -1978335192 -and $other.Count -eq 0) { Write-Host "msix.ps1: winget validate passed (only the schema-header warning of an older winget)" }
  else { throw "winget validate exited $code" }
}
Write-Host "msix.ps1: every check passed"

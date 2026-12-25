# Build from the unpacked x64 release ZIP with WiX 4 on PATH.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Payload,
    [string]$OutputDir = 'target/package'
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$payloadDir = (Resolve-Path -LiteralPath $Payload).Path
foreach ($exe in 'notetaker-app.exe', 'notetaker.exe', 'notetaker-asr.exe') {
    if (!(Test-Path -LiteralPath (Join-Path $payloadDir $exe) -PathType Leaf)) {
        throw "Missing $exe in $payloadDir"
    }
}
$versionText = & (Join-Path $payloadDir 'notetaker.exe') --version
if ($LASTEXITCODE -ne 0 -or $versionText -notmatch '^notetaker(?:-cli)? (\d+\.\d+\.\d+)$') {
    throw "Expected a stable notetaker release, got $versionText"
}
$version = $Matches[1]
$output = New-Item -ItemType Directory -Force -Path $OutputDir
$msi = Join-Path $output.FullName 'Notetaker-Org.msi'
$source = Join-Path $PSScriptRoot '../packaging/windows/msi/notetaker.wxs'
$temp = New-Item -ItemType Directory -Path (Join-Path $output.FullName ([guid]::NewGuid().ToString()))
try {
    $options = @('build', $source, '-arch', 'x64', '-d', "Version=$version",
        '-d', "Payload=$payloadDir", '-I', $temp.FullName, '-o', $msi)
    if (Test-Path -LiteralPath (Join-Path $payloadDir 'notetaker-embed.exe') -PathType Leaf) {
        $options += @('-d', 'Embed=1')
    }
    # Preserve runtime DLLs and notices from the trusted release payload.
    $extras = Get-ChildItem -LiteralPath $payloadDir -File | Where-Object {
        $_.Name -match '^(?:[a-z0-9_.-]+\.dll|notetaker-asr-gpu\.exe|LICENSE-(MIT|APACHE)|THIRD-PARTY-NOTICES\.md)$'
    }
    $include = @('<Include xmlns="http://wixtoolset.org/schemas/v4/wxs">')
    foreach ($file in $extras) {
        $include += '<Component Guid="*"><File KeyPath="yes" Source="$(var.Payload)\' + $file.Name + '" /></Component>'
    }
    $include += '</Include>'
    $include | Set-Content -Encoding utf8 (Join-Path $temp.FullName 'extras.wxi')
    & wix @options
    if ($LASTEXITCODE -ne 0) { throw "WiX build failed ($LASTEXITCODE)" }
    Get-FileHash -Algorithm SHA256 -LiteralPath $msi
} finally {
    Remove-Item -LiteralPath $temp.FullName -Recurse -Force
}

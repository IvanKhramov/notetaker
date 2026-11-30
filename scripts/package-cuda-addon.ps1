# Package the CUDA worker and the app-local runtimes for its separate release.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$stage = (Resolve-Path 'target/cuda-addon').Path
$scratch = New-Item -ItemType Directory (Join-Path $env:RUNNER_TEMP 'cuda-redist')
$cuda = 'https://developer.download.nvidia.com/compute/cuda/redist'
$cudnn = 'https://developer.download.nvidia.com/compute/cudnn/redist'

function Add-Redist($component, $url, $sha, $files) {
    $archive = Join-Path $scratch.FullName ($url.Split('/')[-1])
    & curl.exe -fsSL --retry 5 -o $archive $url
    if ($LASTEXITCODE -ne 0) { throw "Download failed for $component" }
    if ((Get-FileHash $archive -Algorithm SHA256).Hash -ne $sha) {
        throw "SHA-256 mismatch for $component"
    }
    $directory = [IO.Path]::GetFileNameWithoutExtension($archive)
    $entries = @($files) + @('LICENSE')
    & tar.exe -xf $archive -C $scratch.FullName @($entries | ForEach-Object { "$directory/$_" })
    if ($LASTEXITCODE -ne 0) { throw "Extraction failed for $component" }
    foreach ($file in $files) {
        Copy-Item (Join-Path $scratch.FullName "$directory/$file") $stage
    }
    Copy-Item (Join-Path $scratch.FullName "$directory/LICENSE") (Join-Path $stage "LICENSE-NVIDIA-$component.txt")
    Remove-Item $archive
    Remove-Item -Recurse (Join-Path $scratch.FullName $directory)
}

Add-Redist 'cudart' "$cuda/cuda_cudart/windows-x86_64/cuda_cudart-windows-x86_64-13.0.48-archive.zip" `
    '82fb29001895810ce02e88b180cbaa90607b852a7f67a63f18f202079eaa2966' @('bin/x64/cudart64_13.dll')
Add-Redist 'cublas' "$cuda/libcublas/windows-x86_64/libcublas-windows-x86_64-13.0.0.19-archive.zip" `
    'c8fb12715b9639f51983315cc4b195e272128c675aa3766b13c4f470b892e6c8' @('bin/x64/cublas64_13.dll', 'bin/x64/cublasLt64_13.dll')
Add-Redist 'cufft' "$cuda/libcufft/windows-x86_64/libcufft-windows-x86_64-12.0.0.15-archive.zip" `
    '4f0e0c019e1b53166bdeaf52c91c333450ae9dd05fbadc77cffb70a702501b67' @('bin/x64/cufft64_12.dll')
Add-Redist 'cudnn' "$cudnn/cudnn/windows-x86_64/cudnn-windows-x86_64-9.15.1.9_cuda13-archive.zip" `
    '2a5d0b6dbde011f406b501fa66eecab7dd84543c499cd4b4a1599ce680b4911d' @(
        'bin/cudnn64_9.dll', 'bin/cudnn_adv64_9.dll', 'bin/cudnn_cnn64_9.dll',
        'bin/cudnn_engines_precompiled64_9.dll', 'bin/cudnn_engines_runtime_compiled64_9.dll',
        'bin/cudnn_graph64_9.dll', 'bin/cudnn_heuristic64_9.dll', 'bin/cudnn_ops64_9.dll'
    )

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$installations = @(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath)
if ($LASTEXITCODE -ne 0 -or $installations.Count -ne 1) { throw 'Could not locate Visual Studio with MSVC' }
$vs = $installations[0]
$tools = @(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC/Tools/MSVC/**/bin/Hostx64/x64/dumpbin.exe')
if ($LASTEXITCODE -ne 0 -or $tools.Count -eq 0) { throw 'Could not locate dumpbin' }
$dumpbin = $tools[0]
$crt = @('MSVCP140.dll', 'MSVCP140_1.dll', 'VCRUNTIME140.dll', 'VCRUNTIME140_1.dll')

# The PE linker version is the MSVC toolset floor for binaries importing v14 CRT.
$minimum = [version]'14.0'
$required = @()
foreach ($file in Get-ChildItem $stage -File | Where-Object Extension -in '.dll', '.exe') {
    $imports = & $dumpbin /nologo /dependents $file.FullName
    if ($LASTEXITCODE -ne 0) { throw "Could not audit imports of $($file.Name)" }
    $dependencies = @($imports | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[\w.-]+\.dll$' })
    $vcImports = @($dependencies | Where-Object { $_ -match '^(msvcp|vcruntime)' })
    foreach ($dependency in $vcImports) {
        if ($crt -notcontains $dependency) { throw "Unexpected VC++ import: $dependency" }
        $required += $dependency
    }
    foreach ($dependency in $dependencies | Where-Object { $_ -match '^(cu(?:dart|blas|dnn|fft)|nvrtc|onnxruntime|sherpa-onnx)' }) {
        if (-not (Test-Path (Join-Path $stage $dependency) -PathType Leaf)) {
            throw "Missing dependency $dependency imported by $($file.Name)"
        }
    }
    if ($vcImports.Count -gt 0) {
        $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($file.FullName))
        try {
            $reader.BaseStream.Position = 0x3c
            $reader.BaseStream.Position = $reader.ReadUInt32() + 26
            $linker = [version]::new($reader.ReadByte(), $reader.ReadByte())
        } finally { $reader.Dispose() }
        if ($linker -gt $minimum) { $minimum = $linker }
    }
}
foreach ($dll in $crt) {
    if ($required -notcontains $dll) { throw "No addon binary imports $dll" }
}

$redist = Get-ChildItem (Join-Path $vs 'VC/Redist/MSVC') -Directory |
    Where-Object { $_.Name -match '^\d+\.\d+\.\d+$' } |
    Sort-Object { [version]$_.Name } -Descending |
    ForEach-Object { Get-ChildItem (Join-Path $_.FullName 'x64') -Directory -Filter 'Microsoft.VC14*.CRT' } |
    Select-Object -First 1
if (-not $redist) { throw 'No x64 Visual Studio REDIST CRT directory found' }
$version = [version]$redist.Parent.Parent.Name
if ($version -lt $minimum) { throw "Visual C++ REDIST $version is older than required toolset $minimum" }
Write-Output "App-local Visual C++ REDIST: $version (required toolset: $minimum)"
foreach ($dll in $crt) {
    Copy-Item (Join-Path $redist.FullName $dll) $stage
}
@{ version = 'cuda13-v1'; onnxruntime = '1.28.2'; msvc_redist = "$version" } |
    ConvertTo-Json | Set-Content -Encoding utf8 (Join-Path $stage 'manifest.json')
Copy-Item LICENSE-MIT, LICENSE-APACHE, THIRD-PARTY-NOTICES.md $stage

$out = New-Item -ItemType Directory 'target/cuda-release'
$name = 'notetaker-gpu-addon-windows-x64-cuda13-v1.zip'
$zip = Join-Path $out.FullName $name
$archive = [IO.Compression.ZipFile]::Open($zip, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($file in Get-ChildItem $stage -File | Sort-Object Name) {
        $entry = $archive.CreateEntry($file.Name, [IO.Compression.CompressionLevel]::Optimal)
        $entry.LastWriteTime = [DateTimeOffset]::new(2000, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
        $source = $file.OpenRead()
        try {
            $destination = $entry.Open()
            try { $source.CopyTo($destination) } finally { $destination.Dispose() }
        } finally { $source.Dispose() }
    }
} finally { $archive.Dispose() }
$size = (Get-Item $zip).Length
if ($size -ge 2GB) { throw "CUDA addon is too large for GitHub Releases: $size bytes" }
$sha = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
"$sha  $name" | Set-Content -Encoding ascii "$zip.sha256"
"$size" | Set-Content -Encoding ascii "$zip.size"
Write-Output "CUDA addon: $size bytes, SHA-256 $sha"

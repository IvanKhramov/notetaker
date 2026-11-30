# Keep build-script DLL copies out of the portable Windows build directory.
param([switch]$Test)
$ErrorActionPreference = 'Stop'
$env:CARGO_TARGET_DIR = 'target/cuda-worker'

function Copy-LoaderDlls([string]$Directory) {
    foreach ($dll in 'onnxruntime.dll', 'sherpa-onnx-c-api.dll') {
        Copy-Item (Join-Path $env:SHERPA_ONNX_LIB_DIR $dll) $Directory
    }
}

if ($Test) {
    $messages = @(cargo test --locked --release -p notetaker-asr-worker --no-default-features --features cuda --bin notetaker-asr --no-run --message-format=json)
    if ($LASTEXITCODE -ne 0) {
        $messages | Write-Output
        throw 'CUDA worker test build failed'
    }
    $executables = @($messages | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'notetaker-asr' -and
          $_.target.kind -contains 'bin' -and $_.profile.test -and $_.executable
    } | ForEach-Object { $_.executable })
    if ($executables.Count -ne 1) { throw 'Expected one CUDA worker test executable from Cargo' }
    $exe = $executables[0]
    Copy-LoaderDlls (Split-Path -Parent $exe)
    & $exe
    if ($LASTEXITCODE -ne 0) { throw 'CUDA worker tests failed' }
}
cargo build --locked --release -p notetaker-asr-worker --no-default-features --features cuda
if ($LASTEXITCODE -ne 0) { throw 'Could not build the Windows CUDA worker' }
# rust-cache prunes profile files while retaining build-script fingerprints.
# Install the loader dependencies even when the sherpa build script is fresh.
Copy-LoaderDlls (Join-Path $env:CARGO_TARGET_DIR 'release')

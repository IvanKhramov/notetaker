# The portable release must never claim DirectML is available.
[CmdletBinding()]
param(
    [string]$Binary = 'target/release/notetaker-asr.exe',
    [string]$GpuBinary = 'target/cuda-worker/release/notetaker-asr.exe'
)
$ErrorActionPreference = 'Stop'
& $Binary check-provider cpu
if ($LASTEXITCODE -ne 0) { throw 'CPU ASR provider is unavailable' }
# Native stderr can become ErrorRecord under Windows PowerShell.
$output = & $Binary check-provider directml 2>&1 | Out-String
if ($LASTEXITCODE -eq 0 -or $output -notmatch 'недоступно в этой сборке') {
    throw "Portable ASR must explicitly reject DirectML: $output"
}
$output = & $Binary check-provider cuda 2>&1 | Out-String
if ($LASTEXITCODE -eq 0 -or $output -notmatch 'CUDA requires the cuda Cargo feature') {
    throw "Portable ASR must explicitly reject CUDA: $output"
}
# The isolated build directory has the SDK DLLs beside the CUDA executable.
$output = & $GpuBinary check-provider cpu 2>&1 | Out-String
$code = $LASTEXITCODE
if ($code -ne 0 -or $output.Trim() -cne 'cpu') {
    $dlls = @(Get-ChildItem (Split-Path -Parent $GpuBinary) -Filter '*.dll' -File | ForEach-Object Name)
    $exitStatus = '{0} (0x{0:X8})' -f $code
    throw "Bundled CUDA worker failed to start (exit $exitStatus). Adjacent DLLs: [$($dlls -join ', ')]. Worker output: $output"
}
Write-Output $output.Trim()
exit 0

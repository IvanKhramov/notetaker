# Generate the SDK's missing MSVC import library from its pinned DLL.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$dll = Join-Path $env:SHERPA_ONNX_LIB_DIR 'onnxruntime.dll'
$importLib = Join-Path $env:SHERPA_ONNX_LIB_DIR 'onnxruntime.lib'
if (Test-Path $importLib -PathType Leaf) { exit 0 }

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$tools = @(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC/Tools/MSVC/**/bin/Hostx64/x64/dumpbin.exe')
if ($LASTEXITCODE -ne 0 -or $tools.Count -eq 0) { throw 'MSVC x64 dumpbin is required' }
$dumpbin = $tools[0]
$lib = Join-Path (Split-Path $dumpbin -Parent) 'lib.exe'
$exports = & $dumpbin /nologo /exports $dll
if ($LASTEXITCODE -ne 0) { throw "dumpbin failed for $dll" }

$names = @(foreach ($line in $exports) {
    if ($line -match '^\s*\d+\s+[0-9A-F]+\s+[0-9A-F]{8}\s+(\S+)') { $Matches[1] }
})
if ($names -cnotcontains 'OrtGetApiBase') { throw "OrtGetApiBase export missing from $dll" }

$definition = Join-Path $env:RUNNER_TEMP 'onnxruntime.def'
@('LIBRARY onnxruntime.dll', 'EXPORTS') + $names | Set-Content -Encoding ascii $definition
& $lib /nologo "/def:$definition" /machine:x64 "/out:$importLib"
if ($LASTEXITCODE -ne 0 -or -not (Test-Path $importLib -PathType Leaf)) {
    throw "lib.exe failed to create $importLib"
}

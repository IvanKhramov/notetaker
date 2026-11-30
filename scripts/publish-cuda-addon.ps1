param([switch]$VerifyOnly)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$source = Get-Content -Raw 'crates/asr-worker/src/gpu_addon.rs'
if ($source -notmatch 'releases/download/(gpu-addon-[^/"]+)/') { throw 'Missing CUDA addon URL pin' }
$tag = $Matches[1]
if (-not $VerifyOnly -and $tag -cne $env:GITHUB_REF_NAME) { throw "Tag $env:GITHUB_REF_NAME does not match pinned tag $tag" }
if ($source -notmatch 'const ARCHIVE: &str = "([^"]+)";') { throw 'Missing CUDA addon filename pin' }
$name = $Matches[1]
if ($source -notmatch 'const SIZE: u64 = ([0-9_]+);') { throw 'Missing CUDA addon size pin' }
$size = [long]$Matches[1].Replace('_', '')
if ($source -notmatch 'const SHA256: &str\s*=\s*"([0-9a-f]{64})";') { throw 'Missing CUDA addon SHA-256 pin' }
$sha = $Matches[1]
$zip = Join-Path 'target/cuda-release' $name
if ((Get-Item $zip).Length -ne $size -or (Get-FileHash $zip -Algorithm SHA256).Hash -ne $sha) {
    throw "Built CUDA addon does not match the application pin ($size bytes, SHA-256 $sha)"
}
Write-Output "Verified CUDA runtime pin: $size bytes, SHA-256 $sha"
if ($VerifyOnly) { return }
& gh release create $tag $zip --verify-tag --latest=false --title "Notetaker CUDA runtime $tag" --notes "Native runtime DLLs for the separately bundled Notetaker CUDA worker."
if ($LASTEXITCODE -ne 0) { throw "Could not publish CUDA addon $tag" }

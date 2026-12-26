param(
    [Parameter(Mandatory = $true)][string]$TargetTriple,
    # GPU flavor of this build: cpu (standard), nvidia, vulkan or adreno.
    [string]$Flavor = 'cpu'
)

$ErrorActionPreference = 'Stop'
$sevenZip = Get-Command 7z.exe -ErrorAction SilentlyContinue
$sevenZipPath = if ($sevenZip) { $sevenZip.Source } else { Join-Path $env:ProgramFiles '7-Zip\7z.exe' }
if (-not (Test-Path -LiteralPath $sevenZipPath)) {
    throw '7-Zip is required to inspect the NSIS installer payload.'
}

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'src-tauri/target' }
$setupDir = Join-Path $targetDir "$TargetTriple/release/bundle/nsis"
$installers = @(Get-ChildItem -LiteralPath $setupDir -Filter '*.exe' -File)
if ($installers.Count -ne 1) {
    throw "Expected one NSIS installer in $setupDir, found $($installers.Count)."
}

$portable = 'dist-windows-portable/taurscribe-portable.zip'
if (-not (Test-Path -LiteralPath $portable)) {
    throw "Portable archive missing: $portable"
}

$required = @('taurscribe.exe', 'llama.dll', 'ggml.dll', 'ggml-base.dll', 'ggml-cpu.dll')
# The NVIDIA build carries Vulkan too (integrated GPUs, CUDA-vs-Vulkan choice).
if ($Flavor -eq 'nvidia') { $required += @('ggml-cuda.dll', 'ggml-vulkan.dll') }
if ($Flavor -eq 'vulkan') { $required += @('ggml-vulkan.dll') }
if ($Flavor -eq 'adreno') { $required += @('ggml-opencl.dll') }
foreach ($artifact in @($installers[0].FullName, $portable)) {
    $listing = & $sevenZipPath l -slt $artifact
    if ($LASTEXITCODE -ne 0) {
        throw "Could not inspect $artifact with 7-Zip."
    }
    $names = @($listing | ForEach-Object {
        if ($_ -match '^Path = (.+)$') { [IO.Path]::GetFileName($Matches[1]) }
    })
    foreach ($name in $required) {
        if ($names -notcontains $name) {
            throw "$artifact is missing $name."
        }
    }
    Write-Host "Verified $artifact contains $($required -join ', ')"
}

# The NVIDIA build must carry the CUDA runtime it imports at startup.
if ($Flavor -eq 'nvidia') {
    foreach ($artifact in @($installers[0].FullName, $portable)) {
        $listing = & $sevenZipPath l -slt $artifact
        foreach ($pattern in @('^cudart64_\d+\.dll$', '^cublas64_\d+\.dll$', '^cublasLt64_\d+\.dll$')) {
            $hit = $listing | Where-Object { $_ -match '^Path = (.+)$' -and [IO.Path]::GetFileName($Matches[1]) -match $pattern }
            if (-not $hit) { throw "$artifact is missing a DLL matching $pattern (the CUDA runtime)." }
        }
    }
    Write-Host 'Verified the NVIDIA build bundles the CUDA runtime.'
}

# A CPU-only build must not need a GPU vendor's runtime.
if ($TargetTriple -eq 'x86_64-pc-windows-msvc' -and $Flavor -eq 'cpu') {
    $readObj = Get-Command llvm-readobj.exe -ErrorAction SilentlyContinue
    $readObjPath = if ($readObj) { $readObj.Source } else { Join-Path $env:ProgramFiles 'LLVM\bin\llvm-readobj.exe' }
    if (-not (Test-Path -LiteralPath $readObjPath)) {
        throw 'llvm-readobj is required to check Windows startup DLL imports.'
    }
    $appExe = Join-Path $targetDir "$TargetTriple/release/taurscribe.exe"
    $imports = & $readObjPath --coff-imports $appExe
    if ($LASTEXITCODE -ne 0) {
        throw "Could not inspect PE imports in $appExe."
    }
    if ($imports -match '(?i)\b(nvcuda|cublas\w*|cudart\w*|vulkan-1)\.dll\b') {
        throw 'The standard Windows installer requires NVIDIA CUDA or Vulkan at process startup.'
    }
    Write-Host 'Verified the standard x64 executable has no mandatory CUDA or Vulkan imports.'
}

# The Vulkan build is for every PC and small: no CUDA library may slip in.
if ($Flavor -eq 'vulkan') {
    foreach ($artifact in @($installers[0].FullName, $portable)) {
        $listing = & $sevenZipPath l -slt $artifact
        $hit = $listing | Where-Object { $_ -match '^Path = (.+)$' -and [IO.Path]::GetFileName($Matches[1]) -match '^(cublas|cudart|ggml-cuda)' }
        if ($hit) { throw "$artifact carries CUDA files: $($hit -join ', ')" }
    }
    Write-Host 'Verified the Vulkan build carries no CUDA files.'
}

# nvcuda.dll comes with the NVIDIA driver and vulkan-1.dll with any graphics
# driver. The build delay-loads both so the app starts on a PC without them.
if ($Flavor -in 'nvidia', 'vulkan') {
    $readObj = Get-Command llvm-readobj.exe -ErrorAction SilentlyContinue
    $readObjPath = if ($readObj) { $readObj.Source } else { Join-Path $env:ProgramFiles 'LLVM\bin\llvm-readobj.exe' }
    if (-not (Test-Path -LiteralPath $readObjPath)) {
        throw 'llvm-readobj is required to check Windows startup DLL imports.'
    }
    $bins = @('taurscribe.exe', 'ggml-vulkan.dll') + $(if ($Flavor -eq 'nvidia') { 'ggml-cuda.dll' })
    foreach ($bin in $bins) {
        $path = Join-Path $targetDir "$TargetTriple/release/$bin"
        $imports = (& $readObjPath --coff-imports $path) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw "Could not inspect PE imports in $path." }
        if ($imports -match '(?m)^\s*Import \{\s*\n\s*Name: (nvcuda|vulkan-1)\.dll') {
            throw "$bin imports $($Matches[1]).dll at startup; it must be delay-loaded."
        }
    }
    Write-Host 'Verified nvcuda.dll and vulkan-1.dll are delay-loaded, so the build starts without either driver.'
}

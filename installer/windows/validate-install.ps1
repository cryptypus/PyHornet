param(
    [Parameter(Mandatory = $true)]
    [string]$InstallDir
)

$ErrorActionPreference = "Stop"
$Cli = Join-Path $InstallDir "cli\pyhornet.exe"
$Studio = Join-Path $InstallDir "studio\pyhornet-studio.exe"
if (!(Test-Path $Cli)) {
    throw "pyhornet.exe not found in $InstallDir\cli"
}
if (!(Test-Path $Studio)) {
    throw "pyhornet-studio.exe not found in $InstallDir\studio"
}

Write-Output "Validating PyHornet installation in $InstallDir..."
& $Cli --version
if ($LASTEXITCODE -ne 0) { throw "pyhornet --version failed" }
& $Cli doctor --json | Out-Null
if ($LASTEXITCODE -ne 0) { throw "pyhornet doctor failed" }
Write-Output "PyHornet CLI and Studio installation validated successfully."

param(
    [Parameter(Mandatory)][string]$Factory,
    [Parameter(Mandatory)][string]$WorkerId
)

$ErrorActionPreference = 'Stop'
$Factory = [System.IO.Path]::GetFullPath($Factory)
$Previous = [System.IO.Path]::ChangeExtension($Factory, 'previous.exe')

while ($true) {
    # Recover if power or process loss interrupted the two Windows renames.
    if (!(Test-Path -LiteralPath $Factory) -and (Test-Path -LiteralPath $Previous)) {
        [System.IO.File]::Move($Previous, $Factory)
    }
    & $Factory worker --worker-id $WorkerId
    Start-Sleep -Seconds 2
}

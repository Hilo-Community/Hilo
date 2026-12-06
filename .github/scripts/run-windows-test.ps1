param(
    [Parameter(Mandatory, Position = 0)]
    [string] $Executable
)

$ErrorActionPreference = 'Stop'
Add-Type -Path (Join-Path $PSScriptRoot 'StandardUserRunner.cs')
exit [StandardUserRunner]::RunNormalUser((Resolve-Path $Executable).Path, ($args -join ' '), $PWD.Path)

#Requires -Version 7.0
[CmdletBinding()]
param(
    [string]$InstallRoot = (Join-Path $env:LOCALAPPDATA 'Nova\ExecServer'),
    [string]$StateRoot = (Join-Path $env:USERPROFILE '.nova\exec-server'),
    [switch]$RemoveState
)

$ErrorActionPreference = 'Stop'
$taskName = 'NovaExecAgent'
$running = Get-CimInstance Win32_Process -Filter "Name='nova-exec-server.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($InstallRoot, [System.StringComparison]::OrdinalIgnoreCase) }
if ($running) {
    Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    $processIds = @($running | ForEach-Object { $_.ProcessId })
    $processIds | ForEach-Object { Stop-Process -Id $_ -Force -ErrorAction SilentlyContinue }
    Wait-Process -Id $processIds -Timeout 15 -ErrorAction SilentlyContinue
    $remaining = Get-Process -Id $processIds -ErrorAction SilentlyContinue
    if ($remaining) {
        throw "agent 未在 15 秒内退出，无法卸载：$($remaining.Id -join ',')"
    }
}
Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
if (Test-Path -LiteralPath $InstallRoot) {
    Remove-Item -LiteralPath $InstallRoot -Recurse -Force
}
if ($RemoveState) {
    foreach ($name in @('enrollment.json', 'ca.crt', 'agent.json', 'agent.log')) {
        $path = Join-Path $StateRoot $name
        if (Test-Path -LiteralPath $path) {
            Remove-Item -LiteralPath $path -Force
        }
    }
}
Write-Output "NOVA_EXEC_UNINSTALL_OK installRoot=$InstallRoot removeState=$RemoveState"

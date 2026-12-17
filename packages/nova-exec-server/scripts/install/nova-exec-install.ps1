#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$PackageDir,
    [Parameter(Mandatory = $true)][string]$EnvironmentId,
    [Parameter(Mandatory = $true)][string]$Remote,
    [string]$Enrollment,
    [string]$CaCertificate,
    [string]$InstallRoot = (Join-Path $env:LOCALAPPDATA 'Nova\ExecServer'),
    [string]$StateRoot = (Join-Path $env:USERPROFILE '.nova\exec-server')
)

$ErrorActionPreference = 'Stop'
$taskName = 'NovaExecAgent'
$PackageDir = (Resolve-Path $PackageDir).Path

function Resolve-ExistingFile([string]$Path, [string]$Description) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "$Description 不存在：$Path"
    }
    return (Resolve-Path $Path).Path
}

foreach ($relative in @(
    'bin\nova-exec-server.exe',
    'nova-resources\nova-command-runner.exe',
    'nova-resources\nova-windows-sandbox-setup.exe',
    'nova-package.json'
)) {
    if (-not (Test-Path -LiteralPath (Join-Path $PackageDir $relative) -PathType Leaf)) {
        throw "安装包缺少 $relative"
    }
}

if ($Enrollment) {
    $Enrollment = Resolve-ExistingFile $Enrollment 'enrollment 文件'
} elseif (Test-Path -LiteralPath (Join-Path $StateRoot 'enrollment.json') -PathType Leaf) {
    $Enrollment = Join-Path $StateRoot 'enrollment.json'
} else {
    throw '首次安装必须提供 -Enrollment；更新可复用 StateRoot 中的 enrollment.json'
}

if ($CaCertificate) {
    $CaCertificate = Resolve-ExistingFile $CaCertificate 'CA 证书'
}

Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
$running = Get-CimInstance Win32_Process -Filter "Name='nova-exec-server.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($InstallRoot, [System.StringComparison]::OrdinalIgnoreCase) }
if ($running) {
    $processIds = @($running | ForEach-Object { $_.ProcessId })
    $processIds | ForEach-Object { Stop-Process -Id $_ -Force -ErrorAction SilentlyContinue }
    Wait-Process -Id $processIds -Timeout 15 -ErrorAction SilentlyContinue
    $remaining = Get-Process -Id $processIds -ErrorAction SilentlyContinue
    if ($remaining) {
        throw "旧 agent 未在 15 秒内退出，无法更新：$($remaining.Id -join ',')"
    }
}

New-Item -ItemType Directory -Force -Path $InstallRoot, $StateRoot | Out-Null
Get-ChildItem -LiteralPath $PackageDir -Force | Copy-Item -Destination $InstallRoot -Recurse -Force
$enrollmentDestination = Join-Path $StateRoot 'enrollment.json'
if ($Enrollment -ne $enrollmentDestination) {
    Copy-Item -LiteralPath $Enrollment -Destination $enrollmentDestination -Force
}
if ($CaCertificate) {
    $caDestination = Join-Path $StateRoot 'ca.crt'
    if ($CaCertificate -ne $caDestination) {
        Copy-Item -LiteralPath $CaCertificate -Destination $caDestination -Force
    }
}
foreach ($secret in @((Join-Path $StateRoot 'enrollment.json'), (Join-Path $StateRoot 'ca.crt'))) {
    if (Test-Path -LiteralPath $secret) {
        & icacls.exe $secret /inheritance:r /grant:r "$([System.Security.Principal.WindowsIdentity]::GetCurrent().Name):(R)" /grant:r '*S-1-5-18:(R)' /grant:r '*S-1-5-32-544:(R)' | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "无法限制文件权限：$secret" }
    }
}

$launchRoot = Join-Path $InstallRoot 'launch'
New-Item -ItemType Directory -Force -Path $launchRoot | Out-Null
@{
    environmentId = $EnvironmentId
    remote = $Remote
    stateRoot = $StateRoot
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $launchRoot 'agent.json') -Encoding utf8
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'start-nova-exec-agent.ps1') -Destination (Join-Path $launchRoot 'start-nova-exec-agent.ps1') -Force
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'start-nova-exec-agent.vbs') -Destination (Join-Path $launchRoot 'start-nova-exec-agent.vbs') -Force

$action = New-ScheduledTaskAction -Execute 'C:\Windows\System32\wscript.exe' -Argument "`"$(Join-Path $launchRoot 'start-nova-exec-agent.vbs')`"" -WorkingDirectory $InstallRoot
$trigger = New-ScheduledTaskTrigger -AtLogOn -User ([System.Security.Principal.WindowsIdentity]::GetCurrent().Name)
$principal = New-ScheduledTaskPrincipal -UserId ([System.Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName $taskName

$deadline = [DateTime]::UtcNow.AddSeconds(20)
$agent = $null
while ([DateTime]::UtcNow -lt $deadline) {
    Start-Sleep -Milliseconds 500
    $agent = Get-Process -Name 'nova-exec-server' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith($InstallRoot, [System.StringComparison]::OrdinalIgnoreCase) } |
        Select-Object -First 1
    if ($agent) { break }
}
if (-not $agent) {
    $log = Join-Path $StateRoot 'agent.log'
    $detail = if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Tail 20 -Raw } else { 'agent 未生成日志' }
    throw "agent 启动失败：$detail"
}
if ($agent.SessionId -eq 0) {
    throw "agent 运行在 Session 0，无法提供 Windows 交互式沙箱能力"
}
Start-Sleep -Seconds 3
$agent = Get-Process -Id $agent.Id -ErrorAction SilentlyContinue
if (-not $agent) {
    $log = Join-Path $StateRoot 'agent.log'
    $detail = if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Tail 20 -Raw } else { 'agent 已退出且未生成日志' }
    throw "agent 启动后退出：$detail"
}

Write-Output "NOVA_EXEC_INSTALL_OK environment=$EnvironmentId session=$($agent.SessionId) installRoot=$InstallRoot stateRoot=$StateRoot"

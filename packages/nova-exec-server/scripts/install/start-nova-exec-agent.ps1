$ErrorActionPreference = 'Stop'
try {
$installRoot = Split-Path -Parent $PSScriptRoot
$config = Get-Content -Raw -LiteralPath (Join-Path $installRoot 'launch\agent.json') | ConvertFrom-Json
$stateRoot = $config.stateRoot
$enrollment = Get-Content -Raw -LiteralPath (Join-Path $stateRoot 'enrollment.json') | ConvertFrom-Json

$env:NOVA_EXEC_SERVER_REGISTRY_TOKEN = $enrollment.node_token
$env:NOVA_EXEC_SERVER_HOME = $stateRoot
$caCertificate = Join-Path $stateRoot 'ca.crt'
if (Test-Path -LiteralPath $caCertificate) {
    $env:NOVA_EXEC_SERVER_CA_CERTIFICATE = $caCertificate
    $env:SSL_CERT_FILE = $caCertificate
}
$env:NO_PROXY = '*'
$env:no_proxy = '*'
foreach ($name in @('HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'WS_PROXY', 'WSS_PROXY', 'http_proxy', 'https_proxy', 'all_proxy', 'ws_proxy', 'wss_proxy')) {
    Remove-Item "Env:$name" -ErrorAction SilentlyContinue
}
& (Join-Path $installRoot 'bin\nova-exec-server.exe') --remote $config.remote --environment-id $config.environmentId *>> (Join-Path $stateRoot 'agent.log')
exit $LASTEXITCODE
} catch {
    $_ | Out-String | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'launch-error.log') -Encoding utf8
    throw
}

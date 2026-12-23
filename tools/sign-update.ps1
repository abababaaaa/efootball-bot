# PowerShell 7 / Node.js. 本机私钥用 Windows DPAPI 保护，CI 只向签名步骤注入 Secret。
param(
    [Parameter(Mandatory)][ValidateSet('init','app','lexicon')][string]$Kind,
    [string]$Source,
    [string]$Destination
)
$ErrorActionPreference = 'Stop'
$pub = Join-Path $PSScriptRoot 'update-public.hex'
$local = Join-Path $env:LOCALAPPDATA 'EfootballBeta\update-ed25519.dpapi'
if ($Kind -eq 'init') {
    if ((Test-Path $pub) -or (Test-Path $local)) { throw '已有更新密钥，拒绝覆盖' }
    $pair = node -e "const {publicKey:p,privateKey:k}=require('node:crypto').generateKeyPairSync('ed25519'); console.log(JSON.stringify([Buffer.from(p.export({format:'jwk'}).x,'base64url').toString('hex'), k.export({format:'der',type:'pkcs8'}).toString('base64')]))" | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$pair[1]) { throw '生成失败' }
    $encrypted = [Security.Cryptography.ProtectedData]::Protect([Convert]::FromBase64String($pair[1]),$null,'CurrentUser')
    [IO.Directory]::CreateDirectory((Split-Path -Parent $local)) | Out-Null
    [IO.File]::WriteAllBytes($local,$encrypted)
    Set-Content -LiteralPath $pub -Value $pair[0] -Encoding ascii
    return
}
if (!$Source -or !$Destination) { throw '需要 Source 和 Destination' }
$ci = $env:EBOT_UPDATE_KEY
try {
    if (!$ci) {
        $env:EBOT_UPDATE_KEY = [Convert]::ToBase64String([Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($local),$null,'CurrentUser'))
    }
    node "$PSScriptRoot/sign-update.mjs" $Kind $Source $Destination $pub
    if ($LASTEXITCODE -ne 0) { throw '签名失败' }
} finally {
    $env:EBOT_UPDATE_KEY = $ci
}

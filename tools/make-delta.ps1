<#
.SYNOPSIS
    一键生成 Ebot-r 差量补丁 (.ebdp) 与 latest-rust.json 更新清单。
.EXAMPLE
    .\tools\make-delta.ps1 -OldExe .\releases\Ebot-r-v8.7.2.exe -NewExe .\dist\Ebot-r.exe -FromVersion 8.7.2 -ToVersion 8.7.3 -OutDir .\release-out
#>
param(
    [Parameter(Mandatory = $true)][string]$OldExe,
    [Parameter(Mandatory = $true)][string]$NewExe,
    [Parameter(Mandatory = $true)][string]$FromVersion,
    [Parameter(Mandatory = $true)][string]$ToVersion,
    [string]$OutDir = ".\release-out",
    [switch]$PatchOnly
)

$ErrorActionPreference = "Stop"
$fromClean = $FromVersion.TrimStart('v', 'V')
$toClean   = $ToVersion.TrimStart('v', 'V')
foreach ($v in @($fromClean, $toClean)) {
    if ($v -notmatch '^\d+\.\d+\.\d+(\.\d+)?([-+][a-zA-Z0-9.+-]+)?$') { throw "版本号无效 $v" }
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$patchName = "Ebot-r-$fromClean-to-$toClean.ebdp"
$exeName   = "Ebot-r-v$toClean.exe"
$patchPath = Join-Path $OutDir $patchName
$exeOut    = Join-Path $OutDir $exeName

# 由升级前正在运行的客户端负责解码。8.7.2 及更早的版本只支持 EBDP1。
$legacy = [version]($fromClean -split '[-+]')[0] -lt [version]'8.7.3'
$format = if ($legacy) { 'EBDP1' } else { 'EBDP2' }
$prefix = Join-Path $OutDir ([guid]::NewGuid().ToString('N'))
$candidate = "$prefix.candidate"
$replay = "$prefix.replay"
try {
    Write-Host "生成 $format 补丁 $patchName"
    $options = @('--make-delta', $OldExe, $NewExe, $candidate)
    if ($legacy) { $options += '--legacy' }
    # 管道等待 Windows GUI 进程退出，不依赖 GUI 子系统提供 stdout。
    & $NewExe @options | Out-Null
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $candidate)) { throw "差量生成失败 $LASTEXITCODE" }
    $stream = [IO.File]::OpenRead((Get-Item -LiteralPath $candidate).FullName)
    try {
        $header = [byte[]]::new(6)
        if ($stream.Read($header,0,6) -ne 6 -or [Text.Encoding]::ASCII.GetString($header) -ne "$format`0") {
            throw "生成的补丁与来源客户端需要的 $format 格式不符"
        }
    } finally {
        $stream.Dispose()
    }
    $size = (Get-Item -LiteralPath $candidate).Length
    $newSize = (Get-Item -LiteralPath $NewExe).Length
    if ($size -ge $newSize) { throw '补丁不小于整包，不发布差量' }
    if (!$legacy -and $size -gt 5000000) { Write-Warning "差量超出常规 5 MB 目标 ($size bytes)" }
    & $NewExe --apply-delta $OldExe $candidate $replay | Out-Null
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $replay)) { throw "差量回放失败 $LASTEXITCODE" }
    $newSha = (Get-FileHash -LiteralPath $NewExe).Hash.ToLowerInvariant()
    if ((Get-FileHash -LiteralPath $replay).Hash -ne $newSha) { throw '差量回放与整包不一致' }
    Move-Item -LiteralPath $candidate -Destination $patchPath -Force
    Write-Host "$format 回放校验通过，补丁 $size 字节，整包 $newSize 字节"
} finally {
    foreach ($file in @($candidate, $replay)) {
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file -Force }
    }
}
if ($PatchOnly) { return }

Copy-Item $NewExe $exeOut -Force

Write-Host "写入本地 latest-rust.json..."
$manifest = [ordered]@{
    Version = $toClean
    File    = $exeName
    Size    = $newSize
    Sha256  = $newSha
    Deltas  = @(
        [ordered]@{
            FromVersion = $fromClean
            FromSha256  = (Get-FileHash -LiteralPath $OldExe).Hash.ToLowerInvariant()
            File        = $patchName
            Size        = $size
            Sha256      = (Get-FileHash -LiteralPath $patchPath).Hash.ToLowerInvariant()
        }
    )
}
$manifestPath = Join-Path $OutDir "latest-rust.json"
$manifest | ConvertTo-Json -Depth 5 | Set-Content -Path $manifestPath -Encoding UTF8

Write-Host ""
Write-Host "本地验证完成，线上发布请使用 CI 生成签名清单。" -ForegroundColor Green
Write-Host "  - $manifestPath"
Write-Host "  - $patchPath"
Write-Host "  - $exeOut"

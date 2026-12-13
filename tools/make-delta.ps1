<#
.SYNOPSIS
    一键生成 Ebot-r 差量补丁 (.ebdp) 与 latest-rust.json 更新清单。
.EXAMPLE
    .\tools\make-delta.ps1 -OldExe .\releases\Ebot-r-v7.5.6.exe -NewExe .\dist\Ebot-r.exe -FromVersion 7.5.6 -ToVersion 7.5.7 -OutDir .\release-out
#>
param(
    [Parameter(Mandatory = $true)][string]$OldExe,
    [Parameter(Mandatory = $true)][string]$NewExe,
    [Parameter(Mandatory = $true)][string]$FromVersion,
    [Parameter(Mandatory = $true)][string]$ToVersion,
    [string]$OutDir = ".\release-out"
)

$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$fromClean = $FromVersion.TrimStart('v', 'V')
$toClean   = $ToVersion.TrimStart('v', 'V')
$patchName = "Ebot-r-$fromClean-to-$toClean.ebdp"
$exeName   = "Ebot-r-v$toClean.exe"
$patchPath = Join-Path $OutDir $patchName
$exeOut    = Join-Path $OutDir $exeName

Write-Host "[1/3] 正在生成差量补丁 $patchName ..."
$out = & $NewExe --make-delta $OldExe $NewExe $patchPath
if ($LASTEXITCODE -ne 0) {
    throw "生成差量补丁失败（exit=$LASTEXITCODE）"
}
$out | ForEach-Object { Write-Host "  $_" }

$jsonLine = ($out | Where-Object { $_.Trim().StartsWith("{") } | Select-Object -Last 1)
if (-not $jsonLine) {
    throw "未解析到补丁元数据 JSON"
}
$meta = $jsonLine | ConvertFrom-Json

Write-Host "[2/3] 校验差量补丁本地回放..."
$verifyExe = Join-Path $OutDir "_verify_tmp.exe"
$verifyProc = Start-Process -FilePath $NewExe -ArgumentList @('--apply-delta', $OldExe, $patchPath, $verifyExe) -Wait -PassThru -NoNewWindow
if ($verifyProc.ExitCode -ne 0 -or -not (Test-Path $verifyExe)) {
    throw "差量回放校验失败（exit=$($verifyProc.ExitCode)）！"
}
Remove-Item $verifyExe -Force -ErrorAction SilentlyContinue

Copy-Item $NewExe $exeOut -Force

Write-Host "[3/3] 写入 latest-rust.json..."
$manifest = [ordered]@{
    Version = $toClean
    File    = $exeName
    Size    = [int64]$meta.newSize
    Sha256  = $meta.newSha256
    Deltas  = @(
        [ordered]@{
            FromVersion = $fromClean
            FromSha256  = $meta.fromSha256
            File        = $patchName
            Size        = [int64]$meta.patchSize
            Sha256      = $meta.patchSha256
        }
    )
}
$manifestPath = Join-Path $OutDir "latest-rust.json"
$manifest | ConvertTo-Json -Depth 5 | Set-Content -Path $manifestPath -Encoding UTF8

Write-Host ""
Write-Host "完成！上传以下 3 个文件到 R2 桶或 GitHub Release 即可启用差量更新：" -ForegroundColor Green
Write-Host "  - $manifestPath"
Write-Host "  - $patchPath"
Write-Host "  - $exeOut"

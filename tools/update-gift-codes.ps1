<#
.SYNOPSIS
    本机更新并上传国服礼包码库（gift-codes.json）。
.EXAMPLE
    .\tools\update-gift-codes.ps1 -Code "EFB2026DEC" -Note "冬日福利 100金币" -Push
.EXAMPLE
    .\tools\update-gift-codes.ps1 -Code "EFB2026DEC" -Date "2026-12-17" -Note "直播间口令" -UploadR2
#>
param(
    [Parameter(Mandatory = $true)]
    [string]$Code,

    [string]$Date = (Get-Date -Format "yyyy-MM-dd"),

    [string]$Note = "",

    [switch]$Push,

    [switch]$UploadR2
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$JsonPath = Join-Path $RepoRoot "gift-codes.json"

$cleanCode = $Code.Trim()
if ([string]::IsNullOrWhiteSpace($cleanCode)) {
    throw "礼包码不能为空"
}

if (Test-Path $JsonPath) {
    $raw = Get-Content -Path $JsonPath -Raw -Encoding utf8
    $data = $raw | ConvertFrom-Json
} else {
    $data = [PSCustomObject]@{
        updatedAt = $Date
        codes     = @()
    }
}

$list = New-Object System.Collections.Generic.List[object]
if ($null -ne $data.codes) {
    foreach ($item in $data.codes) {
        if ($item.code -and ($item.code.Trim().ToUpperInvariant() -eq $cleanCode.ToUpperInvariant())) {
            continue
        }
        $list.Add([ordered]@{
            date = [string]$item.date
            code = [string]$item.code
            note = [string]$item.note
        })
    }
}

# 新条目插入最前，并按日期倒序排列
$list.Insert(0, [ordered]@{
    date = $Date.Trim()
    code = $cleanCode
    note = $Note.Trim()
})

$sorted = $list | Sort-Object -Property @{ Expression = { $_.date }; Descending = $true }

$outObj = [ordered]@{
    updatedAt = (Get-Date -Format "yyyy-MM-dd")
    codes     = @($sorted)
}

$jsonText = $outObj | ConvertTo-Json -Depth 4
[System.IO.File]::WriteAllText($JsonPath, $jsonText + "`n", (New-Object System.Text.UTF8Encoding($false)))
Write-Host "已写入 $JsonPath：$Date | $cleanCode ($Note)"

if ($UploadR2) {
    if (-not $env:AWS_ACCESS_KEY_ID -or -not $env:R2_ENDPOINT -or -not $env:R2_BUCKET) {
        throw "直传 R2 需要配置环境变量：AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY / R2_ENDPOINT / R2_BUCKET"
    }
    & aws s3 cp $JsonPath "s3://$env:R2_BUCKET/gift-codes.json" `
        --endpoint-url $env:R2_ENDPOINT `
        --region auto `
        --content-type "application/json; charset=utf-8" `
        --cache-control "no-cache"
    if ($LASTEXITCODE -ne 0) { throw "R2 上传失败" }
    Write-Host "已直传到 R2：gift-codes.json"
}

if ($Push) {
    Push-Location $RepoRoot
    try {
        git add gift-codes.json
        if ($LASTEXITCODE -ne 0) { throw "git add 失败" }
        git commit -m "chore(gift-codes): add $cleanCode ($Date)"
        if ($LASTEXITCODE -ne 0) { throw "git commit 失败" }
        git push
        if ($LASTEXITCODE -ne 0) { throw "git push 失败" }
        Write-Host "已推送到远端仓库，GitHub Actions 将自动同步到 R2。"
    } finally {
        Pop-Location
    }
}

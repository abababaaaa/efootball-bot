$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$proxyDir = Split-Path -Parent $here
$repoRoot = Split-Path -Parent (Split-Path -Parent $proxyDir)

# Locate MSVC vcvars64.bat
$vcvars = @(
    "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat",
    "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat",
    "C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat",
    "C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat"
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $vcvars) {
    throw "MSVC x64 Build Tools (vcvars64.bat) not found."
}

$tmp = Join-Path $env:TEMP ("xinput-proxy-selftest-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    cmd /c "call `"$vcvars`" >nul && cl /nologo /utf-8 /O2 /MT /W3 `"$here\selftest.c`" /Fo:`"$tmp\selftest.obj`" /Fe:`"$tmp\selftest.exe`" kernel32.lib user32.lib"
    if ($LASTEXITCODE -ne 0) { throw "Failed to compile selftest.c" }

    Copy-Item (Join-Path $repoRoot "assets\proxy\xinput1_3.dll") (Join-Path $tmp "xinput1_3.dll")
    Copy-Item (Join-Path $repoRoot "assets\proxy\xinput1_4.dll") (Join-Path $tmp "xinput1_4.dll")

    $shmName = "Local\EfootballBot.Pad.SelfTest." + [Guid]::NewGuid().ToString("N").Substring(0, 8)
    @"
[proxy]
TargetProcess=selftest.exe
TargetId=1
SharedName=$shmName
Enable=1
Log=1
CounterHook=1
HeartbeatTimeoutMs=1500
"@ | Set-Content -Path (Join-Path $tmp "xinput_proxy.ini") -Encoding ASCII

    Write-Host "=== Self-test xinput1_3.dll ==="
    & "$tmp\selftest.exe" "--dll=$tmp\xinput1_3.dll" "--shm=$shmName"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "=== Self-test xinput1_4.dll ==="
    & "$tmp\selftest.exe" "--dll=$tmp\xinput1_4.dll" "--shm=$shmName"
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
}

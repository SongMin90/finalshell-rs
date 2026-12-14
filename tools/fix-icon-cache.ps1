# 修复 Windows 图标缓存：让任务管理器 / 资源管理器重新读取 exe 图标
#
# 用法（右键「使用 PowerShell 运行」，或在 PowerShell 里执行）：
#   powershell -ExecutionPolicy Bypass -File tools\fix-icon-cache.ps1
#
# 做的事：
#   1. 结束任务管理器（它缓存进程图标，不结束就看不到新图标）
#   2. 通知 shell 单个文件图标已更新
#   3. 清理 iconcache_*.db
#   4. 重启 explorer（会关闭所有资源管理器窗口，几秒后自动恢复）
#   5. 重新打开任务管理器
#
# 只影响图标缓存，不碰任何用户数据。

$ErrorActionPreference = 'Continue'

Write-Host '=== 1/5 结束任务管理器 ===' -ForegroundColor Cyan
Get-Process Taskmgr -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 800

Write-Host '=== 2/5 通知 shell 图标已更新 ===' -ForegroundColor Cyan
Add-Type -Namespace Win32 -Name Shell -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("shell32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern void SHChangeNotify(int eventId, uint flags, string item1, string item2);
'@
$exe = Join-Path $PSScriptRoot '..\target\release\finalshell-rs.exe'
$exe = [System.IO.Path]::GetFullPath($exe)
if (Test-Path $exe) {
    # SHCNE_UPDATEITEM = 0x2000, SHCNF_PATHW = 0x0005
    [Win32.Shell]::SHChangeNotify(0x2000, 0x0005, $exe, $null)
    Write-Host "    已通知: $exe"
} else {
    Write-Host "    未找到 $exe（先 cargo build --release）" -ForegroundColor Yellow
}
# SHCNE_ASSOCCHANGED = 0x08000000, SHCNF_IDLIST = 0
[Win32.Shell]::SHChangeNotify(0x08000000, 0, $null, $null)

Write-Host '=== 3/5 清理 iconcache_*.db ===' -ForegroundColor Cyan
$cacheDir = Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Explorer'
Get-ChildItem $cacheDir -Filter 'iconcache_*.db' -ErrorAction SilentlyContinue | ForEach-Object {
    try {
        Remove-Item $_.FullName -Force -ErrorAction Stop
        Write-Host "    已删除 $($_.Name)"
    } catch {
        Write-Host "    跳过 $($_.Name)（占用中，重启 explorer 后再试）" -ForegroundColor Yellow
    }
}

Write-Host '=== 4/5 重启 explorer ===' -ForegroundColor Cyan
Get-Process explorer -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Seconds 2
if (-not (Get-Process explorer -ErrorAction SilentlyContinue)) {
    Start-Process explorer.exe
    Start-Sleep -Seconds 2
}
Write-Host '    explorer 已重启'

Write-Host '=== 5/5 重新打开任务管理器 ===' -ForegroundColor Cyan
Start-Process taskmgr.exe
Write-Host ''
Write-Host '完成。现在启动程序看图标：' -ForegroundColor Green
Write-Host "    $exe"

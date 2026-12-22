# 向正在后台监听的 WeChatPopout 发送命名事件停止信号，让它自己正常退出。
# 不枚举/强杀其它 PowerShell 进程，也不结束无关窗口。
$ErrorActionPreference = 'SilentlyContinue'
try {
    $ev = [System.Threading.EventWaitHandle]::OpenExisting('Local\WeChatPopout.Stop')
    [void]$ev.Set()
    Start-Sleep -Milliseconds 300
    $ev.Dispose()
    Write-Host '已发送停止信号；微信网页外弹监听会正常退出。'
} catch {
    Write-Host '没有发现正在运行的微信网页外弹监听（找不到停止事件）。'
}

param(
  [Parameter(Mandatory=$true)][string]$OldPid,
  [Parameter(Mandatory=$true)][string]$InstallerB64,
  [Parameter(Mandatory=$true)][string]$ExeB64,
  [Parameter(Mandatory=$true)][string]$ArgsB64
)
$ErrorActionPreference = 'Stop'
$logDir = Join-Path $env:LOCALAPPDATA 'wx-clipper'
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$logPath = Join-Path $logDir 'update-apply.log'
function Write-UpdateLog([string]$Message) {
  try { Add-Content -LiteralPath $logPath -Encoding UTF8 -Value ((Get-Date -Format o) + ' ' + $Message) } catch {}
}
function ConvertFrom-B64Text([string]$Value) {
  return [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Value))
}
function Quote-Arg([string]$Value) {
  if ($Value.Length -gt 0 -and $Value -notmatch '[\s\"]') { return $Value }
  $sb = New-Object Text.StringBuilder
  [void]$sb.Append('"')
  $slashes = 0
  foreach ($ch in $Value.ToCharArray()) {
    if ($ch -eq '\') { $slashes += 1; continue }
    if ($ch -eq '"') {
      [void]$sb.Append('\' * ($slashes * 2 + 1))
      [void]$sb.Append('"')
      $slashes = 0
      continue
    }
    if ($slashes -gt 0) { [void]$sb.Append('\' * $slashes); $slashes = 0 }
    [void]$sb.Append($ch)
  }
  if ($slashes -gt 0) { [void]$sb.Append('\' * ($slashes * 2)) }
  [void]$sb.Append('"')
  return $sb.ToString()
}
$installer = ConvertFrom-B64Text $InstallerB64
$exe = ConvertFrom-B64Text $ExeB64
$parsedArgs = ConvertFrom-Json (ConvertFrom-B64Text $ArgsB64)
$restartArgs = (@($parsedArgs) | ForEach-Object { Quote-Arg ([string]$_) }) -join ' '
$restarted = $false
function Start-WxClipper {
  if (-not (Test-Path -LiteralPath $exe)) { Write-UpdateLog ('找不到可执行文件：' + $exe); return }
  Write-UpdateLog ('启动程序：' + $exe + ' 参数：' + $restartArgs)
  $child = Start-Process -FilePath $exe -ArgumentList $restartArgs -WorkingDirectory (Split-Path -Parent $exe) -PassThru
  Start-Sleep -Milliseconds 500
  $child.Refresh()
  if ($child.HasExited) { Write-UpdateLog ('新进程提前退出，退出码：' + $child.ExitCode) } else { Write-UpdateLog ('新进程仍在运行，PID：' + $child.Id) }
  $script:restarted = $true
}
try {
  Write-UpdateLog ('等待旧进程 ' + $OldPid + ' 退出')
  for ($i = 0; $i -lt 300; $i++) {
    if (-not (Get-Process -Id ([int]$OldPid) -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 100
  }
  if (-not (Test-Path -LiteralPath $installer)) { throw ('安装包不存在：' + $installer) }
  Write-UpdateLog ('运行安装器：' + $installer)
  $setupArgs = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /CLOSEAPPLICATIONS /FORCECLOSEAPPLICATIONS'
  $setup = Start-Process -FilePath $installer -ArgumentList $setupArgs -PassThru -Wait -WindowStyle Hidden
  Write-UpdateLog ('安装器退出码：' + $setup.ExitCode)
  if ($setup.ExitCode -ne 0) { throw ('安装器返回非零退出码 ' + $setup.ExitCode) }
  Start-WxClipper
  Write-UpdateLog '已重启 wx-clipper'
  exit 0
} catch {
  Write-UpdateLog ('更新应用失败：' + $_.Exception.Message)
  if (-not $restarted) { try { Start-WxClipper } catch { Write-UpdateLog ('重启旧版本也失败：' + $_.Exception.Message) } }
  exit 1
}
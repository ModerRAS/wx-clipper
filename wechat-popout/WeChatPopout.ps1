<#
.SYNOPSIS
    微信内置浏览器（WeChatAppEx）网页自动外弹工具（普通后台外弹 + 24 小时自动关窗，低触发写法）。

.DESCRIPTION
    持续监听微信 PC 版内置浏览器窗口。一旦发现新窗口、新标签或当前标签导航到新网页，
    就依次读取每个标签页的地址，把网页交给系统默认浏览器（Edge 加新标签，其它走 URL 关联），然后切回原来的标签页。
    微信内置浏览器窗口如果从首次发现起存在满 -MaxAgeHours 小时，就通过 UI Automation 请求关闭整个窗口。

    为避免杀毒软件行为启发式误报，脚本不 P/Invoke 创建进程、强制置前、挂接输入或结束进程的 API，也不直接发 WM_CLOSE；
    只用 UIAutomation 读取/Invoke、PostMessage 点标签和菜单、临时借用纯文本剪贴板，以及普通 Start-Process 打开浏览器。
    不注入微信、不修改微信文件或数据库、不需要登录令牌；短链解析时把微信 History 只读复制到系统临时文件，正常结束后删除。
    对 mp.weixin.qq.com 的文章链接会去掉 pass_ticket / key / uin 等会话参数，只保留公开文章标识；
    普通网页地址原样保留；日志含真实标题和网址，状态含真实网址，都属于本机运行数据，不要提交或原样公开。

.PARAMETER Once
    只执行一轮实际扫描后退出（不驻留、不写状态文件）。仍会读取已有状态并正常外弹符合条件的网页；
    若已有状态记录到期，也可能发出关窗请求。需要演练请同时加 -DryRun。

.PARAMETER DryRun
    演练：不启动浏览器、不请求关窗、不写状态文件，但仍写日志；为解析短链仍可能短暂切换标签、
    打开微信菜单并临时借用纯文本剪贴板。可与 -Once 搭配做一轮演练；配合极小的 -MaxAgeHours
    （例如 0.0006 ≈ 2 秒）和已有计时状态可以预览超时关窗日志。

.PARAMETER AdoptExisting
    启动时把当时已经开着的内置浏览器窗口里的现有标签记为“已外弹”，只建立状态与计时，不再重复打开；
    之后新开/新导航的网页仍正常后台外弹。用于没有状态文件时接管已经开着的窗口。

.PARAMETER ShortLinkWaitMs
    公众号文章页面拿不到官方 /s/<短码> 时的等待上限（毫秒，默认 20000，范围 2000～120000）；
    每次重试时检查是否超时，实际放弃可能晚一个重试周期。
    等待期间不发送会触发风控的四参数规范长链，而是间隔重试读取 History 和微信“复制链接”菜单。
    超时仍拿不到就放弃本次外弹并记 WARN；配合 -Once 时不跨轮等待。

.PARAMETER AllowLongLinkFallback
    显式允许在短链解析失败时立即退回四参数规范长链（默认关闭）。外部直接打开这种长链容易触发微信风控。

.PARAMETER PollMs
    持续监听时的轮询间隔（毫秒），默认 600。

.PARAMETER SwitchTimeoutMs
    切换标签后等待页面地址刷新的最长时间（毫秒），默认 1500。

.PARAMETER OpenDelayMs
    一批里相邻两个网页的打开间隔（毫秒），默认 1500。
    同一秒内向 mp.weixin.qq.com 并发请求多个页面容易触发微信风控验证，留一点间隔更稳。

.PARAMETER MaxAgeHours
    内置浏览器窗口从首次发现起最多保留多少小时，默认 24（一天）。到点后通过 UIAutomation WindowPattern.Close
    （不支持时退回调用标题栏“关闭”按钮）请求关闭整个窗口。按窗口存在时长，不是空闲计时；0 表示禁用。
    首次发现时间、已弹网址等状态保存在 -StatePath 指定的 JSON 里，重启监听不会重置一天的计时。

.PARAMETER LogPath
    日志文件路径，默认是脚本同目录下的 wechat-popout.log。

.PARAMETER StatePath
    状态文件路径，默认是脚本同目录下的 wechat-popout-state.json。DryRun 只读状态、不写状态。

.EXAMPLE
    powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File .\WeChatPopout.ps1 -Once -DryRun

.EXAMPLE
    powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File .\WeChatPopout.ps1
#>
[CmdletBinding()]
param(
    [switch]$Once,
    [switch]$DryRun,
    [switch]$AdoptExisting,
    [ValidateRange(100, 60000)]
    [int]$PollMs = 600,
    [ValidateRange(200, 15000)]
    [int]$SwitchTimeoutMs = 1500,
    [ValidateRange(0, 10000)]
    [int]$OpenDelayMs = 1500,
    [ValidateRange(0.0, 8760.0)]
    [double]$MaxAgeHours = 24,
    [string]$LogPath = '',
    [string]$StatePath = '',
    [ValidateRange(2000, 120000)]
    [int]$ShortLinkWaitMs = 20000,
    [switch]$AllowLongLinkFallback
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }
if ([string]::IsNullOrWhiteSpace($LogPath)) {
    $LogPath = Join-Path $PSScriptRoot 'wechat-popout.log'
}
$script:ResolvedLogPath = $LogPath
$script:CanWriteLog = $true
if ([string]::IsNullOrWhiteSpace($StatePath)) {
    $StatePath = Join-Path $PSScriptRoot 'wechat-popout-state.json'
}
$script:ResolvedStatePath = $StatePath
$script:MaxAgeMs = [int64]($MaxAgeHours * 3600000.0)

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Windows.Forms

if (-not ('WeChatPopoutNative' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class WeChatPopoutNative
{
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [StructLayout(LayoutKind.Sequential)]
    public struct POINT
    {
        public int X;
        public int Y;
    }

    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassName(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);

    [DllImport("user32.dll")]
    private static extern bool ScreenToClient(IntPtr hWnd, ref POINT lpPoint);

    [DllImport("user32.dll")]
    private static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern bool IsWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern bool SetProcessDPIAware();

    public static void EnableDpiAwareness()
    {
        try { SetProcessDPIAware(); } catch { }
    }

    // 只列出属于微信进程、可见、类名为 Chrome_WidgetWin_0 的顶层窗口
    public static IntPtr[] GetBrowserWindows(uint[] pids)
    {
        HashSet<uint> wanted = new HashSet<uint>(pids);
        List<IntPtr> found = new List<IntPtr>();
        EnumWindows(delegate(IntPtr h, IntPtr l)
        {
            if (!IsWindowVisible(h)) return true;
            uint pid;
            GetWindowThreadProcessId(h, out pid);
            if (!wanted.Contains(pid)) return true;
            StringBuilder sb = new StringBuilder(128);
            GetClassName(h, sb, sb.Capacity);
            if (sb.ToString() == "Chrome_WidgetWin_0") found.Add(h);
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }

    public static uint GetWindowProcessId(IntPtr hWnd)
    {
        uint pid;
        GetWindowThreadProcessId(hWnd, out pid);
        return pid;
    }

    public static bool IsAlive(IntPtr hWnd)
    {
        return IsWindow(hWnd);
    }

    // 向微信内置浏览器的标签栏投递普通鼠标消息来切标签；不移动实体鼠标、不跨进程改前台窗口
    public static bool ClickAtScreen(IntPtr hWnd, int screenX, int screenY)
    {
        if (!IsWindow(hWnd)) return false;
        POINT p = new POINT();
        p.X = screenX;
        p.Y = screenY;
        if (!ScreenToClient(hWnd, ref p)) return false;
        IntPtr lParam = (IntPtr)((p.Y << 16) | (p.X & 0xFFFF));
        PostMessage(hWnd, 0x0200, IntPtr.Zero, lParam);  // WM_MOUSEMOVE
        Thread.Sleep(25);
        PostMessage(hWnd, 0x0201, (IntPtr)1, lParam);    // WM_LBUTTONDOWN
        Thread.Sleep(45);
        PostMessage(hWnd, 0x0202, IntPtr.Zero, lParam);  // WM_LBUTTONUP
        return true;
    }

    public static void PressEscape(IntPtr hWnd)
    {
        if (!IsWindow(hWnd)) return;
        PostMessage(hWnd, 0x0100, (IntPtr)0x1B, IntPtr.Zero); // WM_KEYDOWN VK_ESCAPE
        Thread.Sleep(30);
        PostMessage(hWnd, 0x0101, (IntPtr)0x1B, IntPtr.Zero); // WM_KEYUP
    }
}
'@
}

[WeChatPopoutNative]::EnableDpiAwareness()

# 只读查询微信内置浏览器自己的 History（先复制到临时文件，避免锁住微信正在用的数据库）。
# 微信内置浏览器把公众号文章记为官方短链 https://mp.weixin.qq.com/s/<短码>，与它“用默认浏览器打开”使用的是同一种公开地址。
if (-not ('WeChatShortLinkReader' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class WeChatShortLinkReader
{
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern int sqlite3_open_v2(byte[] filename, out IntPtr db, int flags, IntPtr vfs);
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern int sqlite3_close(IntPtr db);
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern int sqlite3_prepare_v2(IntPtr db, byte[] sql, int nByte, out IntPtr stmt, out IntPtr tail);
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern int sqlite3_step(IntPtr stmt);
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr sqlite3_column_text(IntPtr stmt, int col);
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern int sqlite3_column_bytes(IntPtr stmt, int col);
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern int sqlite3_finalize(IntPtr stmt);
    [DllImport("winsqlite3.dll", CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr sqlite3_errmsg(IntPtr db);

    private static string ColText(IntPtr stmt, int col)
    {
        IntPtr p = sqlite3_column_text(stmt, col);
        int n = sqlite3_column_bytes(stmt, col);
        if (p == IntPtr.Zero || n <= 0) return "";
        byte[] buf = new byte[n];
        Marshal.Copy(p, buf, 0, n);
        return Encoding.UTF8.GetString(buf);
    }

    public static string[] QueryShortLinks(string dbPath)
    {
        List<string> rows = new List<string>();
        IntPtr db = IntPtr.Zero;
        byte[] pathBytes = Encoding.UTF8.GetBytes(dbPath + "\0");
        int rc = sqlite3_open_v2(pathBytes, out db, 1, IntPtr.Zero); // SQLITE_OPEN_READONLY
        if (rc != 0)
        {
            string em = db != IntPtr.Zero ? ReadErr(db) : "open rc=" + rc;
            if (db != IntPtr.Zero) sqlite3_close(db);
            throw new Exception("sqlite open failed: " + em);
        }
        try
        {
            string sql = "SELECT url,title FROM urls WHERE url LIKE 'https://mp.weixin.qq.com/s/%' ORDER BY last_visit_time DESC LIMIT 800";
            byte[] sqlBytes = Encoding.UTF8.GetBytes(sql + "\0");
            IntPtr stmt;
            IntPtr tail;
            rc = sqlite3_prepare_v2(db, sqlBytes, sqlBytes.Length, out stmt, out tail);
            if (rc != 0) throw new Exception("sqlite prepare failed: " + ReadErr(db));
            try
            {
                while (true)
                {
                    rc = sqlite3_step(stmt);
                    if (rc == 100) rows.Add(ColText(stmt, 0) + "\u001F" + ColText(stmt, 1));
                    else if (rc == 101) break;
                    else throw new Exception("sqlite step failed rc=" + rc + ": " + ReadErr(db));
                }
            }
            finally { sqlite3_finalize(stmt); }
        }
        finally { sqlite3_close(db); }
        return rows.ToArray();
    }

    private static string ReadErr(IntPtr db)
    {
        IntPtr p = sqlite3_errmsg(db);
        return p == IntPtr.Zero ? "" : Marshal.PtrToStringAnsi(p);
    }
}
'@
}

$script:TabStripCondition = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ClassNameProperty, 'TabStripRegionView')
$script:TabCondition = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ClassNameProperty, 'Tab')
$script:DocumentCondition = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
    [System.Windows.Automation.ControlType]::Document)

function Write-PopLog {
    param(
        [Parameter(Mandatory = $true)][string]$Message,
        [ValidateSet('INFO', 'WARN', 'ERROR')][string]$Level = 'INFO'
    )
    $line = '[{0}] [{1}] {2}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss.fff'), $Level, $Message
    try { Write-Host $line } catch { }
    if ($script:CanWriteLog) {
        try {
            $dir = Split-Path -Parent $script:ResolvedLogPath
            if ($dir -and -not (Test-Path -LiteralPath $dir)) {
                New-Item -ItemType Directory -Path $dir -Force | Out-Null
            }
            Add-Content -LiteralPath $script:ResolvedLogPath -Value $line -Encoding UTF8 -ErrorAction Stop
        } catch {
            $script:CanWriteLog = $false
            try { Write-Host ('[WARN] 日志写入失败，后续只输出到控制台：' + $_.Exception.Message) } catch { }
        }
    }
}

function Get-ShortTitle {
    param([string]$Title)
    if ([string]::IsNullOrWhiteSpace($Title)) { return '(无标题)' }
    $t = ($Title -replace '[\r\n\t]+', ' ').Trim()
    if ($t.Length -gt 56) { $t = $t.Substring(0, 56) + '…' }
    return $t
}

# 返回适合交给外部浏览器的地址；不是 http/https 时返回 $null。
# 对微信公众号文章做“去凭证化”：外弹只需要公开的文章标识，不能把微信登录票据带出去。
function Convert-ToExternalUrl {
    param([string]$RawUrl)
    if ([string]::IsNullOrWhiteSpace($RawUrl)) { return $null }
    $text = $RawUrl.Trim()
    $uri = $null
    if (-not [System.Uri]::TryCreate($text, [System.UriKind]::Absolute, [ref]$uri)) { return $null }
    if ($uri.Scheme -ne 'http' -and $uri.Scheme -ne 'https') { return $null }

    if ($uri.Host -ieq 'mp.weixin.qq.com') {
        $path = $uri.AbsolutePath

        if ($path -eq '/s' -or $path -eq '/s/') {
            $map = @{}
            $query = $uri.Query.TrimStart([char]'?')
            $pairs = @($query -split '&' | Where-Object { $_ -ne '' })
            foreach ($pair in $pairs) {
                $eq = $pair.IndexOf('=')
                if ($eq -ge 0) {
                    $k = $pair.Substring(0, $eq)
                    $v = $pair.Substring($eq + 1)
                } else {
                    $k = $pair
                    $v = ''
                }
                if (-not $map.ContainsKey($k)) { $map[$k] = $v }
            }
            $idKeys = @('__biz', 'mid', 'idx', 'sn')
            $allPresent = $true
            foreach ($k in $idKeys) {
                if (-not $map.ContainsKey($k) -or [string]::IsNullOrEmpty($map[$k])) { $allPresent = $false }
            }
            if ($allPresent) {
                $keptParts = @()
                foreach ($k in $idKeys) { $keptParts += ($k + '=' + $map[$k]) }
                return 'https://mp.weixin.qq.com/s?' + ($keptParts -join '&')
            }
        } elseif ($path.StartsWith('/s/') -and $path.Length -gt 3) {
            # 新版短链 https://mp.weixin.qq.com/s/xxxxxxxx ，后面的查询参数全部是跟踪/会话信息
            return 'https://mp.weixin.qq.com' + $path
        }

        # 其他公众号域名下的页面：保留原路径和业务参数，只剔除已知会话/跟踪参数
        $drop = @(
            'pass_ticket', 'key', 'uin', 'exportkey', 'acctmode', 'wx_header', 'req_id',
            'clicktime', 'enterid', 'flutter_pos', 'biz_enter_id', 'ranksessionid', 'ascene',
            'devicetype', 'version', 'nettype', 'abtest_cookie', 'fontScale', 'subscene',
            'scene', 'chksm'
        )
        $keptPairs = @()
        $query = $uri.Query.TrimStart([char]'?')
        foreach ($pair in @($query -split '&' | Where-Object { $_ -ne '' })) {
            $eq = $pair.IndexOf('=')
            if ($eq -ge 0) { $k = $pair.Substring(0, $eq) } else { $k = $pair }
            if ($drop -notcontains $k) { $keptPairs += $pair }
        }
        $rebuilt = 'https://mp.weixin.qq.com' + $path
        if ($keptPairs.Count -gt 0) { $rebuilt += '?' + ($keptPairs -join '&') }
        return $rebuilt
    }

    return $uri.AbsoluteUri
}

# 微信内置浏览器刚打开文章时，UIA 可能短暂只暴露内部入口页 /s/index.html。
# 它不是文章链接，直接交给外部浏览器会得到“参数错误”；应等页面地址变成真实文章链接。
function Test-WeChatInternalPageUrl {
    param([string]$RawUrl)
    if ([string]::IsNullOrWhiteSpace($RawUrl)) { return $false }
    $uri = $null
    if (-not [System.Uri]::TryCreate($RawUrl.Trim(), [System.UriKind]::Absolute, [ref]$uri)) { return $false }
    if ($uri.Scheme -ne 'http' -and $uri.Scheme -ne 'https') { return $false }
    if ($uri.Host -ieq 'mp.weixin.qq.com') {
        return ($uri.AbsolutePath -ieq '/s/index.html' -or $uri.AbsolutePath -ieq '/s/index.htm')
    }
    return $false
}

function ConvertTo-MatchTitle {
    param([string]$Title)
    if ([string]::IsNullOrWhiteSpace($Title)) { return '' }
    # 去掉零宽字符、压缩空白，降低 UIA 标题与历史标题之间的不可见差异
    $t = [string]$Title
    $t = $t -replace '[\u200B-\u200D\uFEFF]', ''
    $t = $t -replace '\s+', ' '
    return $t.Trim()
}

function Get-WeChatHistoryFile {
    $profilesRoot = Join-Path $env:APPDATA 'Tencent\xwechat\radium\web\profiles'
    if (-not (Test-Path -LiteralPath $profilesRoot)) { return $null }
    $best = $null
    $bestTime = [DateTime]::MinValue
    foreach ($dir in @(Get-ChildItem -LiteralPath $profilesRoot -Directory -Filter 'multitab_*' -ErrorAction SilentlyContinue)) {
        $hist = Join-Path $dir.FullName 'History'
        if (Test-Path -LiteralPath $hist) {
            try {
                $t = [System.IO.File]::GetLastWriteTimeUtc($hist)
                if ($t -gt $bestTime) { $bestTime = $t; $best = $hist }
            } catch { }
        }
    }
    return $best
}

# 返回：规范化标题 -> 最近一次访问的 https://mp.weixin.qq.com/s/<短码>。
# 同一标题若对应多个不同短链则不参与映射，让调用方走菜单补取，避免同名文章配错。
# 读不到历史（路径变更/被占用/数据库出错）时返回空表，由调用方尝试菜单补取并等待重试。
function Get-WeChatShortLinkMap {
    $map = @{}
    $ambiguous = @{}
    $hist = Get-WeChatHistoryFile
    if ([string]::IsNullOrWhiteSpace($hist)) { return $map }
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ('wechat-popout-history-' + $PID + '-' + [Guid]::NewGuid().ToString('N') + '.sqlite')
    try {
        [System.IO.File]::Copy($hist, $tmp, $true)
        $rows = [WeChatShortLinkReader]::QueryShortLinks($tmp)
        foreach ($row in @($rows)) {
            $s = [string]$row
            $sep = $s.IndexOf([char]0x1F)
            if ($sep -le 0) { continue }
            $url = $s.Substring(0, $sep).Trim()
            $title = ConvertTo-MatchTitle ($s.Substring($sep + 1))
            if ([string]::IsNullOrWhiteSpace($title)) { continue }
            if ($url -notmatch '^https://mp\.weixin\.qq\.com/s/[A-Za-z0-9_-]+$') { continue }
            if (-not $map.ContainsKey($title)) { $map[$title] = $url }   # 查询已按最近访问倒序，保留最新的
            elseif ([string]$map[$title] -cne $url) { $ambiguous[$title] = $true }
        }
        foreach ($t in @($ambiguous.Keys)) { [void]$map.Remove($t) }
    } catch {
        Write-PopLog ('读取微信内置浏览器历史短链失败，本次改由菜单补取并等待重试：' + $_.Exception.Message) 'WARN'
    } finally {
        try { if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue } } catch { }
    }
    return $map
}

# 标题精确匹配优先；微信 UIA 的标题有时带省略号截断或落后于 History，
# 此时只接受长度足够且指向唯一短链的前缀，避免把同名文章配错。
function Find-WeChatShortLink {
    param([string]$Title, $ShortLinkMap)
    if ($null -eq $ShortLinkMap -or $ShortLinkMap.Count -eq 0) { return $null }
    $norm = ConvertTo-MatchTitle $Title
    if ([string]::IsNullOrWhiteSpace($norm)) { return $null }
    if ($ShortLinkMap.ContainsKey($norm)) {
        $direct = [string]$ShortLinkMap[$norm]
        if ($direct -match '^https://mp\.weixin\.qq\.com/s/[A-Za-z0-9_-]+$') { return $direct }
    }
    $stem = ($norm -replace '(?:\u2026|\.{3})\s*$', '').TrimEnd()
    if ($stem.Length -lt 12) { return $null }
    $candidate = $null
    foreach ($k in @($ShortLinkMap.Keys)) {
        $key = [string]$k
        if ($key.Length -le $stem.Length) { continue }
        if (-not $key.StartsWith($stem, [System.StringComparison]::Ordinal)) { continue }
        $u = [string]$ShortLinkMap[$key]
        if ($u -notmatch '^https://mp\.weixin\.qq\.com/s/[A-Za-z0-9_-]+$') { continue }
        if ($null -eq $candidate) { $candidate = $u }
        elseif ($candidate -ne $u) { return $null }
    }
    return $candidate
}

function Resolve-ExternalArticleUrl {
    param(
        [string]$CanonicalUrl,
        [string]$Title,
        $ShortLinkMap
    )
    if ([string]::IsNullOrWhiteSpace($CanonicalUrl)) { return $CanonicalUrl }
    if ($CanonicalUrl -notmatch '^https://mp\.weixin\.qq\.com/s(?:\?|$)') { return $CanonicalUrl }
    if ($null -eq $ShortLinkMap -or $ShortLinkMap.Count -eq 0) { return $CanonicalUrl }
    $short = Find-WeChatShortLink -Title $Title -ShortLinkMap $ShortLinkMap
    if (-not [string]::IsNullOrWhiteSpace($short)) { return $short }
    return $CanonicalUrl
}

# 微信历史偶有不收录的标签（例如特殊内容页）。此时在仍然激活的那个标签上打开“更多”菜单，
# 调用微信自己的“复制链接”动作：它会生成官方 https://mp.weixin.qq.com/s/<短码>。读到后立即还原原剪贴板文本。
function Get-ShortArticleUrlViaMenu {
    param([IntPtr]$Hwnd, [int]$WindowPid)
    $hadText = $false
    $originalText = $null
    $originalComparable = $null
    $originallyEmpty = $false
    try {
        $obj = [System.Windows.Forms.Clipboard]::GetDataObject()
        if ($null -eq $obj) { $originallyEmpty = $true }
        else {
            $formats = @($obj.GetFormats())
            if ($formats.Count -eq 0) { $originallyEmpty = $true }
            if ([System.Windows.Forms.Clipboard]::ContainsText()) {
                # 仅在剪贴板是纯文本（或为空）时才借用；带富文本/HTML/图片/文件等格式时不覆盖，避免丢格式
                $allowed = @('System.String', 'UnicodeText', 'Text', 'Locale', 'OEMText')
                $plainOnly = $true
                foreach ($f in $formats) { if ($allowed -notcontains [string]$f) { $plainOnly = $false; break } }
                if ($plainOnly) {
                    $hadText = $true
                    $originalText = [System.Windows.Forms.Clipboard]::GetText()
                    $originalComparable = $originalText.Trim()
                }
            }
        }
    } catch { return $null }
    # 剪贴板里有富文本/图片/文件等非纯文本数据时不碰它，避免破坏用户内容；本次补取按失败处理
    if (-not $hadText -and -not $originallyEmpty) { return $null }

    $openedMenu = $false
    try {
        $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
        $btn = $top.FindFirst([System.Windows.Automation.TreeScope]::Descendants,
            (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ClassNameProperty, 'AppMenuButton')))
        if ($null -eq $btn) { return $null }
        $r = $btn.Current.BoundingRectangle
        if ($r.Width -lt 8 -or $r.Height -lt 8) { return $null }
        $cx = [int]($r.Left + $r.Width / 2)
        $cy = [int]($r.Top + $r.Height / 2)
        if (-not [WeChatPopoutNative]::ClickAtScreen($Hwnd, $cx, $cy)) { return $null }
        $openedMenu = $true

        $menuItemCond = New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
            [System.Windows.Automation.ControlType]::MenuItem)
        $target = $null
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt 1600 -and $null -eq $target) {
            Start-Sleep -Milliseconds 90
            $root = [System.Windows.Automation.AutomationElement]::RootElement
            $items = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $menuItemCond)
            foreach ($it in $items) {
                try {
                    if ([string]$it.Current.Name -eq '复制链接' -and [int]$it.Current.ProcessId -eq $WindowPid) { $target = $it; break }
                } catch { }
            }
        }
        if ($null -eq $target) { return $null }

        $inv = $target.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
        if ($null -eq $inv) { return $null }
        $inv.Invoke()
        $openedMenu = $false

        $short = $null
        $sw.Restart()
        while ($sw.ElapsedMilliseconds -lt 1800) {
            Start-Sleep -Milliseconds 90
            try {
                if ([System.Windows.Forms.Clipboard]::ContainsText()) {
                    $txt = ([System.Windows.Forms.Clipboard]::GetText()).Trim()
                    # 必须是与借用前不同的新链接；原来恰好放着另一篇（甚至同一篇）短链时不能当成复制成功
                    if ($txt -match '^https://mp\.weixin\.qq\.com/s/[A-Za-z0-9_-]+$' -and $txt -cne $originalComparable) { $short = $txt; break }
                }
            } catch { }
        }
        return $short
    } catch {
        return $null
    } finally {
        if ($openedMenu) { try { [WeChatPopoutNative]::PressEscape($Hwnd) } catch { } }
        try {
            # 只有剪贴板仍是本次微信写入的短链时才恢复，避免覆盖用户在等待期间新复制的内容。
            if ($short -and [System.Windows.Forms.Clipboard]::ContainsText()) {
                $currentText = ([System.Windows.Forms.Clipboard]::GetText()).Trim()
                if ($currentText -ceq $short) {
                    if ($hadText) { [System.Windows.Forms.Clipboard]::SetText($originalText) }
                    elseif ($originallyEmpty) { [System.Windows.Forms.Clipboard]::Clear() }
                } else {
                    Write-PopLog '等待期间剪贴板被其它程序改写，跳过恢复以免覆盖新内容。' 'WARN'
                }
            }
        } catch {
            Write-PopLog ('恢复剪贴板内容失败：' + $_.Exception.Message) 'WARN'
        }
    }
}

# 切到某个尚未解析的标签 -> 取“复制链接” -> 切回快照时的原标签。只在历史短链查找未命中时才会调用。
function Get-ShortArticleUrlByMenuForTab {
    param([IntPtr]$Hwnd, [int]$WindowPid, $Snapshot, $Tab)
    if ($null -eq $Snapshot -or [int]$Snapshot.OriginalIndex -lt 0) { return $null }
    $origIdx = [int]$Snapshot.OriginalIndex
    $targetIdx = [int]$Tab.Index
    $origUrl = [string]$Snapshot.ActiveAfter.Url
    try {
        $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
        $tabEls = Get-BrowserTabs $top
        if ($targetIdx -lt 0 -or $targetIdx -ge $tabEls.Length -or $origIdx -lt 0 -or $origIdx -ge $tabEls.Length) { return $null }
        $rect = $tabEls[$targetIdx].Current.BoundingRectangle
        if ($rect.Width -lt 8 -or $rect.Height -lt 8) { return $null }
        [void][WeChatPopoutNative]::ClickAtScreen($Hwnd, [int]($rect.Left + $rect.Width / 2), [int]($rect.Top + $rect.Height / 2))
        $activeOk = $false
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt 1400) {
            Start-Sleep -Milliseconds 35
            try {
                $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
                $doc = Get-ActiveDocument $top
                if ($null -ne $doc -and [string]$doc.Url -eq [string]$Tab.Url) { $activeOk = $true; break }
            } catch { }
        }
        if (-not $activeOk) { return $null }
        Start-Sleep -Milliseconds 80
        return Get-ShortArticleUrlViaMenu -Hwnd $Hwnd -WindowPid $WindowPid
    } catch {
        return $null
    } finally {
        # 无论成功失败都切回快照开始时的原标签
        try {
            $top2 = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
            $els2 = Get-BrowserTabs $top2
            if ($origIdx -ge 0 -and $origIdx -lt $els2.Length) {
                $rr = $els2[$origIdx].Current.BoundingRectangle
                if ($rr.Width -ge 8 -and $rr.Height -ge 8) {
                    [void][WeChatPopoutNative]::ClickAtScreen($Hwnd, [int]($rr.Left + $rr.Width / 2), [int]($rr.Top + $rr.Height / 2))
                    $sw2 = [System.Diagnostics.Stopwatch]::StartNew()
                    while ($sw2.ElapsedMilliseconds -lt 1200) {
                        Start-Sleep -Milliseconds 35
                        try {
                            $top2 = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
                            $d2 = Get-ActiveDocument $top2
                            if ($null -ne $d2 -and [string]$d2.Url -eq $origUrl) { break }
                        } catch { }
                    }
                }
            }
        } catch { }
    }
}

# 读取系统默认浏览器的 ProgId、可执行文件路径和进程名（只读注册表，不修改默认浏览器设置）。
function Get-DefaultBrowserInfo {
    try {
        $choice = Get-ItemProperty -LiteralPath 'HKCU:\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice' -ErrorAction Stop
        $progId = [string]$choice.ProgId
        if ([string]::IsNullOrWhiteSpace($progId)) { return $null }
        $cmdKey = 'Registry::HKEY_CLASSES_ROOT\' + $progId + '\shell\open\command'
        if (Test-Path -LiteralPath $cmdKey) {
            $cmd = [string](Get-ItemProperty -LiteralPath $cmdKey -ErrorAction Stop).'(default)'
            $exe = $null
            if ($cmd -match '"([^"]+\.exe)"') { $exe = $Matches[1] }
            elseif ($cmd -match '([^\s"]+\.exe)') { $exe = $Matches[1] }
            if (-not [string]::IsNullOrWhiteSpace($exe)) {
                $exe = [Environment]::ExpandEnvironmentVariables($exe)
                $leaf = [System.IO.Path]::GetFileNameWithoutExtension($exe).ToLowerInvariant()
                return [pscustomobject]@{
                    ProgId         = $progId
                    ExePath        = $exe
                    ProcessName    = $leaf
                    SupportsNewTab = ($leaf -eq 'msedge')
                }
            }
        }
    } catch { }
    return $null
}

# 超时关窗只用 .NET UI Automation 的标准窗口关闭接口，不直接调用底层进程/窗口消息 API。
function Close-BrowserWindowViaUia {
    param([IntPtr]$Hwnd)
    if (-not [WeChatPopoutNative]::IsAlive($Hwnd)) { return $false }
    try {
        $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
        if ($null -eq $top) { return $false }
        try {
            $wp = $top.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)
            if ($null -ne $wp) {
                $wp.Close()
                return $true
            }
        } catch { }
        # 极少数外壳不实现 WindowPattern 时，退而调用浏览器标题栏自带的“关闭”按钮（仍是 UIA 标准 Invoke）
        try {
            $buttonCond = New-Object System.Windows.Automation.PropertyCondition(
                [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
                [System.Windows.Automation.ControlType]::Button)
            $buttons = $top.FindAll([System.Windows.Automation.TreeScope]::Descendants, $buttonCond)
            foreach ($b in $buttons) {
                if ([string]$b.Current.Name -eq '关闭') {
                    $inv = $b.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
                    if ($null -ne $inv) { $inv.Invoke(); return $true }
                }
            }
        } catch { }
    } catch { }
    return $false
}

function Get-BrowserTabs {
    param($TopElement)
    $result = @()
    try {
        $strip = $TopElement.FindFirst(
            [System.Windows.Automation.TreeScope]::Descendants, $script:TabStripCondition)
        if ($null -ne $strip) {
            $found = $strip.FindAll(
                [System.Windows.Automation.TreeScope]::Descendants, $script:TabCondition)
            foreach ($t in $found) { $result += $t }
        }
    } catch { }
    return ,$result
}

# 当前激活标签页的网址：Chromium 的 Document 元素通过 ValuePattern 暴露页面 URL，
# 元素的 Name 是页面标题。
function Get-ActiveDocument {
    param($TopElement)
    try {
        $docs = $TopElement.FindAll(
            [System.Windows.Automation.TreeScope]::Descendants, $script:DocumentCondition)
        foreach ($d in $docs) {
            try {
                $vp = $d.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
                if ($null -ne $vp) {
                    $url = $vp.Current.Value
                    if (-not [string]::IsNullOrWhiteSpace($url)) {
                        return [pscustomobject]@{ Url = [string]$url; Title = [string]$d.Current.Name }
                    }
                }
            } catch { }
        }
    } catch { }
    return $null
}

# 依次点开每个标签读取 URL/标题，最后切回开始时的那个标签。
function Get-AllTabsSnapshot {
    param([IntPtr]$Hwnd)

    $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
    $tabEls = Get-BrowserTabs $top
    $count = $tabEls.Length
    if ($count -eq 0) { return $null }

    $original = Get-ActiveDocument $top
    if ($null -eq $original) { return $null }

    $items = New-Object System.Collections.ArrayList
    $origIndex = -1
    $lastDoc = $original

    for ($i = 0; $i -lt $count; $i++) {
        if (-not [WeChatPopoutNative]::IsAlive($Hwnd)) { return $null }
        $rect = $null
        try { $rect = $tabEls[$i].Current.BoundingRectangle } catch { $rect = $null }
        if ($null -eq $rect -or $rect.Width -lt 8 -or $rect.Height -lt 8) {
            [void]$items.Add([pscustomobject]@{ Index = $i; Url = ''; Title = '' })
            continue
        }

        $cx = [int]($rect.Left + $rect.Width / 2)
        $cy = [int]($rect.Top + $rect.Height / 2)
        $prev = $lastDoc
        if (-not [WeChatPopoutNative]::ClickAtScreen($Hwnd, $cx, $cy)) { return $null }

        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $doc = $null
        $changed = $false
        while ($sw.ElapsedMilliseconds -lt $SwitchTimeoutMs) {
            Start-Sleep -Milliseconds 30
            if (-not [WeChatPopoutNative]::IsAlive($Hwnd)) { return $null }
            try {
                $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
                $doc = Get-ActiveDocument $top
            } catch { $doc = $null }
            if ($null -ne $doc -and ($doc.Url -ne $prev.Url -or $doc.Title -ne $prev.Title)) {
                $changed = $true
                break
            }
        }

        if ($changed) {
            # 地址刚变化时 UIA 树可能还在刷新，稍等再取一次最终值
            Start-Sleep -Milliseconds 70
            try {
                $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
                $again = Get-ActiveDocument $top
                if ($null -ne $again) { $doc = $again }
            } catch { }
        } else {
            # 点到的可能本来就是当前标签（或两个标签 URL/标题完全相同），文档不变属正常
            Start-Sleep -Milliseconds 100
            if ($null -eq $doc) {
                try {
                    $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
                    $doc = Get-ActiveDocument $top
                } catch { }
            }
        }

        if ($null -eq $doc) { $doc = [pscustomobject]@{ Url = ''; Title = '' } }
        [void]$items.Add([pscustomobject]@{ Index = $i; Url = [string]$doc.Url; Title = [string]$doc.Title })
        $lastDoc = $doc
        if ($origIndex -lt 0 -and $doc.Url -eq $original.Url) { $origIndex = $i }
    }

    # 记录里再兜底找一次原标签
    if ($origIndex -lt 0) {
        for ($i = 0; $i -lt $items.Count; $i++) {
            if ($items[$i].Url -eq $original.Url) { $origIndex = $i; break }
        }
    }

    $restored = $false
    if ($count -eq 1) {
        $restored = $true
    } elseif ($origIndex -ge 0 -and $origIndex -lt $count) {
        try {
            $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
            $cur = Get-ActiveDocument $top
        } catch { $cur = $null }
        if ($null -ne $cur -and $cur.Url -eq $original.Url) {
            $restored = $true
        } else {
            $rect = $null
            try { $rect = $tabEls[$origIndex].Current.BoundingRectangle } catch { $rect = $null }
            if ($null -ne $rect -and $rect.Width -ge 8) {
                $cx = [int]($rect.Left + $rect.Width / 2)
                $cy = [int]($rect.Top + $rect.Height / 2)
                [void][WeChatPopoutNative]::ClickAtScreen($Hwnd, $cx, $cy)
                $sw = [System.Diagnostics.Stopwatch]::StartNew()
                while ($sw.ElapsedMilliseconds -lt $SwitchTimeoutMs) {
                    Start-Sleep -Milliseconds 30
                    try {
                        $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
                        $cur = Get-ActiveDocument $top
                    } catch { $cur = $null }
                    if ($null -ne $cur -and $cur.Url -eq $original.Url) { $restored = $true; break }
                }
            }
        }
    }

    $final = $null
    try {
        $top = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
        $final = Get-ActiveDocument $top
    } catch { $final = $null }
    if ($null -eq $final) { $final = $original }

    return [pscustomobject]@{
        Tabs          = $items
        OriginalIndex = $origIndex
        ActiveAfter   = $final
        Restored      = $restored
        TabCount      = $count
    }
}

function Get-WeChatBrowserHandles {
    $pids = @()
    foreach ($procName in @('WeChatAppEx', 'Weixin')) {
        foreach ($p in @(Get-Process -Name $procName -ErrorAction SilentlyContinue)) {
            $pids += [uint32]$p.Id
        }
    }
    if ($pids.Count -eq 0) { return ,@() }
    $found = [WeChatPopoutNative]::GetBrowserWindows([uint32[]]$pids)
    return ,@($found)
}

function Get-WindowStateKey {
    param([IntPtr]$Hwnd, [int]$WindowPid)
    return ('{0}:{1:X}' -f $WindowPid, $Hwnd.ToInt64())
}

# 状态文件只保存窗口句柄、时间与已外弹地址；普通网页地址可能带查询参数，只应留在本机。
function Save-PopState {
    # -Once 也保持只读，避免和正在运行的常驻监听并发覆盖同一个状态文件。
    if ($DryRun -or $Once) { return }
    try {
        $windows = [ordered]@{}
        foreach ($k in @($states.Keys | Sort-Object)) {
            $s = $states[$k]
            $popped = [string[]]@($s.Popped | Sort-Object)
            $windows[[string]$k] = [pscustomobject]@{
                Pid               = [int]$s.WindowPid
                HwndValue         = [int64]$s.HwndValue
                FirstSeenMs       = [int64]$s.FirstSeenMs
                CloseRequestedMs  = [int64]$s.CloseRequestedMs
                Initialized       = [bool]$s.Initialized
                TabCount          = [int]$s.TabCount
                ActiveKey         = [string]$s.ActiveKey
                Popped            = $popped
            }
        }
        $doc = [pscustomobject]@{
            Version   = 2
            SavedAtMs = [int64][DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
            Windows   = $windows
        }
        $json = $doc | ConvertTo-Json -Depth 6
        $target = $script:ResolvedStatePath
        $parent = [System.IO.Path]::GetDirectoryName($target)
        if ($parent -and -not (Test-Path -LiteralPath $parent)) {
            New-Item -ItemType Directory -Path $parent -Force | Out-Null
        }
        $tmp = $target + '.tmp'
        [System.IO.File]::WriteAllText($tmp, $json, (New-Object System.Text.UTF8Encoding($false)))
        Move-Item -LiteralPath $tmp -Destination $target -Force
    } catch {
        Write-PopLog ('保存状态文件失败：' + $_.Exception.Message) 'WARN'
    }
}

function Import-PopState {
    $loaded = @{}
    if (-not (Test-Path -LiteralPath $script:ResolvedStatePath)) { return $loaded }
    try {
        $raw = [System.IO.File]::ReadAllText($script:ResolvedStatePath, [System.Text.Encoding]::UTF8)
        if ([string]::IsNullOrWhiteSpace($raw)) { return $loaded }
        $obj = $raw | ConvertFrom-Json
        if ($null -eq $obj -or [int]$obj.Version -ne 2 -or $null -eq $obj.Windows) { throw '格式或版本不认识' }
        foreach ($prop in @($obj.Windows.PSObject.Properties)) {
            $name = [string]$prop.Name
            $v = $prop.Value
            $set = New-Object 'System.Collections.Generic.HashSet[string]'
            foreach ($u in @($v.Popped)) {
                if ($null -ne $u -and -not [string]::IsNullOrWhiteSpace([string]$u)) { [void]$set.Add([string]$u) }
            }
            $firstMs = [int64]$v.FirstSeenMs
            $loaded[$name] = @{
                Initialized      = [bool]$v.Initialized
                TabCount         = [int]$v.TabCount
                ActiveKey        = [string]$v.ActiveKey
                Title            = ''
                Popped           = $set
                Misses           = 0
                FirstSeenMs      = $firstMs
                CloseRequestedMs = [int64]$v.CloseRequestedMs
                CloseWarned      = $false
                FromDisk         = $true
                WindowPid        = [int]$v.Pid
                HwndValue        = [int64]$v.HwndValue
            }
        }
    } catch {
        Write-PopLog ('读取状态文件失败，本次按空状态启动：' + $_.Exception.Message) 'WARN'
        return @{}
    }
    return $loaded
}

$mutex = $null
$hasMutex = $false
$stopEvent = $null
$states = @{}
try {
    if (-not $Once) {
        $createdNew = $false
        $mutex = New-Object System.Threading.Mutex($true, 'Local\WeChatPopout.Watcher', [ref]$createdNew)
        if (-not $createdNew) {
            Write-PopLog '已经有一个微信网页外弹监听进程在运行，本次退出。'
            exit 0
        }
        $hasMutex = $true
        try {
            $createdStop = $false
            $stopEvent = New-Object System.Threading.EventWaitHandle($false, [System.Threading.EventResetMode]::ManualReset, 'Local\WeChatPopout.Stop', [ref]$createdStop)
            [void]$stopEvent.Reset()
        } catch {
            $stopEvent = $null
            Write-PopLog ('创建停止信号对象失败（不影响监听，但 Stop 脚本无法优雅通知）：' + $_.Exception.Message) 'WARN'
        }
    }

    $modeText = '持续监听'
    if ($Once) { $modeText = '单次扫描' }
    Write-PopLog ('=== 微信内置浏览器网页外弹 启动（{0}） ===' -f $modeText)
    if ($DryRun) { Write-PopLog 'DryRun 模式：只识别，不打开浏览器也不关闭窗口。' }
    Write-PopLog '后台外弹方式：普通 Start-Process 打开默认浏览器新标签，不调用强制置前/修改其它窗口焦点的 API。'
    if ($script:MaxAgeMs -gt 0) {
        Write-PopLog ('自动关窗：内置浏览器窗口首次发现后最多保留 {0} 小时（按窗口存在时长，不按空闲时长；到点用 UI Automation WindowPattern.Close 请求关闭）。' -f $MaxAgeHours)
    } else {
        Write-PopLog '自动关窗已禁用（MaxAgeHours=0）。'
    }
    if (-not $Once) { Write-PopLog ('每 {0} ms 检查一次；运行 Stop-WeChatPopout.cmd 或按 Ctrl+C 可正常停止。' -f $PollMs) }

    $states = Import-PopState
    if ($states.Count -gt 0) {
        Write-PopLog ('已从状态文件恢复 {0} 个窗口记录：{1}' -f $states.Count, $script:ResolvedStatePath)
    }

    # 只有命令行明确要求接管且状态里还没有的窗口，才把已有标签记为已外弹
    $adoptKeys = @{}
    if ($AdoptExisting) {
        foreach ($ih in @(Get-WeChatBrowserHandles)) {
            if ($ih -eq [IntPtr]::Zero) { continue }
            $ipid = [int][WeChatPopoutNative]::GetWindowProcessId($ih)
            $adoptKeys[(Get-WindowStateKey -Hwnd $ih -WindowPid $ipid)] = $true
        }
        if ($adoptKeys.Count -gt 0) {
            Write-PopLog ('-AdoptExisting：将接管启动时已存在的 {0} 个窗口，不重复外弹其中现有标签。' -f $adoptKeys.Count)
        }
    }

    # 公众号短链需要等微信写入 History 或菜单可取后才能稳定拿到；按窗口保存暂缓状态，不写进 JSON。
    $pendingByWindow = @{}
    while ($true) {
        $nowMs = [int64][DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        $handles = Get-WeChatBrowserHandles
        $aliveKeys = @{}

        foreach ($h in @($handles)) {
            if ($h -eq [IntPtr]::Zero) { continue }
            $windowPid = [int][WeChatPopoutNative]::GetWindowProcessId($h)
            $key = Get-WindowStateKey -Hwnd $h -WindowPid $windowPid
            $aliveKeys[$key] = $true
            $stateDirty = $false
            try {
                $top = [System.Windows.Automation.AutomationElement]::FromHandle($h)
                $tabEls = Get-BrowserTabs $top
                if ($tabEls.Length -eq 0) { continue }   # 不是带标签栏的内置浏览器，或界面尚未加载完
                $doc = Get-ActiveDocument $top
                if ($null -eq $doc) { continue }

                $activeKey = Convert-ToExternalUrl $doc.Url
                if ($null -eq $activeKey) { $activeKey = $doc.Url }

                $st = $null
                if ($states.ContainsKey($key)) {
                    $st = $states[$key]
                }
                if ($null -eq $st) {
                    $st = @{
                        Initialized      = $false
                        TabCount         = $tabEls.Length
                        ActiveKey        = $activeKey
                        Title            = $doc.Title
                        Popped           = (New-Object 'System.Collections.Generic.HashSet[string]')
                        Misses           = 0
                        FirstSeenMs      = $nowMs
                        CloseRequestedMs = [int64]0
                        CloseWarned      = $false
                        FromDisk         = $false
                        WindowPid        = $windowPid
                        HwndValue        = $h.ToInt64()
                    }
                    $states[$key] = $st
                    $stateDirty = $true
                } else {
                    $st.WindowPid = $windowPid
                    $st.HwndValue = $h.ToInt64()
                    if ([int64]$st.FirstSeenMs -le 0) {
                        $st.FirstSeenMs = $nowMs
                        $stateDirty = $true
                    }
                    $st.FromDisk = $false
                }
                $st.Misses = 0

                # ---- 超时自动关窗：达到 -MaxAgeHours 后通过 UIA 请求关闭整个内置浏览器窗口 ----
                $ageMs = $nowMs - [int64]$st.FirstSeenMs
                $ageHours = [math]::Round(([double]$ageMs / 3600000.0), 2)
                $closeDue = ($script:MaxAgeMs -gt 0 -and [int64]$st.FirstSeenMs -gt 0 -and $ageMs -ge $script:MaxAgeMs)
                if ($closeDue) {
                    if ($DryRun) {
                        if (-not $st.CloseWarned) {
                            Write-PopLog ('[DryRun] 窗口 0x{0:X} 已存在 {1} 小时，达到上限 {2} 小时：真正运行时会通过 UIAutomation WindowPattern.Close 关闭它。' -f $h.ToInt64(), $ageHours, $MaxAgeHours)
                            $st.CloseWarned = $true
                        }
                    } else {
                        $doRequest = $false
                        if ([int64]$st.CloseRequestedMs -eq 0) {
                            $doRequest = $true
                        } elseif (($nowMs - [int64]$st.CloseRequestedMs) -ge 30000) {
                            Write-PopLog ('窗口 0x{0:X} 上次关闭请求仍未生效，重试（可能卡在页面离开确认）。' -f $h.ToInt64()) 'WARN'
                            $doRequest = $true
                        }
                        if ($doRequest) {
                            $st.CloseRequestedMs = $nowMs
                            $st.CloseWarned = $false
                            $stateDirty = $true
                            $asked = Close-BrowserWindowViaUia -Hwnd $h
                            Write-PopLog ('窗口 0x{0:X} 已存在 {1} 小时，达到上限 {2} 小时：已通过 UI Automation 请求关闭整个内置浏览器窗口（{3}）。' -f $h.ToInt64(), $ageHours, $MaxAgeHours, $(if ($asked) { 'WindowPattern.Close 已发出' } else { '未能发出关闭请求' }))
                            if (-not $asked) { Write-PopLog 'UIA 关闭请求未发出（窗口可能已销毁或不支持 WindowPattern/关闭按钮）。' 'WARN' }
                            Save-PopState
                            $stateDirty = $false
                        } elseif (-not $st.CloseWarned -and ($nowMs - [int64]$st.CloseRequestedMs) -ge 3000) {
                            Write-PopLog ('窗口 0x{0:X} 发送关闭请求已 {1:N1} 秒但仍存在，可能等待页面确认或页面阻止离开；将每 30 秒重试。' -f $h.ToInt64(), (($nowMs - [int64]$st.CloseRequestedMs) / 1000.0)) 'WARN'
                            $st.CloseWarned = $true
                        }
                    }
                    continue   # 已到关闭时间，不再为它扫描/外弹新标签
                }

                # ---- 短链尚未就绪的窗口稍后重试；期间不发送四参数长链 ----------------
                $pending = $null
                if ($pendingByWindow.ContainsKey($key)) {
                    $cand = $pendingByWindow[$key]
                    if ([string]$cand.ActiveKey -ne $activeKey -or [int]$cand.TabCount -ne $tabEls.Length) {
                        $pendingByWindow.Remove($key)
                    } else {
                        $pending = $cand
                    }
                }
                $retryPending = $false
                if ($null -ne $pending) {
                    if ($nowMs -lt [int64]$pending.NextTryMs) { continue }
                    $pending.Attempts = [int]$pending.Attempts + 1
                    $retryPending = $true
                }

                # ---- 判定是否需要重新枚举标签 ----
                $needScan = $false
                $reason = ''
                if ($retryPending) {
                    $needScan = $true
                    $reason = '等待官方短链后重试（第 {0} 次）' -f [int]$pending.Attempts
                } elseif ($adoptKeys.ContainsKey($key) -and -not $st.Initialized) {
                    Write-PopLog ('接管已有窗口 0x{0:X}：读取现有标签并记为已处理，不重复打开。' -f $h.ToInt64())
                    $snap = Get-AllTabsSnapshot -Hwnd $h
                    if ($null -eq $snap) {
                        Write-PopLog '接管时读取标签失败，下一轮重试。' 'WARN'
                    } else {
                        $st.TabCount = $snap.TabCount
                        $finalKey = Convert-ToExternalUrl $snap.ActiveAfter.Url
                        if ($null -eq $finalKey) { $finalKey = $snap.ActiveAfter.Url }
                        $st.ActiveKey = $finalKey
                        $st.Title = $snap.ActiveAfter.Title
                        $adopted = 0
                        foreach ($tab in $snap.Tabs) {
                            if ([string]::IsNullOrWhiteSpace($tab.Url)) { continue }
                            $clean = Convert-ToExternalUrl $tab.Url
                            if ($null -eq $clean) { continue }
                            [void]$st.Popped.Add($clean)
                            $adopted++
                        }
                        $st.Initialized = $true
                        $stateDirty = $true
                        $adoptKeys.Remove($key)
                        if (-not $snap.Restored) { Write-PopLog ('警告：接管枚举后未能确认切回原标签（原索引 {0}）。' -f $snap.OriginalIndex) 'WARN' }
                        Write-PopLog ('已接管 {0} 个现有标签（不打开浏览器）；之后新增/导航的网页仍会后台外弹。' -f $adopted)
                    }
                } elseif ($st.Initialized) {
                    if ($st.TabCount -ne $tabEls.Length) {
                        $needScan = $true
                        $reason = ('标签数量变化 {0} → {1}' -f $st.TabCount, $tabEls.Length)
                    } elseif ($st.ActiveKey -ne $activeKey) {
                        if ($activeKey -match '^https?://' -and $st.Popped.Contains($activeKey)) {
                            # 只是切回一个已经外弹过的旧标签，不重复扫描
                            $st.ActiveKey = $activeKey
                            $st.Title = $doc.Title
                        } else {
                            $needScan = $true
                            $reason = '当前标签页或网址发生变化'
                        }
                    } elseif ($activeKey -match '^https://mp\.weixin\.qq\.com/s\?' -and -not $st.Popped.Contains($activeKey)) {
                        # 上次进程退出时正处于短链等待/尚未外弹：重启后继续解析，而不是永不处理或回退长链。
                        $needScan = $true
                        $reason = '继续解析尚未外弹的公众号短链'
                    }
                } else {
                    $needScan = $true
                    $reason = '发现内置浏览器窗口'
                }

                if ($needScan) {
                    Write-PopLog ('检测到窗口 0x{0:X}：{1}（{2} 个标签，当前「{3}」）' -f $h.ToInt64(), $reason, $tabEls.Length, (Get-ShortTitle $doc.Title))
                    $snap = Get-AllTabsSnapshot -Hwnd $h
                    if ($null -eq $snap) {
                        Write-PopLog '读取标签失败，下一轮重试。' 'WARN'
                        if ($null -ne $pending) { $pending.NextTryMs = [int64][DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() + 1000 }
                    } else {
                        $st.Initialized = $true
                        $st.TabCount = $snap.TabCount
                        $finalKey = Convert-ToExternalUrl $snap.ActiveAfter.Url
                        if ($null -eq $finalKey) { $finalKey = $snap.ActiveAfter.Url }
                        $st.ActiveKey = $finalKey
                        $st.Title = $snap.ActiveAfter.Title
                        $stateDirty = $true
                        if (-not $snap.Restored) {
                            Write-PopLog ('警告：未能确认切回原标签（原索引 {0}）。' -f $snap.OriginalIndex) 'WARN'
                        }

                        # 公众号文章优先使用微信内置浏览器 History 里记录的官方短链 /s/<短码>；
                        # 这才是微信“用默认浏览器打开”同源的公开链接。暂时找不到时等 History 入库或菜单补取；
                        # 默认绝不先发会触发风控的四参数规范长链，只有显式 -AllowLongLinkFallback 才使用它。
                        $shortLinkMap = @{}
                        $hasWeChatArticle = $false
                        foreach ($t in $snap.Tabs) {
                            if (-not [string]::IsNullOrWhiteSpace($t.Url) -and $t.Url -match '^https://mp\.weixin\.qq\.com/s(?:\?|$)') { $hasWeChatArticle = $true; break }
                        }
                        if ($hasWeChatArticle) { $shortLinkMap = Get-WeChatShortLinkMap }

                        $queue = New-Object System.Collections.ArrayList
                        $queuedKeys = New-Object 'System.Collections.Generic.HashSet[string]'
                        $unresolvedArticles = New-Object System.Collections.ArrayList
                        $currentAttempt = if ($null -ne $pending) { [int]$pending.Attempts } else { 1 }
                        $waitSoFarMs = if ($null -ne $pending) { [int64][DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - [int64]$pending.SinceMs } else { [int64]0 }
                        foreach ($tab in $snap.Tabs) {
                            if ([string]::IsNullOrWhiteSpace($tab.Url)) {
                                Write-PopLog ('  标签#{0} 无法读取地址，跳过。' -f ($tab.Index + 1)) 'WARN'
                                continue
                            }
                            if (Test-WeChatInternalPageUrl $tab.Url) {
                                Write-PopLog ('  标签#{0}「{1}」仍停在微信内部入口页 /s/index.html，等待真实文章地址，暂不外弹。' -f ($tab.Index + 1), (Get-ShortTitle $tab.Title))
                                continue
                            }
                            $clean = Convert-ToExternalUrl $tab.Url
                            if ($null -eq $clean) {
                                Write-PopLog ('  标签#{0}「{1}」不是 http/https 网页，跳过。' -f ($tab.Index + 1), (Get-ShortTitle $tab.Title))
                                continue
                            }
                            $canonicalClean = $clean
                            # 已经因为等待超时而放弃（或已成功外弹）的规范地址不再反复切换标签/开菜单。
                            if ($st.Popped.Contains($canonicalClean)) {
                                if ($st.Popped.Add($clean)) { $stateDirty = $true }
                                continue
                            }
                            if ($clean -match '^https://mp\.weixin\.qq\.com/s\?') {
                                $resolved = Resolve-ExternalArticleUrl -CanonicalUrl $clean -Title $tab.Title -ShortLinkMap $shortLinkMap
                                if ($resolved -ne $clean) {
                                    $clean = $resolved
                                } else {
                                    # 历史未命中（特殊内容页/标题不一致）：用该标签自己的“复制链接”取官方短链
                                    $viaMenu = Get-ShortArticleUrlByMenuForTab -Hwnd $h -WindowPid $windowPid -Snapshot $snap -Tab $tab
                                    if (-not [string]::IsNullOrWhiteSpace($viaMenu)) {
                                        $clean = $viaMenu
                                        Write-PopLog ('  （历史未收录「{0}」，已用微信菜单“复制链接”补取 /s/ 短链）' -f (Get-ShortTitle $tab.Title))
                                    } elseif ($AllowLongLinkFallback) {
                                        Write-PopLog ('  提示：无法取得「{0}」的 /s/ 短链，按 -AllowLongLinkFallback 退回四参数规范链接。' -f (Get-ShortTitle $tab.Title)) 'WARN'
                                    } else {
                                        [void]$unresolvedArticles.Add([pscustomobject]@{ CanonicalUrl = $canonicalClean; Title = $tab.Title })
                                        $waitLevel = if ($currentAttempt -le 1) { 'WARN' } else { 'INFO' }
                                        Write-PopLog ('  仍拿不到「{0}」的官方 /s/ 短链（已等 {1:N1} 秒）；暂不外弹，不回退会触发风控的长链。' -f (Get-ShortTitle $tab.Title), ($waitSoFarMs / 1000.0)) $waitLevel
                                        continue
                                    }
                                }
                            }
                            Write-PopLog ('  标签#{0}「{1}」 → {2}' -f ($tab.Index + 1), (Get-ShortTitle $tab.Title), $clean)
                            # 微信 UIA 原始地址（规范长链）和实际交给浏览器的 /s/ 短链都记入去重集合；切回旧标签时不再重复扫描
                            if ($st.Popped.Contains($clean) -or $st.Popped.Contains($canonicalClean)) {
                                if ($st.Popped.Add($clean)) { $stateDirty = $true }
                                if ($st.Popped.Add($canonicalClean)) { $stateDirty = $true }
                                continue
                            }
                            if ($queuedKeys.Contains($clean) -or $queuedKeys.Contains($canonicalClean)) { continue }
                            [void]$queuedKeys.Add($clean)
                            [void]$queuedKeys.Add($canonicalClean)
                            [void]$queue.Add([pscustomobject]@{ Url = $clean; CanonicalUrl = $canonicalClean; Title = $tab.Title })
                        }

                        $openedCount = 0
                        $browser = $null
                        $launchMode = '系统默认浏览器 (Start-Process URL)'
                        if (-not $DryRun -and $queue.Count -gt 0) {
                            $browser = Get-DefaultBrowserInfo
                            if ($null -ne $browser) {
                                if ($browser.SupportsNewTab) { $launchMode = 'msedge --new-tab' }
                                Write-PopLog ('默认浏览器：{0}（进程 {1}，后台打开方式：{2}）' -f $browser.ExePath, $browser.ProcessName, $launchMode)
                            } else {
                                Write-PopLog '无法从注册表识别默认浏览器，将退回系统 Shell 按文件关联打开网址。' 'WARN'
                            }
                        }
                        for ($qi = 0; $qi -lt $queue.Count; $qi++) {
                            $item = $queue[$qi]
                            if ($DryRun) {
                                Write-PopLog ('  [DryRun] 将在后台交给默认浏览器：{0}' -f $item.Url)
                                [void]$st.Popped.Add($item.Url)
                                [void]$st.Popped.Add([string]$item.CanonicalUrl)
                                continue
                            }
                            try {
                                if ($null -ne $browser -and $browser.SupportsNewTab) {
                                    # 普通 PowerShell 启动命令：把 --new-tab 和 URL 作为 msedge.exe 的参数，不加启动参数去抢前台
                                    Start-Process -FilePath $browser.ExePath -ArgumentList @('--new-tab', $item.Url) -ErrorAction Stop
                                } else {
                                    Start-Process -FilePath $item.Url -ErrorAction Stop
                                }
                                [void]$st.Popped.Add($item.Url)
                                [void]$st.Popped.Add([string]$item.CanonicalUrl)
                                $openedCount++
                                $stateDirty = $true
                                Write-PopLog ('  → 已交给默认浏览器（{0}）：{1}' -f $launchMode, $item.Url)
                            } catch {
                                Write-PopLog ('  打开失败：{0}（{1}）' -f $item.Url, $_.Exception.Message) 'ERROR'
                            }
                            if ($qi -lt ($queue.Count - 1) -and $OpenDelayMs -gt 0) {
                                # 拉开一小段间隔，降低微信风控对外部浏览器批量请求触发验证的概率
                                Start-Sleep -Milliseconds $OpenDelayMs
                            }
                        }
                        if ($openedCount -gt 0 -and -not $DryRun) {
                            Write-PopLog ('后台外弹：本批已提交 {0} 个网址，通过普通 Start-Process 启动，没有调用强制置前 API。' -f $openedCount)
                        }
                        if ($queue.Count -eq 0) { Write-PopLog '  没有需要新开的网页。' }

                        # ---- 管理短链等待：默认等到官方短链，超时放弃而不是发长链 ----
                        if ($unresolvedArticles.Count -gt 0) {
                            if ($Once) {
                                Write-PopLog ('单次扫描不跨轮等待微信写入官方短链：本次暂缓 {0} 个公众号标签，未发送长链；持续监听会自动重试。' -f $unresolvedArticles.Count) 'WARN'
                                $pendingByWindow.Remove($key)
                            } else {
                                $attemptFinishedMs = [int64][DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
                                if ($null -eq $pending) {
                                    $p = @{
                                        ActiveKey = $activeKey
                                        TabCount  = $tabEls.Length
                                        SinceMs   = $nowMs
                                        Attempts  = 1
                                        NextTryMs = [int64]0
                                    }
                                } else {
                                    $p = $pending
                                }
                                $waitMs = $attemptFinishedMs - [int64]$p.SinceMs
                                if ($waitMs -ge $ShortLinkWaitMs) {
                                    Write-PopLog ('等待 {0:N1} 秒仍拿不到 {1} 个公众号标签的官方 /s/ 短链：放弃本次外弹，不发送会触发风控的四参数长链。' -f ($waitMs / 1000.0), $unresolvedArticles.Count) 'WARN'
                                    foreach ($un in $unresolvedArticles) {
                                        if ($st.Popped.Add([string]$un.CanonicalUrl)) { $stateDirty = $true }
                                    }
                                    $pendingByWindow.Remove($key)
                                } else {
                                    $delayMs = [int64][math]::Min(2500, 800 + 400 * [int]$p.Attempts)
                                    $p.NextTryMs = $attemptFinishedMs + $delayMs
                                    $pendingByWindow[$key] = $p
                                    Write-PopLog ('  {0:N1} 秒后重试解析官方短链（已等待 {1:N1} 秒，最多等 {2:N1} 秒；期间不会回退长链）。' -f ($delayMs / 1000.0), ($waitMs / 1000.0), ($ShortLinkWaitMs / 1000.0))
                                }
                            }
                        } elseif ($pendingByWindow.ContainsKey($key)) {
                            $pendingByWindow.Remove($key)
                        }
                    }
                }

                if ($stateDirty -and -not $DryRun) {
                    Save-PopState
                    $stateDirty = $false
                }
            } catch [System.Windows.Automation.ElementNotAvailableException] {
                # 窗口在读取过程中关闭了，下一轮自动清理
            } catch {
                Write-PopLog ('窗口 0x{0:X} 处理异常：{1}' -f $h.ToInt64(), $_.Exception.Message) 'WARN'
            }
        }

        # 连续几轮看不到才清理状态，避免 UIA 偶发失败导致重复外弹
        $stateRemoved = $false
        foreach ($k in @($states.Keys)) {
            if (-not $aliveKeys.ContainsKey($k)) {
                $s = $states[$k]
                $s.Misses = [int]$s.Misses + 1
                if ($s.Misses -ge 3) {
                    if ([int64]$s.CloseRequestedMs -gt 0) {
                        Write-PopLog ('窗口 {0} 已在关闭请求后关闭，清理状态。' -f $k)
                    } else {
                        Write-PopLog ('窗口 {0} 已关闭，清理状态。' -f $k)
                    }
                    $states.Remove($k)
                    if ($pendingByWindow.ContainsKey($k)) { $pendingByWindow.Remove($k) }
                    $stateRemoved = $true
                }
            }
        }
        if ($stateRemoved -and -not $DryRun) { Save-PopState }

        if ($Once) { break }
        if ($null -ne $stopEvent) {
            if ($stopEvent.WaitOne($PollMs)) {
                Write-PopLog '收到停止信号，监听正常退出。'
                break
            }
        } else {
            Start-Sleep -Milliseconds $PollMs
        }
    }
} finally {
    if ($null -ne $stopEvent) {
        try { $stopEvent.Dispose() } catch { }
    }
    if ($hasMutex -and $null -ne $mutex) {
        try { $mutex.ReleaseMutex() } catch { }
        try { $mutex.Dispose() } catch { }
    }
}

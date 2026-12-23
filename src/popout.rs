use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{c_char, c_int, c_void};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER,
    KEY_QUERY_VALUE, REG_VALUE_TYPE,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, UIA_ValuePatternId,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SW_SHOWNORMAL as SW_SHOW};

use crate::server::AppState;
use crate::wechat_watch::{
    browser_tabs_for_popout, copy_link_via_context_menu, current_class, current_control_type,
    current_name, is_document_element, post_mouse, wechat_windows, BrowserTab, MouseButton,
};

const POLL_INTERVAL: Duration = Duration::from_millis(600);
const STATE_VERSION: u32 = 3;
const TAB_CLOSE_RETRY_MS: i64 = 2_000;
const TAB_CLOSE_CONFIRM_MS: u64 = 1_200;
const MAX_TAB_CLOSES_PER_TICK: usize = 8;

#[derive(Clone, Debug)]
struct PopoutConfig {
    switch_timeout: Duration,
    open_delay: Duration,
    short_link_wait_ms: i64,
    allow_long_fallback: bool,
    poll_interval: Duration,
}

impl Default for PopoutConfig {
    fn default() -> Self {
        Self {
            switch_timeout: Duration::from_millis(1500),
            open_delay: Duration::from_millis(1500),
            short_link_wait_ms: 20_000,
            allow_long_fallback: false,
            poll_interval: POLL_INTERVAL,
        }
    }
}

impl PopoutConfig {
    fn from_env() -> Self {
        let mut config = Self::default();
        if let Ok(value) = std::env::var("WXCLIP_POPOUT_WAIT_MS") {
            if let Ok(ms) = value.parse::<i64>() {
                config.short_link_wait_ms = ms.clamp(2000, 120_000);
            }
        }
        if std::env::var("WXCLIP_POPOUT_ALLOW_LONG_FALLBACK").as_deref() == Ok("1") {
            config.allow_long_fallback = true;
        }
        config
    }
}

#[derive(Clone, Debug, Default)]
struct Doc {
    url: String,
    title: String,
}

#[derive(Clone, Debug)]
struct TabInfo {
    index: usize,
    url: String,
    title: String,
    x: i32,
    y: i32,
}

#[derive(Clone, Debug)]
struct Snapshot {
    tabs: Vec<TabInfo>,
    original_index: Option<usize>,
    active_after: Doc,
    restored: bool,
    tab_count: usize,
}

#[derive(Clone, Debug)]
struct Pending {
    active_key: String,
    tab_count: usize,
    since_ms: i64,
    attempts: u32,
    next_try_ms: i64,
}

#[derive(Clone, Debug)]
struct WindowMemo {
    pid: u32,
    hwnd: i64,
    initialized: bool,
    tab_count: usize,
    active_key: String,
    misses: u32,
    popped: HashSet<String>,
    pending: Option<Pending>,
}

impl WindowMemo {
    fn new(pid: u32, hwnd: i64, tab_count: usize, active_key: String) -> Self {
        Self {
            pid,
            hwnd,
            initialized: false,
            tab_count,
            active_key,
            misses: 0,
            popped: HashSet::new(),
            pending: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct StateFile {
    #[serde(rename = "Version")]
    version: u32,
    #[serde(rename = "SavedAtMs")]
    saved_at_ms: i64,
    #[serde(rename = "Windows")]
    windows: BTreeMap<String, WindowDto>,
    #[serde(rename = "TabTimers", default)]
    tab_timers: BTreeMap<String, TabTimerDto>,
}

#[derive(Serialize, Deserialize)]
struct WindowDto {
    #[serde(rename = "Pid")]
    pid: u32,
    #[serde(rename = "HwndValue")]
    hwnd_value: i64,
    #[serde(rename = "Initialized")]
    initialized: bool,
    #[serde(rename = "TabCount")]
    tab_count: usize,
    #[serde(rename = "ActiveKey")]
    active_key: String,
    #[serde(rename = "Popped")]
    popped: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct TabTimerDto {
    #[serde(rename = "FirstSeenMs")]
    first_seen_ms: i64,
}

/// 运行时计时；只有首次发现时间写入状态文件，失败重试和消失计数不持久化。
#[derive(Clone, Debug)]
struct TabTimer {
    first_seen_ms: i64,
    misses: u32,
    last_close_attempt_ms: i64,
}

fn tab_timer_key(pid: u32, hwnd_value: i64, runtime_id: &[i32]) -> String {
    let ids: Vec<String> = runtime_id
        .iter()
        .map(|id| format!("{:08X}", *id as u32))
        .collect();
    format!("{pid}:{hwnd_value:X}:{}", ids.join("."))
}

fn timer_is_due(timer: &TabTimer, now_ms: i64, timeout_ms: i64) -> bool {
    timeout_ms > 0
        && now_ms.saturating_sub(timer.first_seen_ms) >= timeout_ms
        && (timer.last_close_attempt_ms == 0
            || now_ms.saturating_sub(timer.last_close_attempt_ms) >= TAB_CLOSE_RETRY_MS)
}

/// 合并一轮实际看到的标签页：新标签开始计时，连续三轮消失的标签丢弃计时。
fn reconcile_tab_timers(
    timers: &mut BTreeMap<String, TabTimer>,
    visible: &HashSet<String>,
    now_ms: i64,
) -> bool {
    let mut dirty = false;
    for key in visible {
        match timers.get_mut(key) {
            Some(timer) => timer.misses = 0,
            None => {
                timers.insert(
                    key.clone(),
                    TabTimer {
                        first_seen_ms: now_ms,
                        misses: 0,
                        last_close_attempt_ms: 0,
                    },
                );
                dirty = true;
            }
        }
    }
    let mut remove = Vec::new();
    for (key, timer) in timers.iter_mut() {
        if !visible.contains(key) {
            timer.misses = timer.misses.saturating_add(1);
            if timer.misses >= 3 {
                remove.push(key.clone());
            }
        }
    }
    for key in remove {
        timers.remove(&key);
        dirty = true;
    }
    dirty
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 公众号文章长链清理为四个公开文章标识参数；`/s/<短码>` 只保留路径。
pub(crate) fn clean_external_url(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let uri = url::Url::parse(text).ok()?;
    if uri.scheme() != "http" && uri.scheme() != "https" {
        return None;
    }
    if uri.host_str().map(str::to_ascii_lowercase).as_deref() != Some("mp.weixin.qq.com") {
        return Some(text.to_string());
    }
    let path = uri.path();
    if path == "/s" || path == "/s/" {
        let query = uri.query().unwrap_or("");
        let mut params: HashMap<&str, &str> = HashMap::new();
        for pair in query.split('&').filter(|part| !part.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            params.entry(key).or_insert(value);
        }
        let ids = ["__biz", "mid", "idx", "sn"];
        if ids
            .iter()
            .all(|key| params.get(key).is_some_and(|value| !value.is_empty()))
        {
            let kept: Vec<String> = ids
                .iter()
                .map(|key| format!("{key}={}", params[key]))
                .collect();
            return Some(format!("https://mp.weixin.qq.com/s?{}", kept.join("&")));
        }
    } else if path.starts_with("/s/") && path.len() > 3 {
        return Some(format!("https://mp.weixin.qq.com{path}"));
    }
    let drop: HashSet<&str> = [
        "pass_ticket",
        "key",
        "uin",
        "exportkey",
        "acctmode",
        "wx_header",
        "req_id",
        "clicktime",
        "enterid",
        "flutter_pos",
        "biz_enter_id",
        "ranksessionid",
        "ascene",
        "devicetype",
        "version",
        "nettype",
        "abtest_cookie",
        "fontScale",
        "subscene",
        "scene",
        "chksm",
    ]
    .into_iter()
    .collect();
    let kept: Vec<&str> = uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let key = pair.split_once('=').map(|(key, _)| key).unwrap_or(pair);
            !drop.contains(key)
        })
        .collect();
    if kept.is_empty() {
        Some(format!("{}://{}{}", uri.scheme(), uri.host_str()?, path))
    } else {
        Some(format!(
            "{}://{}{}?{}",
            uri.scheme(),
            uri.host_str()?,
            path,
            kept.join("&")
        ))
    }
}

fn is_official_short_link(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://mp.weixin.qq.com/s/") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_long_article(url: &str) -> bool {
    url.starts_with("https://mp.weixin.qq.com/s?")
}

/// 微信内置浏览器刚打开文章时的内部入口壳，不是公开文章链接。
pub(crate) fn is_internal_page_url(raw: &str) -> bool {
    let Ok(uri) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(uri.scheme(), "http" | "https")
        || uri
            .host_str()
            .map(|host| !host.eq_ignore_ascii_case("mp.weixin.qq.com"))
            .unwrap_or(true)
    {
        return false;
    }
    matches!(
        uri.path().to_ascii_lowercase().as_str(),
        "/s/index.html" | "/s/index.htm"
    )
}

fn normalize_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .filter(|c| !matches!(*c, '\u{200B}'..='\u{200D}' | '\u{FEFF}'))
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn find_short_link<'a>(title: &str, map: &'a HashMap<String, String>) -> Option<&'a str> {
    if map.is_empty() {
        return None;
    }
    let norm = normalize_title(title);
    if norm.is_empty() {
        return None;
    }
    if let Some(url) = map.get(&norm) {
        if is_official_short_link(url) {
            return Some(url);
        }
    }
    let trimmed = norm.trim_end();
    let stem = trimmed
        .strip_suffix('…')
        .or_else(|| trimmed.strip_suffix("..."))
        .unwrap_or(trimmed)
        .trim_end();
    if stem.chars().count() < 12 {
        return None;
    }
    let mut candidate: Option<&str> = None;
    for (key, url) in map {
        if key.len() <= stem.len() || !key.starts_with(stem) || !is_official_short_link(url) {
            continue;
        }
        match candidate {
            None => candidate = Some(url.as_str()),
            Some(previous) if previous != url => return None,
            _ => {}
        }
    }
    candidate
}

#[cfg(test)]
fn resolve_external_url<'a>(
    canonical: &'a str,
    title: &str,
    map: &'a HashMap<String, String>,
) -> &'a str {
    if !is_long_article(canonical) {
        return canonical;
    }
    find_short_link(title, map).unwrap_or(canonical)
}

// ---------- Windows 默认浏览器 ----------

#[derive(Clone, Debug)]
struct BrowserInfo {
    exe: String,
    is_edge: bool,
}

fn read_reg_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        let subkey_w = wide(subkey);
        if RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        ) != windows::Win32::Foundation::ERROR_SUCCESS
        {
            return None;
        }
        let value_w = wide(value);
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let mut code = RegQueryValueExW(
            key,
            PCWSTR(value_w.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        );
        if code != windows::Win32::Foundation::ERROR_SUCCESS || size < 2 {
            let _ = RegCloseKey(key);
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        code = RegQueryValueExW(
            key,
            PCWSTR(value_w.as_ptr()),
            None,
            Some(&mut kind),
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        );
        let _ = RegCloseKey(key);
        if code != windows::Win32::Foundation::ERROR_SUCCESS {
            return None;
        }
        let units: Vec<u16> = buffer
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect();
        String::from_utf16(&units).ok()
    }
}

fn exe_from_command(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        return rest.find('"').map(|end| rest[..end].to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    let end = lower.find(".exe")? + 4;
    Some(trimmed[..end].to_string())
}

fn default_browser() -> Option<BrowserInfo> {
    let prog_id = read_reg_string(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        "ProgId",
    )?;
    let command = read_reg_string(
        HKEY_CLASSES_ROOT,
        &format!(r"{prog_id}\shell\open\command"),
        "",
    )?;
    let exe = exe_from_command(&command)?;
    let stem = Path::new(&exe)
        .file_stem()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    Some(BrowserInfo {
        exe,
        is_edge: stem == "msedge",
    })
}

fn launch_url(browser: Option<&BrowserInfo>, url: &str) -> Result<(), String> {
    if let Some(browser) = browser.filter(|browser| browser.is_edge) {
        Command::new(&browser.exe)
            .arg("--new-tab")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW：只是启动 Edge 的参数，不创建黑框
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    } else {
        let url_w = wide(url);
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(url_w.as_ptr()),
                None,
                None,
                SW_SHOW,
            )
        };
        if result.0 as isize <= 32 {
            Err(format!("ShellExecuteW returned {}", result.0 as isize))
        } else {
            Ok(())
        }
    }
}

// ---------- 微信 History（winsqlite3.dll 动态加载，只读） ----------

type SqliteOpenV2 =
    unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_void) -> c_int;
type SqliteClose = unsafe extern "C" fn(*mut c_void) -> c_int;
type SqlitePrepareV2 = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type SqliteStep = unsafe extern "C" fn(*mut c_void) -> c_int;
type SqliteColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
type SqliteColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type SqliteFinalize = unsafe extern "C" fn(*mut c_void) -> c_int;

struct SqliteApi {
    module: HMODULE,
    open_v2: SqliteOpenV2,
    close: SqliteClose,
    prepare_v2: SqlitePrepareV2,
    step: SqliteStep,
    column_text: SqliteColumnText,
    column_bytes: SqliteColumnBytes,
    finalize: SqliteFinalize,
}

unsafe fn sqlite_symbol<T: Copy>(module: HMODULE, name: &[u8]) -> Result<T, String> {
    let proc = GetProcAddress(module, PCSTR(name.as_ptr()))
        .ok_or_else(|| format!("winsqlite3 缺少 {}", String::from_utf8_lossy(name)))?;
    Ok(std::mem::transmute_copy(&proc))
}

impl SqliteApi {
    unsafe fn load() -> Result<Self, String> {
        let module = LoadLibraryW(w!("winsqlite3.dll")).map_err(|err| err.to_string())?;
        macro_rules! sym {
            ($name:literal) => {
                (sqlite_symbol(module, concat!($name, "\0").as_bytes())?)
            };
        }
        Ok(Self {
            module,
            open_v2: sym!("sqlite3_open_v2"),
            close: sym!("sqlite3_close"),
            prepare_v2: sym!("sqlite3_prepare_v2"),
            step: sym!("sqlite3_step"),
            column_text: sym!("sqlite3_column_text"),
            column_bytes: sym!("sqlite3_column_bytes"),
            finalize: sym!("sqlite3_finalize"),
        })
    }

    unsafe fn query_short_links(&self, db_path: &Path) -> Result<Vec<(String, String)>, String> {
        let mut path = db_path.to_string_lossy().as_bytes().to_vec();
        path.push(0);
        let mut db: *mut c_void = std::ptr::null_mut();
        let rc = (self.open_v2)(path.as_ptr() as *const c_char, &mut db, 1, std::ptr::null());
        if rc != 0 {
            if !db.is_null() {
                let _ = (self.close)(db);
            }
            return Err(format!("打开历史副本失败 rc={rc}"));
        }
        let sql = concat!(
            "SELECT url,title FROM urls WHERE url LIKE 'https://mp.weixin.qq.com/s/%' ",
            "ORDER BY last_visit_time DESC LIMIT 800\0"
        );
        let mut stmt: *mut c_void = std::ptr::null_mut();
        let mut tail: *const c_char = std::ptr::null();
        let rc = (self.prepare_v2)(
            db,
            sql.as_ptr() as *const c_char,
            sql.len() as c_int,
            &mut stmt,
            &mut tail,
        );
        if rc != 0 {
            let _ = (self.close)(db);
            return Err(format!("读取历史表失败 rc={rc}"));
        }
        let mut rows = Vec::new();
        loop {
            let rc = (self.step)(stmt);
            if rc == 100 {
                let mut pair = [String::new(), String::new()];
                for (index, slot) in pair.iter_mut().enumerate() {
                    let ptr = (self.column_text)(stmt, index as c_int);
                    let n = (self.column_bytes)(stmt, index as c_int);
                    if !ptr.is_null() && n > 0 {
                        *slot =
                            String::from_utf8_lossy(std::slice::from_raw_parts(ptr, n as usize))
                                .into_owned();
                    }
                }
                rows.push((pair[0].clone(), pair[1].clone()));
            } else if rc == 101 {
                break;
            } else {
                let _ = (self.finalize)(stmt);
                let _ = (self.close)(db);
                return Err(format!("遍历历史失败 rc={rc}"));
            }
        }
        let _ = (self.finalize)(stmt);
        let _ = (self.close)(db);
        Ok(rows)
    }
}

impl Drop for SqliteApi {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.module);
        }
    }
}

fn wechat_history_path() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("APPDATA")?)
        .join("Tencent")
        .join("xwechat")
        .join("radium")
        .join("web")
        .join("profiles");
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(base).ok()?.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("multitab_") {
            continue;
        }
        let history = entry.path().join("History");
        let Ok(meta) = std::fs::metadata(&history) else {
            continue;
        };
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if best.as_ref().is_none_or(|(old, _)| modified > *old) {
            best = Some((modified, history));
        }
    }
    best.map(|(_, path)| path)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn get_short_link_map() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(history) = wechat_history_path() else {
        return map;
    };
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = std::env::temp_dir().join(format!(
        "wechat-popout-history-{}-{}-{}.sqlite",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed),
        unique
    ));
    let result = (|| -> Result<Vec<(String, String)>, String> {
        std::fs::copy(&history, &temp).map_err(|err| format!("复制微信历史失败：{err}"))?;
        let api = unsafe { SqliteApi::load()? };
        unsafe { api.query_short_links(&temp) }
    })();
    let _ = std::fs::remove_file(&temp);
    let rows = match result {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!("读取微信历史短链失败，本次改由菜单补取并等待重试：{err}");
            return map;
        }
    };
    let mut ambiguous = HashSet::new();
    for (url, title) in rows {
        let url = url.trim();
        let title = normalize_title(&title);
        if title.is_empty() || !is_official_short_link(url) {
            continue;
        }
        match map.get(&title) {
            None => {
                map.insert(title, url.to_string());
            }
            Some(existing) if existing != url => {
                ambiguous.insert(title);
            }
            _ => {}
        }
    }
    for title in ambiguous {
        map.remove(&title);
    }
    map
}

// ---------- UI Automation ----------

fn read_document(
    automation: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    hwnd: HWND,
) -> Option<Doc> {
    let root = unsafe { automation.ElementFromHandle(hwnd) }.ok()?;
    let mut seen = 0u32;
    find_document(walker, &root, &mut seen)
}

fn find_document(
    walker: &IUIAutomationTreeWalker,
    element: &IUIAutomationElement,
    seen: &mut u32,
) -> Option<Doc> {
    *seen += 1;
    if *seen > 600 {
        return None;
    }
    if is_document_element(&current_class(element), current_control_type(element)) {
        let value: windows::core::Result<IUIAutomationValuePattern> =
            unsafe { element.GetCurrentPatternAs(UIA_ValuePatternId) };
        if let Ok(pattern) = value {
            let url = unsafe { pattern.CurrentValue() }
                .ok()
                .map(|value| crate::wechat_watch::bstr_string(&value))
                .unwrap_or_default();
            if !url.trim().is_empty() {
                return Some(Doc {
                    url,
                    title: current_name(element),
                });
            }
        }
    }
    let mut child = unsafe { walker.GetFirstChildElement(element) }.ok();
    while let Some(node) = child {
        if let Some(found) = find_document(walker, &node, seen) {
            return Some(found);
        }
        child = unsafe { walker.GetNextSiblingElement(&node) }.ok();
    }
    None
}

fn take_snapshot(
    automation: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    hwnd: HWND,
    timeout: Duration,
) -> Option<Snapshot> {
    let browser_tabs = browser_tabs_for_popout(automation, walker, hwnd);
    let points: Vec<(i32, i32)> = browser_tabs.iter().map(|tab| (tab.x, tab.y)).collect();
    if points.is_empty() {
        return None;
    }
    let original = read_document(automation, walker, hwnd)?;
    let mut tabs = Vec::with_capacity(points.len());
    let mut original_index = None;
    let mut last_doc = original.clone();
    for (index, &(x, y)) in points.iter().enumerate() {
        let previous = last_doc.clone();
        post_mouse(hwnd, x, y, MouseButton::Left);
        let started = Instant::now();
        let mut doc: Option<Doc> = None;
        let mut last_seen: Option<Doc> = None;
        let mut changed = false;
        while started.elapsed() < timeout {
            thread::sleep(Duration::from_millis(30));
            if let Some(current) = read_document(automation, walker, hwnd) {
                let differs = current.url != previous.url || current.title != previous.title;
                last_seen = Some(current.clone());
                if differs {
                    doc = Some(current);
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            // 地址刚变化时 UIA 树可能还在刷新，稍等再取一次最终值。
            thread::sleep(Duration::from_millis(70));
            if let Some(again) = read_document(automation, walker, hwnd) {
                doc = Some(again);
            }
        } else {
            thread::sleep(Duration::from_millis(100));
            if doc.is_none() {
                doc = read_document(automation, walker, hwnd).or(last_seen);
            }
        }
        let doc = doc.unwrap_or_default();
        if original_index.is_none() && !doc.url.is_empty() && doc.url == original.url {
            original_index = Some(index);
        }
        last_doc = doc.clone();
        tabs.push(TabInfo {
            index,
            url: doc.url,
            title: doc.title,
            x,
            y,
        });
    }
    if original_index.is_none() {
        original_index = tabs.iter().position(|tab| tab.url == original.url);
    }
    let mut restored =
        read_document(automation, walker, hwnd).is_some_and(|doc| doc.url == original.url);
    if !restored {
        if let Some(index) = original_index {
            if let Some(tab) = tabs.get(index) {
                post_mouse(hwnd, tab.x, tab.y, MouseButton::Left);
                let started = Instant::now();
                while started.elapsed() < timeout {
                    thread::sleep(Duration::from_millis(30));
                    if read_document(automation, walker, hwnd)
                        .is_some_and(|doc| doc.url == original.url)
                    {
                        restored = true;
                        break;
                    }
                }
            }
        }
    }
    let active_after = read_document(automation, walker, hwnd).unwrap_or(original);
    Some(Snapshot {
        tab_count: tabs.len(),
        tabs,
        original_index,
        active_after,
        restored,
    })
}

#[derive(Clone, Debug)]
struct QueueItem {
    url: String,
    canonical: String,
    title: String,
}

#[derive(Clone, Debug)]
struct Unresolved {
    canonical: String,
    title: String,
}

struct Engine {
    config: PopoutConfig,
    memos: HashMap<String, WindowMemo>,
    tab_timers: BTreeMap<String, TabTimer>,
}

impl Engine {
    fn new(config: PopoutConfig) -> Self {
        Self {
            config,
            memos: HashMap::new(),
            tab_timers: BTreeMap::new(),
        }
    }

    fn load_state(&mut self, path: &Path) {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                tracing::warn!("读取外弹状态失败：{err}");
                return;
            }
        };
        let document: StateFile = match serde_json::from_str(&text) {
            Ok(document) => document,
            Err(err) => {
                tracing::warn!("外弹状态不是有效 JSON，按空状态开始：{err}");
                return;
            }
        };
        // Version 2 是旧版只有整窗外弹去重记录的文件；升级到 Version 3 时保留去重数据，
        // 丢弃旧整窗 24 小时关闭字段，标签页计时从本轮开始。
        if document.version != 2 && document.version != STATE_VERSION {
            tracing::warn!(
                "外弹状态版本是 {}，不能识别，按空状态开始",
                document.version
            );
            return;
        }
        for (key, dto) in document.windows {
            if dto.hwnd_value <= 0 || dto.pid == 0 {
                continue;
            }
            let mut popped = HashSet::new();
            for url in dto.popped {
                if !url.trim().is_empty() {
                    popped.insert(url);
                }
            }
            self.memos.insert(
                key,
                WindowMemo {
                    pid: dto.pid,
                    hwnd: dto.hwnd_value,
                    initialized: dto.initialized,
                    tab_count: dto.tab_count,
                    active_key: dto.active_key,
                    misses: 0,
                    popped,
                    pending: None,
                },
            );
        }
        for (key, dto) in document.tab_timers {
            if dto.first_seen_ms > 0 {
                self.tab_timers.insert(
                    key,
                    TabTimer {
                        first_seen_ms: dto.first_seen_ms,
                        misses: 0,
                        last_close_attempt_ms: 0,
                    },
                );
            }
        }
        tracing::info!(
            "已从状态文件恢复 {} 个窗口的外弹记录和 {} 个标签页计时",
            self.memos.len(),
            self.tab_timers.len()
        );
    }

    fn save_state(&self, path: &Path) {
        let mut windows = BTreeMap::new();
        for (key, memo) in &self.memos {
            let mut popped: Vec<String> = memo.popped.iter().cloned().collect();
            popped.sort();
            windows.insert(
                key.clone(),
                WindowDto {
                    pid: memo.pid,
                    hwnd_value: memo.hwnd,
                    initialized: memo.initialized,
                    tab_count: memo.tab_count,
                    active_key: memo.active_key.clone(),
                    popped,
                },
            );
        }
        let tab_timers: BTreeMap<String, TabTimerDto> = self
            .tab_timers
            .iter()
            .map(|(key, timer)| {
                (
                    key.clone(),
                    TabTimerDto {
                        first_seen_ms: timer.first_seen_ms,
                    },
                )
            })
            .collect();
        let document = StateFile {
            version: STATE_VERSION,
            saved_at_ms: now_ms(),
            windows,
            tab_timers,
        };
        let json = match serde_json::to_string_pretty(&document) {
            Ok(json) => json,
            Err(err) => {
                tracing::warn!("序列化外弹状态失败：{err}");
                return;
            }
        };
        if let Some(parent) = path.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                tracing::warn!("创建外弹状态目录失败：{err}");
                return;
            }
        }
        let mut temp = path.as_os_str().to_os_string();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        if let Err(err) = std::fs::write(&temp, json.as_bytes()) {
            tracing::warn!("写外弹状态临时文件失败：{err}");
            let _ = std::fs::remove_file(&temp);
            return;
        }
        if let Err(err) = std::fs::rename(&temp, path) {
            tracing::warn!("替换外弹状态文件失败：{err}");
            let _ = std::fs::remove_file(&temp);
        }
    }

    /// 更新每标签计时，并按本轮 UIA 的标签列表逐个关闭超时项。
    /// 返回是否有需要写入状态文件的变更。
    fn process_tab_timers(
        &mut self,
        automation: &IUIAutomation,
        walker: &IUIAutomationTreeWalker,
        timeout_seconds: u64,
    ) -> bool {
        if timeout_seconds == 0 {
            return false;
        }
        let now = now_ms();
        let timeout_ms = i64::try_from(timeout_seconds.saturating_mul(1000)).unwrap_or(i64::MAX);
        let mut visible = HashSet::new();
        let mut observed: Vec<(HWND, u32, i64, Vec<BrowserTab>)> = Vec::new();
        for hwnd in wechat_windows() {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid == 0 {
                continue;
            }
            let tabs = browser_tabs_for_popout(automation, walker, hwnd);
            if tabs.is_empty() {
                continue;
            }
            let hwnd_value = hwnd.0 as isize as i64;
            for tab in &tabs {
                visible.insert(tab_timer_key(pid, hwnd_value, &tab.runtime_id));
            }
            observed.push((hwnd, pid, hwnd_value, tabs));
        }
        let mut dirty = reconcile_tab_timers(&mut self.tab_timers, &visible, now);
        let mut closed_count = 0usize;

        'windows: for (hwnd, pid, hwnd_value, mut tabs) in observed {
            loop {
                if closed_count >= MAX_TAB_CLOSES_PER_TICK {
                    break 'windows;
                }
                let Some((key, x, y)) = tabs.iter().find_map(|tab| {
                    let key = tab_timer_key(pid, hwnd_value, &tab.runtime_id);
                    self.tab_timers
                        .get(&key)
                        .filter(|timer| timer_is_due(timer, now, timeout_ms))
                        .map(|_| (key, tab.x, tab.y))
                }) else {
                    break;
                };
                post_mouse(hwnd, x, y, MouseButton::Middle);
                if let Some(timer) = self.tab_timers.get_mut(&key) {
                    timer.last_close_attempt_ms = now;
                }
                let deadline = Instant::now() + Duration::from_millis(TAB_CLOSE_CONFIRM_MS);
                let mut gone = false;
                loop {
                    thread::sleep(Duration::from_millis(120));
                    tabs = browser_tabs_for_popout(automation, walker, hwnd);
                    if !tabs
                        .iter()
                        .any(|tab| tab_timer_key(pid, hwnd_value, &tab.runtime_id) == key)
                    {
                        gone = true;
                        break;
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                if gone {
                    self.tab_timers.remove(&key);
                    dirty = true;
                    closed_count += 1;
                    tracing::info!(
                        "标签页首次发现至今已超过 {} 秒，已通过中键关闭该标签页（窗口 0x{hwnd_value:X}）",
                        timeout_seconds
                    );
                    if tabs.is_empty() {
                        break;
                    }
                } else {
                    tracing::warn!(
                        "标签页已超过 {} 秒，但中键关闭尚未生效；{:.1} 秒后重试",
                        timeout_seconds,
                        TAB_CLOSE_RETRY_MS as f64 / 1000.0
                    );
                    break;
                }
            }
        }
        dirty
    }

    fn tick(
        &mut self,
        state: &Arc<AppState>,
        automation: &IUIAutomation,
        walker: &IUIAutomationTreeWalker,
    ) {
        let timeout_seconds = state.tab_timeout_seconds.load(Ordering::Relaxed);
        let mut dirty = self.process_tab_timers(automation, walker, timeout_seconds);
        // 标签页超时清理独立于网页外弹；外弹关闭时仍按设置关闭超时标签。
        if !state.popout_enabled.load(Ordering::Relaxed) {
            if dirty {
                self.save_state(&state.popout_state_path);
            }
            return;
        }
        let now = now_ms();
        let handles = wechat_windows();
        let mut alive = HashSet::new();
        let cfg = self.config.clone();

        for hwnd in handles {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid == 0 {
                continue;
            }
            let hwnd_value = hwnd.0 as isize as i64;
            let key = format!("{pid}:{hwnd_value:X}");
            alive.insert(key.clone());
            // 只要本轮枚举到窗口句柄就不算“消失”，即使界面尚未加载完、暂时读不到标签。
            if let Some(existing) = self.memos.get_mut(&key) {
                existing.misses = 0;
            }
            let points = browser_tabs_for_popout(automation, walker, hwnd);
            if points.is_empty() {
                continue;
            }
            let Some(doc) = read_document(automation, walker, hwnd) else {
                continue;
            };
            let active_key = clean_external_url(&doc.url).unwrap_or_else(|| doc.url.clone());
            if !self.memos.contains_key(&key) {
                self.memos.insert(
                    key.clone(),
                    WindowMemo::new(pid, hwnd_value, points.len(), active_key.clone()),
                );
                dirty = true;
            }
            let memo = self.memos.get_mut(&key).expect("memo was just inserted");
            memo.misses = 0;

            let tab_count = points.len();
            let pending_matches = memo.pending.as_ref().is_some_and(|pending| {
                pending.active_key == active_key && pending.tab_count == tab_count
            });
            if memo.pending.is_some() && !pending_matches {
                memo.pending = None;
            }
            let mut retry_pending = false;
            if let Some(pending) = memo.pending.as_mut() {
                if now < pending.next_try_ms {
                    continue;
                }
                pending.attempts = pending.attempts.saturating_add(1);
                retry_pending = true;
            }

            let mut need_scan = false;
            let mut reason = "";
            if retry_pending {
                need_scan = true;
                reason = "等待官方短链后重试";
            } else if !memo.initialized {
                need_scan = true;
                reason = "发现内置浏览器窗口";
            } else if memo.tab_count != tab_count {
                need_scan = true;
                reason = "标签数量变化";
            } else if memo.active_key != active_key {
                if (active_key.starts_with("http://") || active_key.starts_with("https://"))
                    && memo.popped.contains(&active_key)
                {
                    memo.active_key = active_key.clone();
                } else {
                    need_scan = true;
                    reason = "当前标签页或网址发生变化";
                }
            } else if is_long_article(&active_key) && !memo.popped.contains(&active_key) {
                need_scan = true;
                reason = "重启后继续解析尚未外弹的公众号文章";
            }

            if !need_scan {
                continue;
            }
            let Some(snapshot) = take_snapshot(automation, walker, hwnd, cfg.switch_timeout) else {
                tracing::warn!("窗口 0x{hwnd_value:X} 读取标签失败，下一轮重试");
                if let Some(pending) = memo.pending.as_mut() {
                    pending.next_try_ms = now.saturating_add(1000);
                }
                continue;
            };
            let final_key = clean_external_url(&snapshot.active_after.url)
                .unwrap_or_else(|| snapshot.active_after.url.clone());
            memo.initialized = true;
            memo.tab_count = snapshot.tab_count;
            memo.active_key = final_key;
            dirty = true;
            tracing::info!(
                "检查窗口 0x{hwnd_value:X}：{reason}（{} 个标签，当前「{}」）",
                snapshot.tab_count,
                snapshot.active_after.title
            );
            if !snapshot.restored {
                tracing::warn!("未能确认切回原标签（原索引 {:?}）", snapshot.original_index);
            }

            let has_wechat_article = snapshot.tabs.iter().any(|tab| {
                let url = tab.url.as_str();
                url.starts_with("https://mp.weixin.qq.com/s?")
                    || url == "https://mp.weixin.qq.com/s"
            });
            let short_link_map = if has_wechat_article {
                get_short_link_map()
            } else {
                HashMap::new()
            };
            let mut queue: Vec<QueueItem> = Vec::new();
            let mut queued = HashSet::new();
            let mut unresolved: Vec<Unresolved> = Vec::new();

            for tab in &snapshot.tabs {
                if is_internal_page_url(&tab.url) {
                    tracing::info!("  标签#{}是微信内部入口页，不外弹", tab.index + 1);
                    continue;
                }
                let Some(clean) = clean_external_url(&tab.url) else {
                    tracing::info!(
                        "  标签#{}「{}」不是 http/https 网页，跳过",
                        tab.index + 1,
                        tab.title
                    );
                    continue;
                };
                let canonical = clean.clone();
                if memo.popped.contains(&canonical) {
                    if memo.popped.insert(clean) {
                        dirty = true;
                    }
                    continue;
                }
                let mut target = clean.clone();
                if is_long_article(&canonical) {
                    let history_hit =
                        find_short_link(&tab.title, &short_link_map).map(|url| url.to_string());
                    if let Some(url) = history_hit {
                        target = url;
                    } else {
                        let menu =
                            copy_link_via_context_menu(automation, walker, hwnd, tab.x, tab.y);
                        if let Some(via_menu) = menu {
                            let link = via_menu.trim();
                            if is_official_short_link(link) {
                                target = link.to_string();
                                tracing::info!(
                                    "  历史未收录「{}」，已用微信菜单“复制链接”补取 /s/ 短链",
                                    tab.title
                                );
                            } else if is_long_article(link) && cfg.allow_long_fallback {
                                target = link.to_string();
                            }
                        }
                        if target == canonical {
                            if cfg.allow_long_fallback {
                                tracing::warn!(
                                    "  无法取得「{}」的 /s/ 短链，按显式配置退回四参数规范链接",
                                    tab.title
                                );
                            } else {
                                tracing::warn!(
                                    "  仍拿不到「{}」的官方 /s/ 短链；暂不外弹，不回退长链",
                                    tab.title
                                );
                                unresolved.push(Unresolved {
                                    canonical: canonical.clone(),
                                    title: tab.title.clone(),
                                });
                                continue;
                            }
                        }
                    }
                }
                if memo.popped.contains(&target) || memo.popped.contains(&canonical) {
                    if memo.popped.insert(target.clone()) {
                        dirty = true;
                    }
                    if memo.popped.insert(canonical.clone()) {
                        dirty = true;
                    }
                    continue;
                }
                if queued.contains(&target) || queued.contains(&canonical) {
                    continue;
                }
                queued.insert(target.clone());
                queued.insert(canonical.clone());
                queue.push(QueueItem {
                    url: target,
                    canonical,
                    title: tab.title.clone(),
                });
            }

            let browser = if queue.is_empty() {
                None
            } else {
                default_browser()
            };
            if !queue.is_empty() && browser.is_none() {
                tracing::warn!("无法从注册表识别默认浏览器，退回系统 Shell 打开网址");
            }
            let mut opened = 0usize;
            for (index, item) in queue.iter().enumerate() {
                match launch_url(browser.as_ref(), &item.url) {
                    Ok(()) => {
                        memo.popped.insert(item.url.clone());
                        memo.popped.insert(item.canonical.clone());
                        dirty = true;
                        opened += 1;
                        tracing::info!("  标签「{}」→ 已交给默认浏览器：{}", item.title, item.url);
                    }
                    Err(err) => {
                        tracing::warn!("  打开失败：{}（{err}）", item.url);
                    }
                }
                if index + 1 < queue.len() && !cfg.open_delay.is_zero() {
                    thread::sleep(cfg.open_delay);
                }
            }
            if opened > 0 {
                tracing::info!("后台外弹：本批已提交 {opened} 个网址，未调用强制置前 API");
            }

            if unresolved.is_empty() {
                memo.pending = None;
            } else {
                if memo.pending.is_none() {
                    memo.pending = Some(Pending {
                        active_key: active_key.clone(),
                        tab_count,
                        since_ms: now,
                        attempts: 1,
                        next_try_ms: 0,
                    });
                }
                let attempt_finished = now_ms();
                let wait_ms = attempt_finished
                    .saturating_sub(memo.pending.as_ref().map(|p| p.since_ms).unwrap_or(now));
                if wait_ms >= cfg.short_link_wait_ms {
                    tracing::warn!(
                        "等待 {:.1} 秒仍拿不到 {} 个公众号标签的官方 /s/ 短链：放弃本次外弹，不发送长链",
                        wait_ms as f64 / 1000.0,
                        unresolved.len()
                    );
                    for item in &unresolved {
                        if memo.popped.insert(item.canonical.clone()) {
                            dirty = true;
                        }
                        let _ = item.title;
                    }
                    memo.pending = None;
                } else {
                    let delay_ms = (800
                        + 400 * memo.pending.as_ref().map(|p| p.attempts).unwrap_or(1) as i64)
                        .min(2500);
                    if let Some(pending) = memo.pending.as_mut() {
                        pending.next_try_ms = attempt_finished.saturating_add(delay_ms);
                    }
                    tracing::info!(
                        "  {:.1} 秒后重试解析官方短链（已等待 {:.1} 秒，最多等 {:.1} 秒；期间不回退长链）",
                        delay_ms as f64 / 1000.0,
                        wait_ms as f64 / 1000.0,
                        cfg.short_link_wait_ms as f64 / 1000.0
                    );
                }
            }
        }

        // UIA 偶发读不到窗口时不要立刻丢失去重记录；连续三轮未发现才清理。
        for (key, memo) in self.memos.iter_mut() {
            if !alive.contains(key) && memo.misses < 3 {
                memo.misses += 1;
            }
        }
        let stale: Vec<String> = self
            .memos
            .iter()
            .filter(|(key, memo)| !alive.contains(*key) && memo.misses >= 3)
            .map(|(key, _)| key.clone())
            .collect();
        for key in stale {
            self.memos.remove(&key);
            dirty = true;
        }
        if dirty {
            self.save_state(&state.popout_state_path);
        }
    }
}

struct UiBusyGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for UiBusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn worker(state: Arc<AppState>) {
    let config = PopoutConfig::from_env();
    let poll = config.poll_interval;
    let mut engine = Engine::new(config);
    engine.load_state(&state.popout_state_path);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = OleInitialize(None);
        // UIAutomation 与自动剪藏线程同时首次启动时，RawViewWalker 偶尔会暂时返回 E_FAIL。
        // 初始化失败不能永久废掉外弹：保留已载入状态，隔半秒重建，直到成功或应用退出。
        let mut reported_failure = false;
        let pair = loop {
            if state.shutdown.load(Ordering::Acquire) {
                break None;
            }
            let created: windows::core::Result<IUIAutomation> =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER);
            let initialized = match created {
                Ok(automation) => match automation.RawViewWalker() {
                    Ok(walker) => Ok((automation, walker)),
                    Err(err) => Err(format!("无法取得 UI Automation 树遍历器：{err}")),
                },
                Err(err) => Err(format!("无法初始化 UI Automation：{err}")),
            };
            match initialized {
                Ok(pair) => break Some(pair),
                Err(err) => {
                    if !reported_failure {
                        tracing::warn!("网页外弹初始化暂时失败，将自动重试：{err}");
                        reported_failure = true;
                    }
                }
            }
            for _ in 0..10 {
                if state.shutdown.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        };
        if let Some((automation, walker)) = pair {
            tracing::info!(
                "微信内置浏览器监听已启动（轮询 {} ms，标签页超时 {} 秒，0 表示关闭）",
                poll.as_millis(),
                state.tab_timeout_seconds.load(Ordering::Relaxed)
            );
            while !state.shutdown.load(Ordering::Acquire) {
                // 标签页超时清理不依赖“网页外弹”开关；外弹关闭时仍会运行。
                let popout_enabled = state.popout_enabled.load(Ordering::Relaxed);
                let timer_enabled = state.tab_timeout_seconds.load(Ordering::Relaxed) > 0;
                if (popout_enabled || timer_enabled)
                    && state
                        .ui_busy
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    let guard = UiBusyGuard(&state.ui_busy);
                    engine.tick(&state, &automation, &walker);
                    drop(guard);
                }
                let until = Instant::now() + poll;
                while Instant::now() < until && !state.shutdown.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
    engine.save_state(&state.popout_state_path);
}

/// 在 serve/tray 的事件运行时里启动一个专用 STA 线程，与自动剪藏通过 `ui_busy` 互斥。
pub fn start(state: Arc<AppState>) {
    match thread::Builder::new()
        .name("wechat-popout".into())
        .spawn(move || worker(state))
    {
        Ok(_) => {}
        Err(err) => tracing::error!("网页外弹监听线程未能启动：{err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_url_keeps_official_short_link_only() {
        assert_eq!(
            clean_external_url(" https://mp.weixin.qq.com/s/AbC_12-x?scene=1&pass_ticket=x ")
                .as_deref(),
            Some("https://mp.weixin.qq.com/s/AbC_12-x")
        );
    }

    #[test]
    fn clean_url_extracts_four_public_article_parameters() {
        let raw = "https://mp.weixin.qq.com/s?scene=1&__biz=MzA5MTI=&mid=2250&idx=2&sn=abcd1234&pass_ticket=secret&chksm=track#wechat_redirect";
        assert_eq!(
            clean_external_url(raw).as_deref(),
            Some("https://mp.weixin.qq.com/s?__biz=MzA5MTI=&mid=2250&idx=2&sn=abcd1234")
        );
    }

    #[test]
    fn clean_url_rejects_non_http_and_strips_tracking_on_other_mp_pages() {
        assert!(clean_external_url("javascript:alert(1)").is_none());
        assert!(clean_external_url("file:///C:/secret.txt").is_none());
        assert!(clean_external_url("").is_none());
        assert_eq!(
            clean_external_url("https://mp.weixin.qq.com/mp/profile_ext?action=home&__biz=abc&scene=1&pass_ticket=secret&lang=zh_CN").as_deref(),
            Some("https://mp.weixin.qq.com/mp/profile_ext?action=home&__biz=abc&lang=zh_CN")
        );
        assert_eq!(
            clean_external_url("https://example.com/a?x=1%202&y=3").as_deref(),
            Some("https://example.com/a?x=1%202&y=3")
        );
    }

    #[test]
    fn internal_page_is_not_an_article() {
        assert!(is_internal_page_url(
            "https://mp.weixin.qq.com/s/index.html?scene=1"
        ));
        assert!(is_internal_page_url("https://mp.weixin.qq.com/s/index.HTM"));
        assert!(!is_internal_page_url("https://mp.weixin.qq.com/s/AbC"));
        assert!(!is_internal_page_url("https://example.com/s/index.html"));
    }

    #[test]
    fn titles_are_normalized_and_exact_link_wins() {
        assert_eq!(
            normalize_title("  标题\u{200b}  副标\u{feff}题\n"),
            "标题 副标题"
        );
        let mut map = HashMap::new();
        map.insert(
            "标题 副标题".into(),
            "https://mp.weixin.qq.com/s/exact".into(),
        );
        assert_eq!(
            find_short_link("标题 副标题", &map),
            Some("https://mp.weixin.qq.com/s/exact")
        );
    }

    #[test]
    fn truncated_title_needs_a_unique_long_prefix() {
        let mut map = HashMap::new();
        map.insert(
            "这是一个足够长的中文文章标题用于测试前缀匹配".into(),
            "https://mp.weixin.qq.com/s/one".into(),
        );
        map.insert(
            "另一个完全不同的文章标题".into(),
            "https://mp.weixin.qq.com/s/two".into(),
        );
        assert_eq!(
            find_short_link("这是一个足够长的中文文章…", &map),
            Some("https://mp.weixin.qq.com/s/one")
        );
        assert_eq!(find_short_link("太短的标题…", &map), None);
        map.insert(
            "这是一个足够长的中文文章标题另有后缀".into(),
            "https://mp.weixin.qq.com/s/three".into(),
        );
        assert_eq!(find_short_link("这是一个足够长的中文文章…", &map), None);
    }

    #[test]
    fn equal_prefix_candidate_links_are_unambiguous() {
        let mut map = HashMap::new();
        map.insert(
            "这是一篇足够长的公众号文章标题（转载）".into(),
            "https://mp.weixin.qq.com/s/same".into(),
        );
        map.insert(
            "这是一篇足够长的公众号文章标题（原创）".into(),
            "https://mp.weixin.qq.com/s/same".into(),
        );
        assert_eq!(
            find_short_link("这是一篇足够长的公众号文章标题…", &map),
            Some("https://mp.weixin.qq.com/s/same")
        );
        assert_eq!(
            resolve_external_url(
                "https://mp.weixin.qq.com/s?__biz=a&mid=1&idx=1&sn=b",
                "没有命中的标题",
                &map
            ),
            "https://mp.weixin.qq.com/s?__biz=a&mid=1&idx=1&sn=b"
        );
    }

    #[test]
    fn state_version_3_round_trips_popped_urls_and_per_tab_timers() {
        let mut engine = Engine::new(PopoutConfig::default());
        let mut memo = WindowMemo::new(42, 0x1234, 3, "https://example.com/".into());
        memo.initialized = true;
        memo.popped.insert("https://mp.weixin.qq.com/s/AbC".into());
        memo.popped
            .insert("https://mp.weixin.qq.com/s?__biz=a&mid=1&idx=1&sn=b".into());
        engine.memos.insert("42:1234".into(), memo);
        let timer_key = tab_timer_key(42, 0x1234, &[42, 7, -1]);
        engine.tab_timers.insert(
            timer_key.clone(),
            TabTimer {
                first_seen_ms: 1700000000000,
                misses: 2,
                last_close_attempt_ms: 1700000001000,
            },
        );
        let dir =
            std::env::temp_dir().join(format!("wx-clipper-popout-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        engine.save_state(&path);
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["Version"], 3);
        assert_eq!(raw["Windows"]["42:1234"]["HwndValue"], 0x1234);
        assert_eq!(raw["Windows"]["42:1234"]["TabCount"], 3);
        assert_eq!(
            raw["Windows"]["42:1234"]["Popped"][0],
            "https://mp.weixin.qq.com/s/AbC"
        );
        assert_eq!(
            raw["TabTimers"][&timer_key]["FirstSeenMs"],
            1700000000000_i64
        );
        // 不再持久化或使用整窗关闭计时。
        assert!(raw["Windows"]["42:1234"].get("CloseRequestedMs").is_none());
        assert!(raw.get("Pending").is_none());
        let mut loaded = Engine::new(PopoutConfig::default());
        loaded.load_state(&path);
        let restored = loaded.memos.get("42:1234").unwrap();
        assert!(restored.initialized);
        assert_eq!(restored.popped.len(), 2);
        assert!(restored.pending.is_none());
        let timer = loaded.tab_timers.get(&timer_key).unwrap();
        assert_eq!(timer.first_seen_ms, 1700000000000);
        assert_eq!(timer.misses, 0);
        assert_eq!(timer.last_close_attempt_ms, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_2_state_is_migrated_and_its_whole_window_deadline_is_ignored() {
        let dir = std::env::temp_dir().join(format!(
            "wx-clipper-popout-v2-migration-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(
            &path,
            r#"{"Version":2,"SavedAtMs":1700000000000,"Windows":{"42:1234":{"Pid":42,"HwndValue":4660,"FirstSeenMs":1,"CloseRequestedMs":0,"Initialized":true,"TabCount":1,"ActiveKey":"https://example.com/","Popped":["https://example.com/"]}}}"#,
        )
        .unwrap();
        let mut loaded = Engine::new(PopoutConfig::default());
        loaded.load_state(&path);
        let restored = loaded.memos.get("42:1234").unwrap();
        assert!(restored.initialized);
        assert_eq!(restored.popped.len(), 1);
        assert!(loaded.tab_timers.is_empty());
        loaded.save_state(&path);
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["Version"], 3);
        assert_eq!(raw["TabTimers"], serde_json::json!({}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_tab_timers_start_individually_and_survive_short_misses() {
        let mut timers = BTreeMap::new();
        let first: HashSet<String> = ["tab-a", "tab-b"].into_iter().map(String::from).collect();
        assert!(reconcile_tab_timers(&mut timers, &first, 1_000_000));
        assert_eq!(timers["tab-a"].first_seen_ms, 1_000_000);
        assert_eq!(timers["tab-b"].first_seen_ms, 1_000_000);
        // 新出现第三个标签只给第三个起表，旧标签的首次发现时间不变。
        let second: HashSet<String> = ["tab-a", "tab-b", "tab-c"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(reconcile_tab_timers(
            &mut timers,
            &second,
            1_000_000 + 15_000
        ));
        assert_eq!(timers["tab-a"].first_seen_ms, 1_000_000);
        assert_eq!(timers["tab-c"].first_seen_ms, 1_015_000);
        assert!(!reconcile_tab_timers(&mut timers, &first, 1_020_000));
        assert_eq!(timers["tab-c"].misses, 1);
        assert!(!reconcile_tab_timers(&mut timers, &first, 1_020_600));
        assert_eq!(timers["tab-c"].misses, 2);
        assert!(reconcile_tab_timers(&mut timers, &first, 1_021_200));
        assert!(!timers.contains_key("tab-c"));
        assert_eq!(timers["tab-a"].first_seen_ms, 1_000_000);
    }

    #[test]
    fn per_tab_deadlines_are_independent_and_retry_after_a_failed_close() {
        let mut timers: BTreeMap<String, TabTimer> = BTreeMap::new();
        let now = 2_000_000i64;
        let minutes_30 = 30 * 60 * 1000;
        timers.insert(
            "old".into(),
            TabTimer {
                first_seen_ms: now - minutes_30,
                misses: 0,
                last_close_attempt_ms: 0,
            },
        );
        timers.insert(
            "fresh".into(),
            TabTimer {
                first_seen_ms: now - minutes_30 + 1,
                misses: 0,
                last_close_attempt_ms: 0,
            },
        );
        assert!(timer_is_due(&timers["old"], now, minutes_30));
        assert!(!timer_is_due(&timers["fresh"], now, minutes_30));
        timers.get_mut("old").unwrap().last_close_attempt_ms = now;
        assert!(!timer_is_due(&timers["old"], now + 600, minutes_30));
        assert!(!timer_is_due(&timers["old"], now + 1_999, minutes_30));
        assert!(timer_is_due(&timers["old"], now + 2_000, minutes_30));
        // 0 表示暂停计时清理，即使标签早已超过以前的时限。
        assert!(!timer_is_due(&timers["old"], now + 999_999, 0));
    }

    #[test]
    fn unsupported_state_version_is_ignored() {
        let dir =
            std::env::temp_dir().join(format!("wx-clipper-popout-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, r#"{"Version":1,"SavedAtMs":0,"Windows":{}}"#).unwrap();
        let mut loaded = Engine::new(PopoutConfig::default());
        loaded.load_state(&path);
        assert!(loaded.memos.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn browser_launch_command_is_parsed_safely() {
        assert_eq!(
            exe_from_command(r#""C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" --single-argument %1"#).as_deref(),
            Some(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
        );
        assert_eq!(
            exe_from_command(r"C:\Program Files\Mozilla Firefox\firefox.exe -url %1").as_deref(),
            Some(r"C:\Program Files\Mozilla Firefox\firefox.exe")
        );
        assert_eq!(
            exe_from_command("rundll32.exe something").as_deref(),
            Some("rundll32.exe")
        );
    }
}

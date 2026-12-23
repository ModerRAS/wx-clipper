use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::USER_AGENT;
use reqwest::Client;
use serde::Serialize;

use crate::server::AppState;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES_LATEST: &str = "https://github.com/ModerRAS/wx-clipper/releases/latest";
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const ERROR_RETRY: Duration = Duration::from_secs(30 * 60);
const INITIAL_DELAY: Duration = Duration::from_secs(8);
const MAX_SUMS_BYTES: usize = 1024 * 1024;
const MAX_INSTALLER_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct UpdateStatus {
    pub enabled: bool,
    pub current_version: &'static str,
    pub phase: String,
    pub latest_version: Option<String>,
    pub message: Option<String>,
    pub checked_at_ms: Option<u64>,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            enabled: true,
            current_version: VERSION,
            phase: "idle".into(),
            latest_version: None,
            message: None,
            checked_at_ms: None,
        }
    }
}

#[derive(Clone, Debug)]
struct Staged {
    version: String,
    installer: PathBuf,
}

static STATUS: OnceLock<Mutex<UpdateStatus>> = OnceLock::new();
static STAGED: OnceLock<Mutex<Option<Staged>>> = OnceLock::new();
#[cfg(windows)]
static RESTART_APPROVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn status_lock() -> &'static Mutex<UpdateStatus> {
    STATUS.get_or_init(|| Mutex::new(UpdateStatus::default()))
}

fn staged_lock() -> &'static Mutex<Option<Staged>> {
    STAGED.get_or_init(|| Mutex::new(None))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn status(state: &AppState) -> UpdateStatus {
    let mut value = lock(status_lock()).clone();
    value.enabled = state.auto_update_enabled.load(Ordering::Relaxed);
    value
}

fn update_status(change: impl FnOnce(&mut UpdateStatus)) {
    change(&mut lock(status_lock()));
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn normalized_version(tag: &str) -> Option<String> {
    let bare = tag.strip_prefix('v').unwrap_or(tag);
    let parts: Vec<&str> = bare.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let numbers: Vec<u64> = parts
        .iter()
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<_>>()?;
    Some(format!("{}.{}.{}", numbers[0], numbers[1], numbers[2]))
}

fn is_newer(latest_tag: &str, current: &str) -> bool {
    let (Some(latest), Some(current)) =
        (normalized_version(latest_tag), normalized_version(current))
    else {
        return false;
    };
    let tuple = |value: &str| -> (u64, u64, u64) {
        let mut numbers = value
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0));
        (
            numbers.next().unwrap_or(0),
            numbers.next().unwrap_or(0),
            numbers.next().unwrap_or(0),
        )
    };
    tuple(&latest) > tuple(&current)
}

fn expected_asset_names(version: &str) -> (String, String) {
    (
        format!("wx-clipper-{version}-x64-setup.exe"),
        "SHA256SUMS".to_string(),
    )
}

fn trusted_asset_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str() == Some("github.com")
        && (url
            .path()
            .starts_with("/ModerRAS/wx-clipper/releases/download/")
            || url.path() == "/ModerRAS/wx-clipper/releases/latest")
}

fn release_from_latest_url(raw: &str) -> Option<(String, String)> {
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https" || url.host_str() != Some("github.com") {
        return None;
    }
    let tail = url
        .path()
        .strip_prefix("/ModerRAS/wx-clipper/releases/tag/")?;
    let tag = percent_encoding::percent_decode_str(tail)
        .decode_utf8()
        .ok()?
        .into_owned();
    let latest = normalized_version(&tag)?;
    Some((tag, latest))
}

fn checksum_for(sums: &str, filename: &str) -> Option<String> {
    for line in sums.lines() {
        let mut fields = line.split_whitespace();
        let hash = fields.next()?;
        let name = fields.next().unwrap_or("");
        if name == filename && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_hex(data: &[u8]) -> String {
    const INITIAL: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state = INITIAL;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in w[..16].iter_mut().enumerate() {
            *word = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}

fn reqwest_error_detail(err: &reqwest::Error) -> String {
    let mut detail = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        detail.push('：');
        detail.push_str(&cause.to_string());
        source = cause.source();
    }
    detail
}

async fn github_get(client: &Client, url: &str) -> Result<reqwest::Response, String> {
    if !trusted_asset_url(url) {
        return Err("发布资产地址不是受信任的 GitHub Release 地址".into());
    }
    let mut last_error = String::new();
    for attempt in 0..3 {
        match client
            .get(url)
            .header(USER_AGENT, format!("wx-clipper/{VERSION}"))
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => return Ok(response),
            Ok(response) => {
                let message = format!("GitHub 返回 HTTP {}", response.status());
                if !response.status().is_server_error() {
                    return Err(message);
                }
                last_error = message;
            }
            Err(err) => last_error = format!("请求 GitHub 失败：{}", reqwest_error_detail(&err)),
        }
        if attempt < 2 {
            tracing::warn!(%last_error, attempt, "自动更新下载暂时失败，稍后重试");
            tokio::time::sleep(Duration::from_millis(800 * (1 << attempt))).await;
        }
    }
    Err(last_error)
}

fn environment_proxy_configured() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn proxy_from_windows_settings(enabled: u32, server: &str) -> Option<String> {
    if enabled != 1 {
        return None;
    }
    let server = server.trim();
    if server.is_empty() {
        return None;
    }
    let per_scheme = |wanted: &str| {
        server
            .split(';')
            .filter_map(|part| part.trim().split_once('='))
            .find(|(scheme, _)| scheme.eq_ignore_ascii_case(wanted))
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    };
    let selected = if server.contains('=') {
        per_scheme("https").or_else(|| per_scheme("http"))?
    } else {
        server
    };
    let normalized = if selected.contains("://") {
        selected.to_string()
    } else {
        format!("http://{selected}")
    };
    let lower = normalized.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")).then_some(normalized)
}

#[cfg(windows)]
fn system_http_proxy() -> Option<String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
        REG_DWORD, REG_SZ, REG_VALUE_TYPE,
    };

    unsafe fn read_sz(key: HKEY, name: PCWSTR) -> Option<String> {
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        if RegQueryValueExW(key, name, None, Some(&mut kind), None, Some(&mut size))
            != ERROR_SUCCESS
            || kind != REG_SZ
            || size < 2
        {
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        if RegQueryValueExW(
            key,
            name,
            None,
            Some(&mut kind),
            Some(buffer.as_mut_ptr()),
            Some(&mut size),
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let words: Vec<u16> = buffer
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect();
        Some(String::from_utf16_lossy(&words))
    }

    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings"),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let mut enabled = 0u32;
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = std::mem::size_of::<u32>() as u32;
        let enabled_ok = RegQueryValueExW(
            key,
            w!("ProxyEnable"),
            None,
            Some(&mut kind),
            Some((&mut enabled as *mut u32).cast::<u8>()),
            Some(&mut size),
        ) == ERROR_SUCCESS
            && kind == REG_DWORD
            && size == std::mem::size_of::<u32>() as u32;
        let proxy = if enabled_ok {
            read_sz(key, w!("ProxyServer"))
                .and_then(|server| proxy_from_windows_settings(enabled, &server))
        } else {
            None
        };
        let _ = RegCloseKey(key);
        proxy
    }
}

#[cfg(not(windows))]
fn system_http_proxy() -> Option<String> {
    None
}
async fn check_and_stage() -> Result<Option<String>, String> {
    update_status(|status| {
        status.phase = "checking".into();
        status.message = Some("正在检查 GitHub Releases".into());
        status.checked_at_ms = Some(now_ms());
    });
    let mut builder = Client::builder()
        .http1_only()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::limited(10));
    if !environment_proxy_configured() {
        if let Some(proxy) = system_http_proxy() {
            tracing::info!("自动更新使用 Windows Internet 代理设置");
            builder = builder.proxy(
                reqwest::Proxy::all(&proxy)
                    .map_err(|err| format!("无法使用 Windows 代理 {proxy}：{err}"))?,
            );
        }
    }
    let client = builder
        .build()
        .map_err(|err| format!("无法创建更新客户端：{err}"))?;
    let response = github_get(&client, RELEASES_LATEST).await?;
    let Some((tag, latest)) = release_from_latest_url(response.url().as_str()) else {
        return Err(format!("GitHub 最新发布跳转无法识别：{}", response.url()));
    };
    if !is_newer(&latest, VERSION) {
        update_status(|status| {
            status.phase = "up_to_date".into();
            status.latest_version = Some(latest.clone());
            status.message = Some("当前已是最新版本".into());
        });
        return Ok(None);
    }
    update_status(|status| {
        status.latest_version = Some(latest.clone());
        status.phase = "downloading".into();
        status.message = Some(format!("正在下载 v{latest}"));
    });
    let (installer_name, sums_name) = expected_asset_names(&latest);
    let release_base = format!("https://github.com/ModerRAS/wx-clipper/releases/download/{tag}");
    let sums_url = format!("{release_base}/{sums_name}");
    let installer_url = format!("{release_base}/{installer_name}");
    if !trusted_asset_url(&sums_url) || !trusted_asset_url(&installer_url) {
        return Err("发布资产地址不受信任".into());
    }
    let sums_response = github_get(&client, &sums_url).await?;
    if sums_response.content_length().unwrap_or(0) as usize > MAX_SUMS_BYTES {
        return Err("校验文件大小异常".into());
    }
    let sums_bytes = sums_response
        .bytes()
        .await
        .map_err(|err| format!("下载校验文件失败：{err}"))?;
    if sums_bytes.len() > MAX_SUMS_BYTES {
        return Err("校验文件大小异常".into());
    }
    let sums = std::str::from_utf8(&sums_bytes).map_err(|_| "校验文件不是 UTF-8")?;
    let expected =
        checksum_for(sums, &installer_name).ok_or_else(|| "校验文件中没有安装器".to_string())?;
    let dir = update_dir();
    std::fs::create_dir_all(&dir).map_err(|err| format!("无法创建更新缓存目录：{err}"))?;
    let final_path = dir.join(&installer_name);
    let cached = std::fs::read(&final_path)
        .ok()
        .filter(|data| sha256_hex(data) == expected);
    let (bytes_len, reused) = if let Some(bytes) = cached {
        (bytes.len(), true)
    } else {
        let installer_response = github_get(&client, &installer_url).await?;
        if let Some(length) = installer_response.content_length() {
            if length == 0 || length > MAX_INSTALLER_BYTES {
                return Err(format!("安装包大小异常：{length} 字节"));
            }
        }
        let bytes = installer_response
            .bytes()
            .await
            .map_err(|err| format!("下载安装包失败：{err}"))?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_INSTALLER_BYTES {
            return Err(format!("安装包大小异常：{} 字节", bytes.len()));
        }
        let actual = sha256_hex(&bytes);
        if actual != expected {
            return Err(format!(
                "安装包 SHA-256 校验失败：期望 {expected}，实际 {actual}"
            ));
        }
        let part_path = dir.join(format!("{installer_name}.part"));
        std::fs::write(&part_path, &bytes).map_err(|err| format!("无法保存更新安装包：{err}"))?;
        let _ = std::fs::remove_file(&final_path);
        std::fs::rename(&part_path, &final_path)
            .map_err(|err| format!("无法启用更新安装包：{err}"))?;
        (bytes.len(), false)
    };
    *lock(staged_lock()) = Some(Staged {
        version: latest.clone(),
        installer: final_path.clone(),
    });
    if reused {
        tracing::info!(version = %latest, bytes = bytes_len, path = %final_path.display(), "复用已通过 SHA-256 校验的自动更新安装包");
    } else {
        tracing::info!(version = %latest, bytes = bytes_len, path = %final_path.display(), "自动更新安装包已下载并通过 SHA-256 校验");
    }
    update_status(|status| {
        status.phase = "ready".into();
        status.message = Some(format!("v{latest} 已就绪，正在等待空闲后安装重启"));
    });
    Ok(Some(latest))
}

fn update_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("WXCLIP_UPDATE_DIR") {
        return PathBuf::from(path);
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("wx-clipper").join("updates");
    }
    std::env::temp_dir().join("wx-clipper-updates")
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = ((chunk[0] as u32) << 16)
            | ((chunk.get(1).copied().unwrap_or(0) as u32) << 8)
            | chunk.get(2).copied().unwrap_or(0) as u32;
        out.push(TABLE[((value >> 18) & 63) as usize] as char);
        out.push(TABLE[((value >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(value & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(windows)]
fn launch_restart_helper(staged: &Staged) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    let dir = update_dir();
    std::fs::create_dir_all(&dir).map_err(|err| format!("无法创建更新目录：{err}"))?;
    let script = dir.join("apply-update.ps1");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(include_str!("../assets/update-helper.ps1").as_bytes());
    std::fs::write(&script, bytes).map_err(|err| format!("无法写入更新重启脚本：{err}"))?;
    let exe = std::env::current_exe().map_err(|err| format!("无法定位当前程序：{err}"))?;
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let args_json = serde_json::to_vec(&args).map_err(|err| format!("无法编码重启参数：{err}"))?;
    let powershell = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script)
        .arg("-OldPid")
        .arg(std::process::id().to_string())
        .arg("-InstallerB64")
        .arg(base64(staged.installer.to_string_lossy().as_bytes()))
        .arg("-ExeB64")
        .arg(base64(exe.to_string_lossy().as_bytes()))
        .arg("-ArgsB64")
        .arg(base64(&args_json))
        .creation_flags(0x08000000)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("无法启动更新安装助手：{err}"))
}

#[cfg(windows)]
pub fn approve_restart() -> bool {
    if lock(staged_lock()).is_none() {
        return false;
    }
    RESTART_APPROVED.store(true, Ordering::Release);
    update_status(|status| {
        status.phase = "installing".into();
        status.message = Some("正在退出并安装更新，完成后会自动重启".into());
    });
    true
}

/// 托盘消息循环退出且后台已停止后调用；只有用户界面批准了更新才会启动安装助手。
#[cfg(windows)]
pub fn finish_restart() -> Result<bool, String> {
    if !RESTART_APPROVED.swap(false, Ordering::AcqRel) {
        return Ok(false);
    }
    let Some(staged) = lock(staged_lock()).clone() else {
        return Err("收到安装更新请求，但安装包已不存在".into());
    };
    tracing::info!(version = %staged.version, "正在启动更新安装助手");
    launch_restart_helper(&staged)?;
    Ok(true)
}

#[cfg(not(windows))]
pub fn finish_restart() -> Result<bool, String> {
    Ok(false)
}

fn updates_supported(state: &AppState) -> bool {
    let _ = state.auto_update_enabled.load(Ordering::Relaxed);
    if !cfg!(all(windows, not(debug_assertions)))
        || std::env::var_os("WXCLIP_UPDATE_DISABLE").is_some()
    {
        return false;
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return false;
    };
    let installed = PathBuf::from(local)
        .join("Programs")
        .join("wx-clipper")
        .join("wx-clipper.exe");
    std::env::current_exe().ok().is_some_and(|exe| {
        let actual = exe.to_string_lossy();
        let expected = installed.to_string_lossy();
        actual.eq_ignore_ascii_case(&expected)
    })
}

#[cfg(windows)]
pub fn start(runtime: &tokio::runtime::Runtime, state: Arc<AppState>) {
    if !updates_supported(&state) {
        update_status(|status| {
            status.phase = "disabled".into();
            status.message = Some("当前不是由安装包安装的发布版本，自动更新未启用".into());
        });
        return;
    }
    let runtime = runtime.handle().clone();
    let _ = std::thread::Builder::new()
        .name("wx-clipper-update".into())
        .spawn(move || worker(runtime, state));
}

#[cfg(not(windows))]
pub fn start(_runtime: &tokio::runtime::Runtime, _state: Arc<AppState>) {}

#[cfg(windows)]
fn worker(runtime: tokio::runtime::Handle, state: Arc<AppState>) {
    let mut next_check = std::time::Instant::now() + INITIAL_DELAY;
    let mut was_disabled = false;
    loop {
        if state.shutdown.load(Ordering::Acquire) {
            break;
        }
        let enabled = state.auto_update_enabled.load(Ordering::Relaxed);
        if !enabled {
            if !was_disabled {
                next_check = std::time::Instant::now() + INITIAL_DELAY;
            }
            was_disabled = true;
            update_status(|status| {
                status.phase = "disabled".into();
                status.message = Some("自动更新已关闭".into());
            });
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        if was_disabled {
            was_disabled = false;
            next_check = std::time::Instant::now();
            update_status(|status| {
                status.phase = "idle".into();
                status.message = None;
            });
        }
        let phase = lock(status_lock()).phase.clone();
        if phase == "ready" || phase == "installing" {
            if phase == "ready" && !state.ui_busy.load(Ordering::Relaxed) {
                let clip_idle = state.lock.try_lock().is_ok();
                if clip_idle && crate::tray::request_update_restart() {
                    tracing::info!("已请求托盘空闲退出以安装更新");
                }
            }
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        if std::time::Instant::now() >= next_check {
            match runtime.block_on(check_and_stage()) {
                Ok(Some(_)) => next_check = std::time::Instant::now() + CHECK_INTERVAL,
                Ok(None) => next_check = std::time::Instant::now() + CHECK_INTERVAL,
                Err(err) => {
                    tracing::warn!("自动更新检查失败：{err}");
                    update_status(|status| {
                        status.phase = "error".into();
                        status.message = Some(err);
                    });
                    next_check = std::time::Instant::now() + ERROR_RETRY;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_require_a_newer_numeric_release() {
        assert!(is_newer("v0.5.0", "0.4.0"));
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(!is_newer("v0.5.0", "0.5.0"));
        assert!(!is_newer("v0.4.9", "0.5.0"));
        assert!(!is_newer("nightly", "0.5.0"));
        assert!(!is_newer("v1.2.3-beta", "0.5.0"));
        assert_eq!(normalized_version("v1.02.3"), Some("1.2.3".into()));
    }

    #[test]
    fn checksum_selects_only_the_requested_asset() {
        let sums = format!(
            "{}  wx-clipper-0.5.0-x64-setup.exe\n{}  other.zip\n",
            "A".repeat(64),
            "b".repeat(64)
        );
        assert_eq!(
            checksum_for(&sums, "wx-clipper-0.5.0-x64-setup.exe"),
            Some("a".repeat(64))
        );
        assert_eq!(checksum_for(&sums, "missing.exe"), None);
        assert_eq!(checksum_for("xyz  chosen.exe\n", "chosen.exe"), None);
    }

    #[test]
    fn only_release_asset_urls_are_trusted() {
        assert!(trusted_asset_url(
            "https://github.com/ModerRAS/wx-clipper/releases/download/v0.5.0/SHA256SUMS"
        ));
        assert!(!trusted_asset_url(
            "http://github.com/ModerRAS/wx-clipper/releases/download/v0.5.0/SHA256SUMS"
        ));
        assert!(!trusted_asset_url(
            "https://github.com/other/repo/releases/download/v1/file.exe"
        ));
        assert!(!trusted_asset_url(
            "https://evil.example/ModerRAS/wx-clipper/releases/download/x"
        ));
        assert!(trusted_asset_url(RELEASES_LATEST));
        assert_eq!(
            release_from_latest_url("https://github.com/ModerRAS/wx-clipper/releases/tag/v0.5.0"),
            Some(("v0.5.0".into(), "0.5.0".into()))
        );
        assert_eq!(
            release_from_latest_url(
                "https://github.com/ModerRAS/wx-clipper/releases/tag/v0.5.0?x=1"
            ),
            Some(("v0.5.0".into(), "0.5.0".into()))
        );
        assert_eq!(
            release_from_latest_url("https://evil.example/ModerRAS/wx-clipper/releases/tag/v9.9.9"),
            None
        );
        assert_eq!(
            release_from_latest_url("https://github.com/ModerRAS/wx-clipper/releases/latest"),
            None
        );
    }

    #[test]
    fn windows_proxy_setting_supports_common_system_formats() {
        assert_eq!(
            proxy_from_windows_settings(1, "127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            proxy_from_windows_settings(1, "http=127.0.0.1:7890;https=127.0.0.1:7891").as_deref(),
            Some("http://127.0.0.1:7891")
        );
        assert_eq!(
            proxy_from_windows_settings(1, "https=http://127.0.0.1:7891").as_deref(),
            Some("http://127.0.0.1:7891")
        );
        assert_eq!(proxy_from_windows_settings(1, "socks=127.0.0.1:7890"), None);
        assert_eq!(proxy_from_windows_settings(0, "127.0.0.1:7890"), None);
    }
    #[test]
    fn sha256_matches_standard_vectors_and_base64_matches() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(base64(b"wx-clipper"), "d3gtY2xpcHBlcg==");
        assert_eq!(base64("中文".as_bytes()), "5Lit5paH");
    }
}

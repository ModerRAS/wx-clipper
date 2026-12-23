#![deny(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod article;
#[cfg(windows)]
#[allow(unsafe_code)]
mod autostart;
mod error;
mod fetch;
mod pipeline;
#[cfg(windows)]
#[allow(unsafe_code)]
mod popout;
mod server;
mod store;
mod topic;
#[cfg(windows)]
#[allow(unsafe_code)]
mod tray;
#[allow(unsafe_code)]
mod update;
mod urlutil;
#[cfg(windows)]
#[allow(unsafe_code)]
mod wechat_watch;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use tracing_subscriber::EnvFilter;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Tray,
    Serve,
    Clip,
    Install,
    Uninstall,
}

struct Opts {
    command: Command,
    addr: String,
    output: PathBuf,
    force: bool,
    url: Option<String>,
}

/// Release 版是 GUI 子系统，双击不会出现黑色控制台；从终端运行 CLI 时接到父控制台。
#[cfg(all(windows, not(debug_assertions)))]
#[allow(unsafe_code)]
fn attach_parent_console() {
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() -> ExitCode {
    #[cfg(all(windows, not(debug_assertions)))]
    attach_parent_console();

    if env::args().nth(1).as_deref() == Some("service") {
        eprintln!("Windows 服务模式已停用：请运行 wx-clipper 使用登录后启动的托盘应用。");
        return ExitCode::from(1);
    }
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(message) => {
            eprintln!("{message}");
            eprint_help();
            return ExitCode::from(2);
        }
    };

    if opts.command == Command::Tray {
        #[cfg(windows)]
        {
            return run_tray(opts);
        }
        #[cfg(not(windows))]
        {
            eprintln!("{}", tray_only_message());
            return ExitCode::from(1);
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    match opts.command {
        Command::Tray => unreachable!(),
        Command::Serve => run_foreground_serve(opts),
        Command::Install => install_command(&opts),
        Command::Uninstall => uninstall_command(&opts),
        Command::Clip => {
            let runtime = match tokio::runtime::Runtime::new() {
                Ok(runtime) => runtime,
                Err(err) => {
                    eprintln!("无法启动异步运行时：{err}");
                    return ExitCode::from(1);
                }
            };
            runtime.block_on(clip_command(opts))
        }
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn tray_only_message() -> &'static str {
    "托盘应用只在 Windows 上可用"
}

fn run_foreground_serve(opts: Opts) -> ExitCode {
    let origin = public_origin(&opts.addr);
    println!("剪藏服务已启动：{origin}");
    println!("文章会保存到：{}", opts.output.display());
    println!("油猴脚本：{origin}/wx-clipper.user.js");
    #[cfg(windows)]
    println!("电脑微信里打开的公众号文章会在后台按标签剪藏。");
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("无法启动异步运行时：{err}");
            return ExitCode::from(1);
        }
    };
    match runtime.block_on(server::serve(
        &opts.addr,
        opts.output,
        origin,
        std::future::pending(),
    )) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("服务启动失败：{err}");
            ExitCode::from(1)
        }
    }
}

async fn clip_command(opts: Opts) -> ExitCode {
    let url = opts.url.expect("url");
    let client = fetch::build_client();
    match pipeline::clip_article(&client, &opts.output, &url, None, opts.force).await {
        Ok(output) => {
            println!("{}：{}", output.message, output.title);
            println!("Markdown：{}", output.markdown_path);
            println!("预览：{}", output.preview_path);
            if output.image_failed > 0 {
                println!(
                    "媒体：{} 个已保存，{} 个失败",
                    output.image_count, output.image_failed
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("剪藏失败：{err}");
            if err.need_html() {
                eprintln!("浏览器里如果能打开这篇文章，让油猴脚本把当前页面回传给本地服务。");
            }
            ExitCode::from(1)
        }
    }
}

#[cfg(windows)]
#[derive(Clone)]
struct TrayLogWriter(std::sync::Arc<std::sync::Mutex<std::fs::File>>);

#[cfg(windows)]
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for TrayLogWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[cfg(windows)]
impl std::io::Write for TrayLogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self.0.lock() {
            Ok(mut file) => file.write(bytes),
            Err(poisoned) => poisoned.into_inner().write(bytes),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.0.lock() {
            Ok(mut file) => file.flush(),
            Err(poisoned) => poisoned.into_inner().flush(),
        }
    }
}

#[cfg(windows)]
fn init_tray_logging() {
    let directory = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
        .join("wx-clipper");
    if std::fs::create_dir_all(&directory).is_err() {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("wx-clipper.log"))
    else {
        return;
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(TrayLogWriter(std::sync::Arc::new(std::sync::Mutex::new(
            file,
        ))))
        .try_init();
}

#[cfg(windows)]
fn run_tray(opts: Opts) -> ExitCode {
    use std::sync::Arc;

    init_tray_logging();
    let output = absolute_output(&opts.output);
    let origin = public_origin(&opts.addr);
    let listener = match std::net::TcpListener::bind(&opts.addr) {
        Ok(listener) => listener,
        Err(err) => {
            tray::show_error(&format!(
                "无法监听 {origin}：{err}\n\n如果旧版 wx-clipper 服务或监听脚本仍在运行，请先停止它。"
            ));
            return ExitCode::from(1);
        }
    };
    if let Err(err) = listener.set_nonblocking(true) {
        tray::show_error(&format!("无法设置监听 socket：{err}"));
        return ExitCode::from(1);
    }
    let state = match server::prepare_state(&output, origin, &opts.addr) {
        Ok(state) => state,
        Err(err) => {
            tray::show_error(&format!("无法准备剪藏目录：{err}"));
            return ExitCode::from(1);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            tray::show_error(&format!("无法启动异步运行时：{err}"));
            return ExitCode::from(1);
        }
    };
    let listener = {
        let _guard = runtime.enter();
        match tokio::net::TcpListener::from_std(listener) {
            Ok(listener) => listener,
            Err(err) => {
                tray::show_error(&format!("无法注册监听 socket：{err}"));
                return ExitCode::from(1);
            }
        }
    };
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let server_state = Arc::clone(&state);
    let server_task = runtime.spawn(async move {
        let shutdown = async move {
            let _ = shutdown_rx.await;
        };
        server::serve_listener(server_state, listener, shutdown).await
    });

    #[cfg(windows)]
    update::start(&runtime, Arc::clone(&state));
    let tray_result = tray::run(Arc::clone(&state));
    state
        .shutdown
        .store(true, std::sync::atomic::Ordering::Release);
    let _ = shutdown_tx.send(());
    let server_result = runtime.block_on(server_task);
    // 外弹线程每个周期至多睡 50 ms 就检查停止标记；不等待正在进行的 UIA 操作，避免退出卡住。
    std::thread::sleep(Duration::from_millis(100));
    runtime.shutdown_timeout(Duration::from_secs(2));
    tracing::info!("wx-clipper 托盘已退出");
    #[cfg(windows)]
    if let Err(err) = update::finish_restart() {
        tray::show_error(&format!("无法安装更新：{err}"));
        return ExitCode::from(1);
    }
    if let Err(err) = tray_result {
        tray::show_error(&format!("托盘启动失败：{err}"));
        return ExitCode::from(1);
    }
    match server_result {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(err)) => {
            tray::show_error(&format!("HTTP 服务意外退出：{err}"));
            ExitCode::from(1)
        }
        Err(err) => {
            tray::show_error(&format!("HTTP 服务任务异常：{err}"));
            ExitCode::from(1)
        }
    }
}

#[cfg(not(windows))]
fn run_tray(_opts: Opts) -> ExitCode {
    eprintln!("{}", tray_only_message());
    ExitCode::from(1)
}

fn parse_args() -> Result<Opts, String> {
    parse_args_from(env::args().skip(1))
}

fn parse_args_from(inputs: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Opts, String> {
    let mut command = if cfg!(windows) {
        Command::Tray
    } else {
        Command::Serve
    };
    let mut command_set = false;
    let mut addr = env::var("WXCLIP_ADDR").unwrap_or_else(|_| "127.0.0.1:17331".into());
    let mut output = PathBuf::from(env::var("WXCLIP_OUT").unwrap_or_else(|_| "clips".into()));
    let mut force = false;
    let mut positionals = Vec::new();
    let args: Vec<String> = inputs
        .into_iter()
        .map(|item| item.as_ref().to_string())
        .collect();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "tray" if !command_set && positionals.is_empty() => {
                command = Command::Tray;
                command_set = true;
            }
            "serve" if !command_set && positionals.is_empty() => {
                command = Command::Serve;
                command_set = true;
            }
            "clip" if !command_set && positionals.is_empty() => {
                command = Command::Clip;
                command_set = true;
            }
            "install" if !command_set && positionals.is_empty() => {
                command = Command::Install;
                command_set = true;
            }
            "uninstall" if !command_set && positionals.is_empty() => {
                command = Command::Uninstall;
                command_set = true;
            }
            "--addr" => {
                index += 1;
                addr = args
                    .get(index)
                    .cloned()
                    .ok_or_else(|| "缺少 --addr 的值".to_string())?;
            }
            "--output" | "-o" => {
                index += 1;
                output = PathBuf::from(
                    args.get(index)
                        .cloned()
                        .ok_or_else(|| "缺少 --output 的值".to_string())?,
                );
            }
            "--force" | "-f" => force = true,
            "-h" | "--help" | "help" if positionals.is_empty() => {
                print_help();
                std::process::exit(0);
            }
            other if other.starts_with('-') => return Err(format!("未知参数 {other}")),
            other => positionals.push(other.to_string()),
        }
        index += 1;
    }
    let mut url = None;
    if matches!(command, Command::Serve | Command::Tray)
        && positionals.len() == 1
        && positionals[0].contains("://")
    {
        command = Command::Clip;
        url = positionals.pop();
    }
    if command == Command::Clip {
        url = url.or_else(|| positionals.first().cloned());
        if url.is_none() {
            return Err("clip 需要一篇文章链接".into());
        }
    } else if !positionals.is_empty() {
        return Err(format!("多余参数 {}", positionals[0]));
    }
    Ok(Opts {
        command,
        addr,
        output,
        force,
        url,
    })
}

pub fn public_origin(addr: &str) -> String {
    let (host, port) = split_host_port(addr);
    let host = if host == "0.0.0.0" || host == "::" || host == "[::]" {
        "127.0.0.1"
    } else {
        host
    };
    format!("http://{host}:{port}")
}

fn split_host_port(addr: &str) -> (&str, &str) {
    if let Some(rest) = addr.strip_prefix('[') {
        if let Some((host, port)) = rest.split_once("]:") {
            return (host, port);
        }
    }
    match addr.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|ch| ch.is_ascii_digit()) => {
            (host, port)
        }
        _ => (addr, "17331"),
    }
}

fn print_help() {
    println!(
        r#"微信公众号剪藏

用法
  wx-clipper                         打开当前用户的托盘应用（Windows）
  wx-clipper serve [--addr 127.0.0.1:17331] [--output clips]
  wx-clipper install [--addr 127.0.0.1:17331] [--output clips]
  wx-clipper uninstall
  wx-clipper clip <文章链接> [--output clips] [--force]
  wx-clipper <文章链接>

Windows 上双击 wx-clipper.exe 或运行 wx-clipper 会启动托盘应用：
在当前登录用户会话里提供剪藏页面、油猴脚本接口和电脑微信的按标签剪藏/网页外弹。
退出请使用托盘图标右键菜单；不再注册 LocalSystem Windows 服务。
install 为当前用户登记登录后自启，不需要管理员权限；uninstall 只移除该启动项。
serve 保留为前台调试入口，Ctrl+C 结束。

环境变量
  WXCLIP_ADDR   监听地址，默认 127.0.0.1:17331
  WXCLIP_OUT    保存目录，默认 clips"#
    );
}

fn eprint_help() {
    eprintln!("运行 wx-clipper --help 查看用法");
}

fn absolute_output(path: &std::path::Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn install_command(opts: &Opts) -> ExitCode {
    let output = absolute_output(&opts.output);
    #[cfg(windows)]
    {
        match autostart::install(&opts.addr, &output) {
            Ok(command) => {
                println!("已设置当前用户登录后自动启动托盘应用，不需要管理员权限。");
                println!("启动项：HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run");
                println!("命令行：{command}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("设置登录自启失败：{err}");
                ExitCode::from(1)
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = output;
        eprintln!("{}", tray_only_message());
        ExitCode::from(1)
    }
}

fn uninstall_command(_opts: &Opts) -> ExitCode {
    #[cfg(windows)]
    {
        match autostart::uninstall() {
            Ok(true) => {
                println!("已移除当前用户的登录自启项；已保存的文章还在。");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("没有已设置的登录自启项。");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("移除登录自启失败：{err}");
                ExitCode::from(1)
            }
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("{}", tray_only_message());
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_install_and_uninstall() {
        let install = parse_args_from(["install", "--output", "clips"]).unwrap();
        assert_eq!(install.command, Command::Install);
        assert_eq!(install.output, PathBuf::from("clips"));
        let uninstall = parse_args_from(["uninstall"]).unwrap();
        assert_eq!(uninstall.command, Command::Uninstall);
    }

    #[test]
    fn parses_explicit_tray_and_url_shorthand() {
        assert_eq!(parse_args_from(["tray"]).unwrap().command, Command::Tray);
        let clip = parse_args_from(["https://mp.weixin.qq.com/s/example"]).unwrap();
        assert_eq!(clip.command, Command::Clip);
        assert_eq!(
            clip.url.as_deref(),
            Some("https://mp.weixin.qq.com/s/example")
        );
    }

    #[test]
    fn tray_message_is_explicit() {
        assert!(tray_only_message().contains("Windows"));
    }
}

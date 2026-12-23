# 公众号剪藏

在浏览器打开一篇微信公众号文章、公众号话题或知乎专栏时，把链接交给本机的 Rust 服务。服务抓取正文，把图片、音频和视频下载到本地，保存成 Markdown。

适合自己读过、想留档的文章。它不会按公众号批量拉历史，也不会登录微信。

## 它怎么工作

公开文章的正文在首次返回的 HTML 里，不需要先滚动页面。

| 内容 | 位置 |
| --- | --- |
| 标题 | `#activity-name`，其次 `og:title` |
| 公众号 | `#js_name` |
| 作者 | `#js_author_name` |
| 发布时间 | 脚本里的 `create_time`（Unix 秒），页面上的时间节点要等 JavaScript 才填上 |
| 正文 | 公众号图文是 `#js_content`，只有图片的图片消息是 `picture_page_info_list` 里每项的 `cdn_url`。知乎专栏是 `.Post-RichText`。话题页是 `window.cgiData` 里的 `topic_msgs` |
| 图片、音频、视频 | 正文里的 `img`、`audio`、`video`、`source` 和背景图，下载到 `images/`、`audio/`、`video/` |

直接请求有时会遇到「环境异常」或微信的 JavaScript 验证页。这时油猴脚本会把浏览器里已经打开的页面 HTML 再发一次，服务改用这份正文，不再自己去抓。图片消息没有 `#js_content`，脚本也会把带图片列表的当前页面发回去。

话题页地址是 `https://mp.weixin.qq.com/mp/appmsgtopic?topic=...`。第一屏的帖子就在页面 HTML 里，往下滑才加载的部分按 `action=topic_list` 一页 5 篇继续取，取完再一起保存。每篇帖子保存标题、账号、时间、文字、图片和原文链接。话题页标的篇数可能比实际能翻到的多，Markdown 开头会写明这次保存了多少篇；篇数多时，翻页和下载图片要几分钟。

```text
浏览器打开文章
    │  POST /api/clip  { url }
    ▼
本机 wx-clipper
    │  GET 文章 HTML
    │  GET 正文里的图片、音频和视频
    ▼
clips/<日期>-<标题>-<id>/
    article.md
    preview.html
    images/img-001.jpg
    audio/audio-001.mp3
    video/video-001.mp4
```

## 运行

没有 Rust 时，从 [Releases](https://github.com/ModerRAS/wx-clipper/releases) 下载对应系统的包。Windows x64 推荐下载 `wx-clipper-<版本>-x64-setup.exe`（Inno Setup 安装包），也可以下载压缩包解压出 `wx-clipper.exe`；Windows ARM64 目前使用压缩包。macOS 和 Linux 压缩包解压后是 `wx-clipper`。同页的 `SHA256SUMS` 用来核对文件。

需要 Rust 1.88 或更新版本。目录里的 `rust-toolchain.toml` 会让 rustup 选用当前 stable。

Windows 上的普通用法是直接运行或双击 `wx-clipper.exe`；从源码运行则是 `cargo run --release`。它会进入当前登录用户的托盘，见下面的 [Windows 托盘应用](#windows-托盘应用)。各平台还保留一个前台调试入口：

```bash
cargo run --release -- serve
```

然后打开 [http://127.0.0.1:17331](http://127.0.0.1:17331)。Windows 上托盘也会提供同一个剪藏页面。

也可以不启动常驻程序，直接剪一条链接：

```bash
cargo run --release -- clip "https://mp.weixin.qq.com/s/98yW8HA6lcp0i5haDJWMbg"
```

文章默认写到当前目录的 `clips/`。换目录或端口：

```bash
cargo run --release -- serve --addr 127.0.0.1:17331 --output ~/notes/wechat
```

环境变量 `WXCLIP_ADDR`、`WXCLIP_OUT` 是同样的默认值。`--force` 会覆盖已经保存过的同一篇。

## Windows 托盘应用

Windows 版运行在当前登录用户的普通桌面会话里，不再安装成 LocalSystem 服务。程序带有纸页和金色剪刀的应用图标；右键任务栏通知区域的图标可以：

- 打开剪藏页面、打开剪藏文件夹；
- 打开或关闭「自动剪藏公众号文章」；
- 打开或关闭「网页外弹到默认浏览器」；
- 打开或关闭「自动更新」；
- 设置或移除「登录后自动启动」；
- 退出。

托盘同时提供剪藏页面、油猴脚本接口和电脑微信的后台监听。默认自动剪藏开启、网页外弹关闭；自动剪藏、外弹和标签页超时设置保存在输出目录的 `settings.json`。开启网页外弹时自动剪藏会暂停，关掉外弹后自动剪藏会恢复；两个监听通过同一个互斥标记确保不会同时操作微信标签。`serve` 是前台调试入口，在 Windows 上也会启动这些后台监听，但不会创建托盘图标；正常使用请用托盘。

运行日志在 `%LOCALAPPDATA%\wx-clipper\wx-clipper.log`，网页外弹去重和每标签页首次发现时间在 `%LOCALAPPDATA%\wx-clipper\wechat-popout-state.json`。日志包含真实页面标题和网址，只应留在本机。

### 自动更新

Windows 安装版默认开启自动更新（托盘菜单和 [剪藏页面](http://127.0.0.1:17331) 都可关闭）。后台启动约 8 秒后检查一次，之后每 6 小时查询一次本项目 GitHub Releases 的最新正式版；发现更高的数字版本号后，从官方 Release 下载对应的 `x64-setup.exe` 和 `SHA256SUMS`，校验 SHA-256 通过才保存到 `%LOCALAPPDATA%\wx-clipper\updates`。上标校验和与安装包来自同一发布渠道，项目目前没有代码签名证书，因此没有独立发布者信任根。

更新包就绪后会等待剪藏与微信 UI 自动化空闲，然后托盘优雅退出后台服务，运行 Inno Setup 静默升级，并按原启动参数重启新版本。安装器退出码和重启结果写在 `%LOCALAPPDATA%\wx-clipper\update-apply.log`；安装器失败会尽量重启原版本。失败的网络检查 30 分钟后重试。手动构建、`cargo run`、`serve` 或没有安装到发布版默认安装形态的程序不会自动覆盖自己；`WXCLIP_UPDATE_DISABLE=1` 可强制关闭，更新包暂存目录可用 `WXCLIP_UPDATE_DIR` 测试时重定向。`GET /api/update` 返回当前阶段、版本和最近错误；该接口只读，不触发检查或安装。

### 用 Inno Setup 安装包安装

Releases 里的 x64 安装包由 `installer/wx-clipper.iss` 生成，按当前用户安装，不需要管理员权限：

- 默认安装到 `%LOCALAPPDATA%\Programs\wx-clipper`，不会覆盖其他目录里以前单独下载的 exe。
- 在开始菜单创建 `wx-clipper` 快捷方式和卸载入口，桌面快捷方式可选。快捷方式启动托盘，并把剪藏库指向「文档」下的 `wx-clipper\clips`（若系统把文档重定向到 OneDrive，就跟随重定向后的文档目录）。
- 首次安装默认勾选「登录后自动启动」，安装程序调用应用自己的 `install`，写入当前用户启动项，之后可从托盘菜单修改。升级不会重新打开你已经在托盘里关掉的自启。
- 可在 Windows「已安装的应用」或开始菜单卸载。卸载先调用应用的 `uninstall` 移除登录自启，再删除 exe、快捷方式和卸载登记；已经剪藏的文章、`settings.json`、网页外弹与标签页计时状态、日志都保留。
- 安装包不会替你停用或删除以前的 LocalSystem 服务。如果旧服务还在，仍须先按下面的迁移步骤清理，再启动新版托盘。

从源码生成安装包前先构建好 x64 release（`cargo build --release --locked`），再运行：

```powershell
./.github/scripts/build-installer.ps1
```

需要 Inno Setup 6.3+ 的 `ISCC.exe`（加入 PATH，或设置 `INNO_SETUP_COMPILER`）。脚本读取 `Cargo.toml` 版本与目标目录的 exe，生成 `dist\wx-clipper-<版本>-x64-setup.exe`。发布流水线的 Windows x64 构建也会自动生成并上传该安装包。

### 登录后自动启动（直接运行 exe）

把 `wx-clipper.exe` 放到固定目录，然后在该目录运行（不需要管理员）：

```powershell
.\wx-clipper.exe install --addr 127.0.0.1:17331 --output "D:\Notes\wx-clipper"
.\wx-clipper.exe uninstall
```

`install` 只是为当前用户写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 里的 `wx-clipper` 值，命令行记住当前 exe 的绝对路径、地址和输出目录；以后登录会直接进入托盘。移动 exe 后要重新运行 `install`。`uninstall` 只移除这个启动项，不删除已经保存的文章；`wx-clipper.exe --help` 可以查看全部命令。

### 从旧 Windows 服务迁移

早期版本用管理员权限注册过 LocalSystem 服务。新版不会悄悄停用或删除那个旧服务；旧服务继续监听 17331 时，托盘的 HTTP 服务会绑定失败并弹出错误提示。若旧服务仍在运行，请先：

1. 若旧 PowerShell 外弹监听还在运行，先运行 `wechat-popout\Stop-WeChatPopout.cmd`，不要让它和新版托盘同时操作微信。
2. 用**管理员**终端停止并删除旧服务登记（或运行旧版 exe 删除它的服务）：

   ```bat
   sc.exe stop wx-clipper
   sc.exe delete wx-clipper
   sc.exe query wx-clipper
   ```

   删除服务登记不会删除旧 exe、旧文章或旧运行数据。服务名为 `wx-clipper`，旧 exe 也可能位于另一个目录；确认不再需要后再自行清理旧文件。
3. 启动新版托盘（或运行上面的安装包）；直接用 exe 时，需要时再运行新版的 `wx-clipper.exe install`。

### 自动剪藏公众号文章

在 Windows 托盘或 `serve` 中运行时，后台大约每 30 秒查看一次电脑微信里已经打开的文章窗口。每个标签单独在后台复制链接并剪藏，不把窗口拿到前台，也不移动鼠标。同一个标签两次右键至少隔 5 秒。剪藏成功，或确认不是公众号文章之后，不再右键。剪藏页可以打开「剪藏成功后关闭微信内置浏览器页面」；打开后，成功的那一页会用鼠标中键关掉。

### 按标签页超时自动关闭

打开托盘提供的剪藏页面（默认 [http://127.0.0.1:17331](http://127.0.0.1:17331)），在「微信内置浏览器标签页清理」填入**时、分、秒**，再点「保存时限」。没有设置过的旧配置默认是 **30 分钟**（不再是 24 小时）；想暂时停用就填 `0 时 0 分 0 秒`，最大可填 168 小时。

每个内置浏览器标签页从首次发现时分别起表；到时限后只对该标签发送中键点击来关闭它，其他标签继续按各自的时间计算。每轮最多关闭 8 个，刚关闭的标签需确认消失后才移除计时；偶尔一帧读不到标签不会马上重置，连续三轮看不到才清掉。首次发现时间写入状态文件，托盘重启后可继续计时。这个清理**独立于「网页外弹到默认浏览器」开关**，只要托盘在运行且时限不是 0 就生效；它和自动剪藏共用 `ui_busy`，不会同时操作界面。旧版 24 小时整窗关闭逻辑已移除，升级时旧 Version 2 状态中的外弹去重记录会保留，标签计时从升级后首次看到时开始。

## 外弹到默认浏览器（Windows）

Windows 托盘已内置原本的网页外弹能力：它监听电脑微信的内置浏览器，把其中新出现的 `http/https` 网页交给系统默认浏览器（默认是 Microsoft Edge 时用 `--new-tab`，其他浏览器退回系统文件关联），然后切回微信原来的标签。它不抓正文、不下载媒体，也不再关闭整个窗口；关闭旧标签由上一节的按标签页超时负责，旧的整树「关闭」按钮回退不再使用。

公众号文章优先使用微信自己的 `History` 或「复制链接」得到的官方 `/s/<短码>`，默认最多等待 20 秒重试，仍拿不到就放弃这次外弹，绝不把容易触发风控的四参数长链直接发给浏览器。读取 History 时会复制到临时文件并用系统自带的 `winsqlite3.dll` 只读查询，正常用完就删除副本。这个功能默认关闭，右键托盘图标勾选「网页外弹到默认浏览器」后才工作；启用期间自动剪藏暂停。详细的安全边界、行为差异和旧 PowerShell 版的参数仍见 [wechat-popout/README.md](wechat-popout/README.md)。

调试时可在启动托盘前设置 `WXCLIP_POPOUT_STATE`（状态文件路径，会自动迁移旧 PowerShell 的 Version 2 去重记录）、`WXCLIP_POPOUT_WAIT_MS`（短链等待，2000～120000 毫秒）或 `WXCLIP_POPOUT_ALLOW_LONG_FALLBACK=1`（允许长链回退，**不建议**）。常规使用不需要这些环境变量；标签页超时请在网页后台设置。

## 油猴脚本

1. 浏览器安装 [Tampermonkey](https://www.tampermonkey.net/) 或 Violentmonkey。
2. 打开 [wx-clipper.user.js](https://raw.githubusercontent.com/ModerRAS/wx-clipper/main/userscript/wx-clipper.user.js) 按提示安装。脚本之后从这条地址检查更新。源文件在 `userscript/wx-clipper.user.js`。服务已经启动时，也可以打开 [http://127.0.0.1:17331/wx-clipper.user.js](http://127.0.0.1:17331/wx-clipper.user.js)。
3. 打开公众号文章、`https://mp.weixin.qq.com/mp/appmsgtopic?topic=...` 话题页，或 `https://zhuanlan.zhihu.com/p/...` 专栏。右下角出现剪藏状态，成功后可以打开本地预览。

脚本匹配公众号文章页、公众号话题页和知乎专栏文章页，并用 `GM_xmlhttpRequest` 访问本机，避免页面自身的跨域限制。服务接受这三种链接。正文里的图片、音频和视频会下载到本地，普通网页链接仍保留为链接。

如果服务端抓取被验证页拦住，脚本会自动把当前文档发回去再试一次。

油猴菜单里可以打开「公众号剪藏成功后关闭网页」。打开后，公众号文章和话题页保存成功会立刻关闭当前页，知乎专栏不会关。

## 输出

`article.md` 带 YAML 头（标题、来源、作者、时间、原文链接）。正文媒体写成相对路径，例如 `images/img-001.jpg`、`audio/audio-001.mp3`、`video/video-001.mp4`。下载失败时，对应位置写成「图片缺失」「音频缺失」或「视频缺失」。`preview.html` 用同一份内容做本地预览。`clips/index.json` 用来按链接去重。剪藏页可以勾选已保存的文章，再重新剪藏。

## 测试

```bash
cargo test
```

单元测试使用合成的公众号 HTML、外弹网址和状态样本，不访问网络。

应用图标源文件在 `assets/`：`wx-clipper.ico` 含 16～256 px 的 9 个帧，`wx-clipper-256.png` 是主图，`tray-preview.png` 是浅色/深色任务栏预览；`generate_wx_clipper_icon.py` 用 Pillow 可重现生成。Windows 构建时 `build.rs` 调用 Windows SDK 的 `rc.exe` 把图标资源嵌入 exe（Rust MSVC 开发环境通常已带 SDK；找不到时可用 `RC` 环境变量指定 `rc.exe`），其他平台不执行这一步。

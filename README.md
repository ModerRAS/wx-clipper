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

没有 Rust 时，从 [Releases](https://github.com/ModerRAS/wx-clipper/releases) 下载对应系统的压缩包。Windows 解压后是 `wx-clipper.exe`，macOS 和 Linux 解压后是 `wx-clipper`。同页的 `SHA256SUMS` 用来核对文件。

需要 Rust 1.88 或更新版本。目录里的 `rust-toolchain.toml` 会让 rustup 选用当前 stable。

```bash
cargo run --release -- serve
```

然后打开 [http://127.0.0.1:17331](http://127.0.0.1:17331)。

也可以不启动服务，直接剪一条链接：

```bash
cargo run --release -- clip "https://mp.weixin.qq.com/s/98yW8HA6lcp0i5haDJWMbg"
```

文章默认写到当前目录的 `clips/`。换目录或端口：

```bash
cargo run --release -- serve --addr 127.0.0.1:17331 --output ~/notes/wechat
```

环境变量 `WXCLIP_ADDR`、`WXCLIP_OUT` 是同样的默认值。`--force` 会覆盖已经保存过的同一篇。

Windows 上可以装成开机自启的服务。还不是管理员时会弹出系统授权框：

```bash
wx-clipper install --output clips
wx-clipper uninstall
```

`uninstall` 只移除服务，不删除已经保存的文章。

在 Windows 上，服务跑在当前登录会话里时，大约每 30 秒查看一次电脑微信里已经打开的文章窗口。每个标签单独在后台复制链接并剪藏，不把窗口拿到前台，也不移动鼠标。同一个标签两次右键至少隔 5 秒。剪藏成功，或确认不是公众号文章之后，不再右键。剪藏页可以打开「剪藏成功后关闭微信内置浏览器页面」。打开后，成功的那一页会用鼠标中键关掉。

## 外弹到默认浏览器（可选，Windows）

`wechat-popout/` 是与上面的自动剪藏相互独立的 Windows 可选小工具，不依赖 `wx-clipper` 服务，也不保存文章：它监听电脑微信的内置浏览器，把其中的网页交给系统默认浏览器打开（Edge 使用新标签），默认在内置窗口存在满 24 小时后请求关闭整个窗口。双击 `wechat-popout/Start-WeChatPopout.cmd` 或 `wechat-popout/Stop-WeChatPopout.cmd` 即可启停；原理、参数、隐私注意和手动配置自启动的方法见 [wechat-popout/README.md](wechat-popout/README.md)。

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

单元测试使用合成的公众号 HTML，不访问网络。

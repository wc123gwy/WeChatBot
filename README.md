# WeRC

Windows 本机微信工具，支持桌面操作与 Bot 接入。  
A local WeChat companion for Windows, with a desktop app and bot integration.

[下载 Windows x64 安装包 / Download for Windows x64](https://github.com/wc123gwy/WeChatBot/releases)

本仓库提供 [WeRC](https://github.com/RulerCor/WeRC) 的非官方修改版。请在发布页的 **Assets** 中下载文件名以 `x64-setup.exe` 结尾的安装包。

This is a modified, unofficial build of WeRC. Under **Assets**, download the installer ending in `x64-setup.exe`.

![WeRC 的 Bot 接入界面（示例账号） / WeRC bot integration screen with a demo account](media/werc-desktop.png)

## 功能 / Features

- 消息收发，浏览和导出聊天资料。 / Send and receive messages, browse and export chat data.
- 离线归档、语音转写。 / Offline archives and voice transcription.
- 本机 HTTP API 与 MCP；附离线 API 文档。 / Local HTTP API and MCP, with offline API docs.
- 第三方 Windows 前端可托管官方服务（v1.2.15 起）。 / Third-party Windows frontends can manage the official service (v1.2.15+).
- 不会自动更新，新版请从本仓库发布页手动下载。 / No automatic updates; download new versions from this repository's releases.

## 兼容性 / Compatibility

- Windows 10 1903+ / Windows 11（x64）。
- 原生收发支持微信 x64 **4.2.1.52、4.2.1.11（推荐）、4.2.0.53、4.2.0.52、4.1.15.13、4.1.13.7** 的匹配构建。WeRC 检测核心文件并显示当前可用功能。 / Native messaging supports matching WeChat x64 builds of **4.2.1.52, 4.2.1.11 (recommended), 4.2.0.53, 4.2.0.52, 4.1.15.13, and 4.1.13.7**. WeRC checks the core binary and shows available features.
- **4.2.1.52 / 4.2.1.11** 支持三项后台设置、仅自己可见的朋友圈发布及收藏下载。也支持点赞、取消赞、评论、回复和删除本人动态。 / **4.2.1.52 / 4.2.1.11** supports three background settings, private Moments publishing, and Favorites downloads. It also supports liking, unliking, commenting, replying, and deleting your own posts.
- 请自行安装并登录微信，再按首次启动引导连接。 / Install WeChat separately, sign in, and follow the first-run setup.
- 历史读取取决于本机保存的数据，无法保证完整。4.2.0.53 群引用的接收端跳转尚未确认。 / History depends on locally available data and may be incomplete. Recipient-side group quote navigation on 4.2.0.53 remains unverified.

## 源码 / Source

[从源码构建 / Build from source](docs/building.md) · [API 与 MCP / API and MCP](docs/bot-client.md)

源码公开，WeRC 原创部分和 helper 派生部分仅限非商业用途，其他组件保留各自的许可证。 / Source is public. Original WeRC and helper-derived code are non-commercial; other components retain their own licenses.

[WeRC 许可 / WeRC license](LICENSE) · [第三方许可 / Third-party notices](licenses/THIRD-PARTY-NOTICES.md)

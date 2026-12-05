# WeRC v1.2.10

适用于 Windows 10 1903 及以上 / Windows 11 x64。首次运行按全屏引导连接微信，可选授权 Bot；应用密码默认关闭。支持消息收发、资料浏览与导出、离线归档、语音转写及 HTTP / MCP 接入。

## 本版更新 / What's new

- 群聊可按原生观测位置引用图片、自定义表情与引用卡片，发送前核对完整消息 ID。 / Reply to group images, custom stickers, and quoted messages by observation position and exact message ID.
- 原生消息可按完整服务器 ID 精确回查；群消息增加可信 `@` 成员及来源，文件增加名称、大小和扩展名。 / Look up native observations by exact server ID, with verified group mentions and structured attachment fields.
- 支持会话短视频和合并转发内的图片、视频、附件读取。 / Read short chat videos and supported images, videos, and attachments in nested forwarded records.
- 群作者和 `@` 后台补齐，不阻塞收信、不重复投递；回执查询不再阻塞后续发送。 / Group metadata enriches in the background; receipt lookups no longer block later sends.
- 修复归档原文识别、API 自动恢复与便携版更新回退。 / Fixed archive identity checks, automatic API restoration, and portable update rollback.

## 兼容与使用限制

- 原生收发支持微信 4.2.1.11（推荐）、4.2.0.53、4.2.0.52、4.1.15.13 和 4.1.13.7 的匹配 x64 构建。部分媒体送达后任务仍可能显示未知。4.1.15.9 可识别适配档案，未开放原生收发。微信设置接口仅对匹配的 4.2.1.11、4.2.0.53、4.2.0.52 和原版 4.1.15.13 开放。各项能力以连接页检测为准；微信需自行安装并登录。
- 在线资料来自本机缓存，多分片逐个读取，可能不含完整历史。媒体缺失会单独提示。交易、红包、好友申请中的未知状态保留来源值，不能据此判断到账或关系变化。
- 独立在线查询支持并行，与取钥、切换来源等操作冲突时短时排队，最多等待约 30 秒，支持取消。达到并发上限或等待超时仍可能返回 BUSY；稍后重试只读请求即可。发送请求必须复用原幂等键，结果未知时先查原任务，避免重复发送。
- “服务端接受”与“接收端确认”是不同状态；未取得送达凭据时会保留未知。
- 默认附带 Whisper tiny 与 CPU 转写组件。其他模型可自行导入；CUDA 按需启用和下载，效果取决于设备与模型，不保证快于 CPU。Windows Hello 需要设备支持。
- v1.2.5 及更早版本需要先手动升级一次。便携版自动更新只替换程序目录；资料放在独立目录。
- 仅限非商业用途。分享时保留 `licenses` 和 `open-source-components` 中的许可证及对应开源组件资料。

首次使用见 [使用说明](usage.md)；API 接入见 程序目录内的 `API接口文档.html` 和 [Bot 接入说明](bot-client.md)。

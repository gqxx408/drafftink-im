# 第三方许可声明

本项目整体采用 **GNU Affero General Public License v3.0 (AGPL-3.0)**，见根目录 `LICENSE`。
本项目包含源自 Apache-2.0 项目的前端设计/代码适配，特此声明。

## HuLa（HuLaSpark/HuLa）

- **许可证**：Apache License, Version 2.0
- **版权**：Copyright 2025 HuLaSpark
- **上游**：https://github.com/HuLaSpark/HuLa
- **SSH 克隆**：`git@github.com:HuLaSpark/HuLa.git`
- **本地参考副本**：`../hula-reference/HuLa`（独立目录，不在本仓库内）
- **使用方式**：选择性移植即时通讯前端交互与文本渲染思路。
- **已移植文件**：
  - `web/src/components/MessageText.vue` —— URL 分段、复制、搜索命中高亮与 @提及渲染，参考 HuLa `src/components/rightBox/renderMessage/Text.vue` 重写。
  - `web/src/components/ConversationList.vue` —— 会话条目结构、选中态、hover 过渡与会话搜索，参考 HuLa `src/views/homeWindow/message/index.vue`、`src/styles/scss/message.scss`、`src/views/homeWindow/SearchDetails.vue` 重写。
  - `web/src/components/MessageBubble.vue` —— 气泡圆角、状态点、回执徽标、复制/回复按钮、引用块与右键菜单，参考 HuLa `src/components/rightBox/renderMessage/index.vue`、`src/styles/scss/render-message.scss`、`src/utils/MessageReply.ts`、`src/components/common/ContextMenu.vue`、`src/hooks/useContextMenu.ts` 重写。
  - `web/src/components/EmojiPanel.vue` —— 分组网格与最近使用交互，参考 HuLa `src/components/rightBox/emoticon/index.vue` 与 `src/stores/emoji.ts` 重写；仅用 Unicode emoji，不含自定义表情包下载链路。
  - `web/src/components/MessageBubble.vue`（续） —— 图片预览与文件卡片，参考 HuLa `src/components/rightBox/renderMessage/Image.vue` 与 `File.vue` 的轻量展示结构。
  - `web/src/components/ChatWindow.vue` —— 聊天记录弹窗与 @成员选择，参考 HuLa `src/views/chatHistory/index.vue` 与 `src/components/rightBox/MsgInput.vue`；多选转发参考 `ChatMsgMultiChoose.vue`，语音录制参考 `VoiceRecorder.vue`。附件发送采用对象存储加密载荷，不引入 HuLa 的七牛云上传。
  - `web/src/components/MessageBubble.vue`（续二） —— 转发卡片、语音播放与撤回占位，参考 HuLa `src/components/rightBox/renderMessage/Voice.vue` 与 `special/RecallMessage.vue`。
  - 上述文件头部均已标注来源、修改日期与移除的 HuLa 特有逻辑。
- **原始许可文本**：见上游仓库 `LICENSE`（Apache-2.0 全文）。

## 合规说明

1. Apache-2.0 兼容 GPLv3；AGPLv3 的条款为 GPLv3 加第 13 节网络交互源码义务。组合作品整体以 AGPLv3 分发。
2. 保留上游的版权、专利、商标与归属声明；修改文件标注变更说明。
3. 不使用 HuLa 名称、Logo 或商标作为本产品名称或标识。
4. 本项目服务端通过网络提供服务时，按 AGPLv3 第 13 节显著提供对应源码入口（应用内“源码”链接）。
5. 上游 Apache-2.0 代码本身不被改称 AGPL；只是作为组合作品的一部分整体遵循 AGPLv3。

## 待补充

后续如移植更多 HuLa 前端模块，需在本文件追加文件清单与修改说明；发布前应基于上游 FOSSA 报告复核传递依赖许可证。

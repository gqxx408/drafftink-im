# 贡献指南

欢迎参与 DrafftInk IM 的开发。本仓库是独立 git 仓库，与 drafftink 产品线的主项目共享分层与验收规范。提交前请通读本文，尤其是**分层红线**与**验证命令全部 release** 两条。

## 开发环境

- Rust stable，安装组件：`rustup component add clippy rustfmt`。
- Node.js 22（`npm ci --prefix web` 安装前端与 Tauri CLI 依赖）。
- Docker + Docker Compose：`npm run deps:up` 启动 PostgreSQL 16、Redis 7、MinIO；`npm run deps:down` 关闭。
- Linux 上编译桌面端需要 WebKitGTK 等系统依赖（CI 中的 `libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev`、`libxdo-dev`）。
- 常用入口：`npm run tauri:dev`（离线演示）、`npm run tauri:dev:server`（连本地 WSS 服务端）、`npm run server:start`（release 启动服务端）。

## 分层红线

workspace 共 10 个 crate，依赖方向单向，**严禁反向或跨层穿透**：

| 层 | crate | 允许做什么 | 禁止做什么 |
| --- | --- | --- | --- |
| ports | `im-ports` | 定义零 I/O 的 DTO、trait、稳定错误码 | 依赖任何存储/网络/FFI 实现；写文件、访问网络、读时钟 |
| domain | `crates/im-domain` | 纯业务规则与状态机，只依赖 ports | I/O、随机数、系统时间；任何具体 adapter |
| core | `crates/im-core` | 编排 `MessageStore` / `Transport` / `Cipher` 端口 | 依赖 tauri、sqlx、reqwest 等具体库；FFI |
| adapter | `im-protocol` / `im-storage-*` / `im-transport` / `im-crypto` / `im-server` | 实现 ports 定义的 trait | 在 adapter 里写业务规则；把具体类型泄露给 core |
| 组装 | `apps/desktop-tauri` | 唯一允许依赖 tauri 与具体 adapter，注入依赖、分发事件 | 放业务编排逻辑（应下沉到 core） |

补充约定：

- 内部 crate 统一在根 `Cargo.toml` 的 `[workspace.dependencies]` 声明，成员用 `{ workspace = true }`，不要写重复的 path 版本。
- 所有编译验证使用 release：`cargo clippy --workspace --all-targets --release -- -D warnings`。任何 warning 都必须修复，不允许 `#[allow]` 掩盖（确需豁免时写明理由，如 `im-protocol` 中一一对应线协议字段的 `too_many_arguments`）。
- `im-ports` 的错误码是跨语言契约：前端按 `code` 分支，不解析 `message` 文案；新增错误码要同步协议与前端。

## 消息幂等与回执纪律

这是 IM 与普通聊天 Demo 的分水岭，改动发送、同步、回执路径前必须理解：

1. **铁律：先落库 → ACK → 再推送。** 服务端先幂等写入，再回 `MessageAck(2)`；`PushMessage(12)` / `PushReceipt(13)` 异步排在 ACK 之后。推送失败不影响消息本身，客户端下次按位点拉取即可补齐。不要在 ACK 前 emit 事件。
2. **幂等键**：`MessageStore::insert_message` 按 `(sender_id, client_msg_id)` 与 `(conv_id, seq > 0)` 双重去重；客户端重发同一 `client_msg_id` 必须得到同一条消息。`ack_message` 重复调用返回已落库版本。
3. **序号**：`seq` 是**会话级**严格递增序号，由服务端 / transport ACK 分配，不是时间戳、不是全局序号。客户端 `sending` 状态 `seq = 0`，ACK 后才成为权威序号。累计 ACK 只能推进到最高连续完成位置（收到 101、103 不能直接确认到 103）。
4. **位点单调**：`cursor` / `read_seq` 只前进不回退；拉取用 `Pull(3, after_seq, limit)`，去重后落库。`join_seq` 屏蔽历史，不要因为拉取历史消息而回退位点。
5. **回执**：`ReceiptKind` 分送达（1）、阅读（2）、确认（3），确认隐含阅读、阅读隐含送达。回执同样幂等；`PushReceipt(13)` 的多端扇出不能产生重复回执行。
6. **多端**：同一用户多设备经 Redis 路由扇出，只有最活跃端提醒，其余带 `silent = true`；前端据此抑制提醒但仍更新消息。
7. **离线演示**：`LoopbackTransport` 与 `WsTransport` 必须行为一致；core 不感知走哪条传输。

## 字段加密约定

- 载荷在**客户端**用 `Aes256GcmCipher`（AES-256-GCM）加密，服务端只持久化与转发密文，**永远不解密、不把明文写日志**。
- 密钥只存在于桌面端：应用私有目录 `im.key`（演示阶段，Unix 权限 `0600`），生产应换成系统 Keychain / Credential Store。**密钥不得进入任何 DTO、日志、错误文案或前端事件**。
- 存储是字段级加密，不是整库加密：`content` / `AttachmentPayload` / `ForwardPayload` / `VoicePayload` / `FileCardPayload` 序列化为 JSON 后加密；`conv_id`、`sender_id`、`seq`、`send_at` 等元数据明文以支持索引与检索。
- 附件与语音：先用 `Cipher::encrypt` 加密字节，再上传对象存储；`object_key` 用 UUID 生成（如 `attachments/<uuid>.bin`），**不含用户文件名**，避免路径注入。消息落库失败时清理孤儿对象，且清理失败不得覆盖原始错误。
- `msg_type = 8` 文件卡：只存网盘 `FileRef` + 能力卡券 ID（`capability_jti`），不含文件字节或密钥；深链接只携带不透明 ID。
- 错误文案不得包含密钥、凭据或消息明文；`ImError::payload()` 只返回稳定 `code` 与可展示文案。

## 前后端改动流程

1. **新增/修改线协议字段或 Cmd**：先改 `crates/im-ports`（DTO / trait / 错误码）→ `crates/im-protocol`（`Frame` / `PbMessage` / `Cmd`）→ 对应 adapter → `crates/im-core`；保持旧字段兼容或同步升级所有端。
2. **新增业务能力**：规则放 `im-domain`，编排放 `im-core` 的 `ImService`，存储/传输能力通过 ports trait 注入；**不要**在 Tauri 命令或服务端的 HTTP handler 里写业务规则。
3. **新增 Tauri 命令**：在 `apps/desktop-tauri/src/commands.rs` 实现（只做参数校验、调用 core、事件分发），并在 `apps/desktop-tauri/src/lib.rs` 的 `generate_handler!` 注册。主动下发走 `emit`（`im://message` / `im://conversations`），前端只监听事件、不自行请求网络。
4. **前端改动**：改 `web/src/api.ts` 的 invoke 封装与 `web/src/types.ts` 类型；新增消息类型要同步 `MessageBubble.vue` 渲染与字体/样式。提交前跑 `npm run web:typecheck` 与 `npm run web:build`。
5. **服务端改动**：主链路见 `crates/im-server/src/lib.rs`；PG/Redis 存储见 `pg_redis.rs` / `store.rs`；管理台只做只读查询，**不要**在 admin 路由里加写操作或解密逻辑。
6. **新增环境变量**：同步更新 `README.md` 环境变量表、`docker-compose.yml` 注释与 CI（若影响测试）。

## 验证命令

**全部使用 release，禁止用 debug 结果代替**（仓库根目录执行）：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --release -- -D warnings
cargo test --workspace --release
cargo build --release
npm run web:build
npm run verify             # 串联 typecheck / web build / clippy / test / build，均 release
```

需要真实后端时额外跑条件测试（默认跳过）：

```bash
IM_TEST_DATABASE_URL=postgres://im:im_dev_password@127.0.0.1:5432/im \
IM_TEST_REDIS_URL=redis://127.0.0.1:6379 \
  cargo test --release -p im-server --test pg_redis_roundtrip
IM_SMOKE_SERVER_URL=wss://127.0.0.1:9443 \
  cargo test --release -p im-server --test container_smoke
```

## PR 清单

- [ ] 改动范围符合分层红线，没有在 ports / domain / core 里引入具体 I/O 依赖。
- [ ] 发送链路保持“先落库 → ACK → 再推送”，ACK 前没有 emit。
- [ ] 幂等键、序号单调、位点推进与回执去重都有测试覆盖。
- [ ] 没有把密钥、凭据或明文写进 DTO、日志、错误信息或前端事件。
- [ ] 新增 Cmd / 字段 / 环境变量已同步协议、前端类型、README 与 compose 注释。
- [ ] `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --release -- -D warnings`、`cargo test --workspace --release`、`cargo build --release`、`npm run web:build` 全部通过（CI 同款）。
- [ ] 必要时补充/更新 `npm run test:pg` 等集成测试说明，并说明本地跳过的原因。
- [ ] PR 描述写清楚动机、影响范围与验证结果；不要提交与本次改动无关的文件。

许可证：Apache-2.0。

# DrafftInk IM（校本即时通信）

## 项目定位

DrafftInk IM 是 drafftink 产品线中的校内即时通信组件：Rust 编写核心与服务端，Tauri 2 + Vue 3 构建桌面端。它不是 REST 聊天 Demo，而是基于 **WSS + Protobuf 二进制长连接** 的消息系统，配合字段级加密、会话级序号与位点同步，做到消息不丢、不重、有序。

- **传输**：WSS 长连接，Protobuf 帧（`im-protocol`），应用层 30 秒 Ping/Pong、60 秒无心跳判失效。
- **加密**：消息体在客户端用 AES-256-GCM 加密，服务端只持久化与转发密文，不解密、不记录明文。
- **存储**：服务端 PostgreSQL 权威存储 + Redis 在线路由与跨节点发布订阅；桌面端本地 SQLite 缓存与同步位点；附件密文放 S3/MinIO，消息只存对象 key。
- **管理台**：axum 内嵌的**只读**网页控制台，默认不启用，需 `IM_ADMIN_ADDR` 与 `IM_ADMIN_TOKEN` 同时设置。

## 架构分层与仓库结构

workspace 共 10 个 crate，`default-members = ["apps/desktop-tauri"]`。分层红线见 [CONTRIBUTING.md](CONTRIBUTING.md)。

| 层 | crate | 职责 |
| --- | --- | --- |
| 契约 | `crates/im-ports` | 零 I/O 的 DTO、trait（`MessageStore` / `Transport` / `Cipher` / `ObjectStore`）与稳定错误码 |
| 协议 | `crates/im-protocol` | Protobuf `Frame` / `PbMessage` 编解码、`Cmd` 枚举、错误码回映 |
| 领域 | `crates/im-domain` | 纯业务规则与状态机，只依赖 ports |
| 编排 | `crates/im-core` | `ImService`：发送、同步、回执、撤回等业务编排 |
| 适配器 | `crates/im-storage-sqlite` | 本地 SQLite 消息存储 |
| 适配器 | `crates/im-storage-object` | S3/MinIO 对象存储（手写 SigV4，path-style） |
| 适配器 | `crates/im-crypto` | `Aes256GcmCipher` 字段级加解密 |
| 适配器 | `crates/im-transport` | `LoopbackTransport`（离线演示）与 `WsTransport`（WSS） |
| 服务 | `crates/im-server` | WSS 服务、PG/Redis 存储、内嵌只读管理台 |
| 组装 | `apps/desktop-tauri` | Tauri 命令、依赖注入、事件分发；唯一知道具体 adapter 的层 |

### 主链路协议

发送链路铁律：**先落库 → ACK → 再推送**。推送异步排在 ACK 之后；推送失败不影响消息本身，下次按位点拉取自然会拿到。

1. 客户端本地生成 `client_msg_id`，pending 落 SQLite（`seq = 0`），密文载荷入 `Frame.payload`。
2. `SendMessage(1)` 发到服务端；服务端 `(sender_id, client_msg_id)` 幂等写入，分配会话级权威 `seq`。
3. `MessageAck(2)` 返回 `msg_id / seq / at`；客户端 `ack_message` 提升为权威序号。
4. 服务端按 Redis 中的位置路由，向该用户各设备 `PushMessage(12)`；非最活跃端带 `silent = true` 抑制提醒。
5. 接收端拉取用 `Pull(3)` / `PullResult(4)`；回执用 `Receipt(5)` / `ReceiptAck(6)`，多端通过 `PushReceipt(13)` 扇出。

`Cmd` 枚举取值：`Unspecified=0`、`SendMessage=1`、`MessageAck=2`、`Pull=3`、`PullResult=4`、`Receipt=5`、`ReceiptAck=6`、`Ping=7`、`Pong=8`、`Error=9`、`Join=10`、`JoinAck=11`、`PushMessage=12`、`PushReceipt=13`。`Join` 用于上报会话成员身份，服务端据此扇出。

消息类型 `msg_type`：`1` 文本、`2` 图片、`3` 文件、`4/5` 转发、`6` 语音、`7` 撤回、`8` 跨产品文件卡（网盘 `FileRef` + 能力卡券 ID，只存引用，不含文件字节或密钥）、`9` 白板快照卡（契约 `WhiteboardCardPayload`：`.drn` 快照的网盘 `FileRef` + `docHash` + 能力卡券 ID；点击深链 `drafftink://notes/open?file=...&cap=...&hash=...` 由 drn 打开只读快照）。

## 快速开始

### 前置依赖

- Rust stable（含 `clippy`、`rustfmt`）、Node.js 22、Docker + Docker Compose。

### 1. 启动依赖服务与服务端

```bash
npm run deps:up            # postgres 16 + redis 7 + minio，docker compose up -d
export DATABASE_URL=postgres://im:im_dev_password@127.0.0.1:5432/im
export REDIS_URL=redis://127.0.0.1:6379
npm run server:start       # 等价于 cargo run --release -p im-server
```

`DATABASE_URL` 与 `REDIS_URL` **必须同时设置**：两者都有走 PostgreSQL + Redis 后端；两者都没有走进程内后端（仅演示）；只设一个会直接报错退出。服务端默认监听 `127.0.0.1:9443`，用 `IM_SERVER_ADDR` 覆盖。

不传变量时服务端使用仅含 `localhost` 的临时自签证书。生产用 `IM_TLS_CERT_PEM` 与 `IM_TLS_KEY_PEM` 指向 PEM 文件（两者需同时设置），容器内可挂载 `./deploy/tls` 到 `/etc/im/tls:ro`。

需要只读管理台时再设置：

```bash
export IM_ADMIN_ADDR=127.0.0.1:9444
export IM_ADMIN_TOKEN='换成强随机令牌'
# 浏览器访问 http://127.0.0.1:9444，请求头 Authorization: Bearer <token>
```

`IM_ADMIN_ADDR` 为空则不启用；地址非空但 token 为空则拒绝启用并在 stderr 给出提示。

### 2. 启动桌面端

```bash
npm run tauri:dev:server   # 自动设置 IM_SERVER_URL=wss://127.0.0.1:9443、IM_USER_ID=teacher_1
# 或手动：
export IM_SERVER_URL=wss://127.0.0.1:9443
npm run tauri:dev
```

桌面端服务器地址优先级：**环境变量 `IM_SERVER_URL` > 应用数据目录中的 `server-url.txt`（由 `set_server_url` 命令写入）> 离线 loopback 演示模式**。离线模式下可点击界面的“模拟家长回复”，连上服务端后该入口自动隐藏。

**TLS 信任**（默认严格校验，不再默认跳过）：客户端优先信任 `IM_TLS_CA_CERT` 指定的 CA（或应用数据目录下的 `tls-ca.pem`），支持 `IM_TLS_CERT_SHA256` 叶子指纹固定；仅本地开发可显式设 `IM_TLS_INSECURE=1`。服务端未配置证书时自动生成自签 CA+叶子证书并在启动日志打印叶子 SHA-256，设置 `IM_TLS_CA_OUT` 可导出 CA PEM 供客户端信任。

**附件与语音对象存储**：客户端**不再读取 `IM_OBJECT_*` 凭据**；附件/语音字节以会话密钥加密后，通过服务端 `ObjectGrant` 签发的短期（300 秒）预签名 URL 上传/下载。对象存储凭据只配置在服务端。

### 3. 容器方式（可选）

```bash
docker compose up -d --build im-server
# WSS: wss://127.0.0.1:9443 ；管理台: http://127.0.0.1:9444
```

Dockerfile 为多阶段构建，**只编译 `im-server`**，运行时以非 root 用户 `im` 运行，暴露 `9443`（WSS）与 `9444`（管理台）。

## 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `IM_SERVER_ADDR` | `127.0.0.1:9443` | WSS 监听地址 |
| `DATABASE_URL` | 空 | PostgreSQL 连接串；与 `REDIS_URL` 成对出现才启用持久化后端 |
| `REDIS_URL` | 空 | Redis 连接串；与 `DATABASE_URL` 成对出现 |
| `IM_TLS_CERT_PEM` / `IM_TLS_KEY_PEM` | 空 | 服务端 TLS 证书与私钥文件路径；都为空时生成自签 CA+叶子（SAN: localhost/127.0.0.1/::1），只设一个报错 |
| `IM_TLS_CA_OUT` | 空 | 自签回退或 PEM 模式下导出 CA PEM 的文件路径（供客户端 `IM_TLS_CA_CERT` 信任） |
| `IM_TLS_CA_CERT` | 空 | 桌面端信任的 CA PEM 路径（校内 CA 或服务端导出的自签 CA）；未设时读应用数据目录 `tls-ca.pem` |
| `IM_TLS_CERT_SHA256` | 空 | 桌面端叶子证书 SHA-256 指纹固定（hex，可带 `:`）；须与 CA 校验同时通过 |
| `IM_TLS_INSECURE` | 空 | 设为 `1` 时桌面端跳过证书校验（仅本地开发；默认严格校验） |
| `IM_ADMIN_ADDR` | 空 | 只读管理台监听地址；为空不启用 |
| `IM_ADMIN_TOKEN` | 空 | 管理台 Bearer token；为空时即使设了地址也不启用 |
| `IM_SERVER_URL` | 空 | 桌面端 WSS 地址；优先级高于本地配置文件 |
| `IM_USER_ID` | `teacher_1` | 桌面端身份兜底；已登录时以登录账号为准 |
| `IM_DEVICE_ID` | `desktop-<pid>` | 桌面端设备 ID，用于多端路由 |
| `IM_AUTH_SECRET` | 空 | 服务端令牌签名密钥；设置后强制登录鉴权，未设置进入兼容模式（信任自报身份，仅限本地开发） |
| `IM_AUTH_TOKEN_TTL_SECS` | `604800` | 登录令牌有效期（秒） |
| `IM_BOOTSTRAP_USER` / `IM_BOOTSTRAP_PASSWORD` | 空 | 服务端启动时幂等开户；配合 `IM_BOOTSTRAP_NAME` / `IM_BOOTSTRAP_ROLE`（默认 `teacher`） |
| `IM_BOOTSTRAP_ORG` | 空 | 组织架构 JSON 文件路径（`{units, members}`，参考 `deploy/org.example.json`），服务端启动时幂等导入学校/年级/班级与成员 |
| `IM_OBJECT_ENDPOINT` | 空 | **服务端** S3/MinIO/Silo 端点；设置后启用预签名授权（客户端不读该变量） |
| `IM_OBJECT_BUCKET` | 空 | **服务端** 对象存储桶名 |
| `IM_OBJECT_ACCESS_KEY` / `IM_OBJECT_SECRET_KEY` | 空 | **服务端** 对象存储凭据（不再下发给客户端） |
| `IM_OBJECT_REGION` | `us-east-1` | 对象存储区域 |
| `IM_TEST_DATABASE_URL` / `IM_TEST_REDIS_URL` | 空 | 设置后运行 PG/Redis 实连集成测试，否则跳过 |
| `IM_SMOKE_SERVER_URL` | 空 | 设置后对运行中服务端跑容器冒烟测试，否则跳过 |
| `IM_PORT` / `IM_ADMIN_PORT` | `9443` / `9444` | compose 宿主机映射端口 |
| `PG_PORT` / `REDIS_PORT` / `MINIO_PORT` | `5432` / `6379` / `9000` | compose 宿主机映射端口 |

错误码稳定：`E_IM_INVALID_ARGUMENT`、`E_IM_NOT_FOUND`、`E_IM_CONFLICT`、`E_IM_STORAGE`、`E_IM_CRYPTO`、`E_IM_TRANSPORT`、`E_IM_UNAUTHORIZED`。前端按 `code` 分支，不解析 `message` 文案。

## API 概览

### WSS 命令（`im-protocol`）

见上文 `Cmd` 枚举与发送链路。帧字段：`cmd / seq / msg_id / client_msg_id / conv_id / sender_id / timestamp / payload / error_code / messages / msg_type / receipt_kind / limit / device_id / target_conn_id / silent / reply_to_msg_id / member_ids / group_name / users`。`payload` 在客户端已是密文，服务端不解密。

登录与会话密钥：`Login(26)`（payload 为 `{userId,password}` JSON）→ `LoginAck(27)`（payload 为 `{token,userId}`）；`KeySync(24)` → `KeySyncAck(25)`（payload 为 `{keys:[{convId,key(hex32)}]}`，仅下发给会话成员）。握手期可携带 `Authorization: Bearer <token>`，服务端校验并绑定连接身份；强制模式（设置了 `IM_AUTH_SECRET`）下业务帧的 `sender_id` 必须与绑定身份一致。

对象授权：`ObjectGrant(28)`（payload `{op:"put"|"get"|"delete"|"refer", convId, objectKey}`）→ `ObjectGrantAck(29)`（payload `{url, expiresIn}`；`refer` 返回空 url）。对象键必须为 `conv/{convId}/{kind}/{name}`：put/delete 仅限对象所属会话成员且前缀匹配；get 允许所属会话成员或已通过 `refer` 登记的目标会话成员；`refer` 由能读该对象且属于目标会话的成员发起。服务端未配置对象存储时返回 `E_IM_STORAGE`（失败关闭）。

会话目录：`ListConversations(30)` → `ListConversationsAck(31)`（payload 为 `Conversation[]` JSON，仅返回当前绑定身份所属会话）；建群/邀请成功后服务端向新成员在线设备推 `PushConversations(32)`，客户端据此同步目录、`Join` 并 `KeySync`。启用 `KeyStore` 时缺会话密钥会直接返回 `E_IM_CRYPTO` 拒绝发送，不静默回退全局密钥。

组织架构：`ListOrg(33)` → `ListOrgAck(34)`（payload 为 `OrgSnapshot` JSON：`{units:[{unitId,name,parentId,kind}], members:[{unitId,userId,displayName,role}]}`），供桌面通讯录、按组织选人建群与 @ 候选；管理台 `GET /api/org` 同口径。断线重连时客户端自动 `sync_conversations` + `KeySync` + 逐会话按 cursor 补拉离线消息，并通过 `im://connection` 更新真实连接状态。

### 安全模型

- **TLS**：服务端优先使用 `IM_TLS_CERT_PEM`/`IM_TLS_KEY_PEM`（校内 CA 签发）；未配置时生成一次性自签 CA + 叶子证书（SAN: `localhost` / `127.0.0.1` / `::1`）。客户端默认严格校验：信任 webpki 公共根，或 `IM_TLS_CA_CERT` / 数据目录 `tls-ca.pem` 指定的 CA，可选 `IM_TLS_CERT_SHA256` 叶子指纹固定；仅 `IM_TLS_INSECURE=1` 显式关闭。
- **身份**：`IM_AUTH_SECRET` 强制登录后，口令（PBKDF2-HMAC-SHA256）换 HMAC 令牌，握手绑定连接身份，业务帧不能冒充。
- **消息机密性**：服务端按会话成员下发 32 字节会话密钥（`conversation_keys`，按 `epoch` 多版本），客户端按会话密钥 AES-256-GCM 加解密，密钥以设备 KEK 加密存 `im.keys.sqlite3`；附件/语音字节同样先加密再上传。`KeySync` 仅下发成员 `join_seq` 可见范围内的版本（当前密钥 + 入群后退役的旧版本用于解在途消息），缺密钥时拒绝发送而非静默降级。
- **成员变更与历史隔离**：`conversation_members.join_seq` 记录新成员加入时的会话 `max_seq`，`Pull` 只返回 `seq > join_seq` 的消息；邀请新成员或成员退出时事务内轮换会话密钥并推送 `PushConversations` 通知剩余成员 `KeySync`，使新成员解不开入群前历史、退出者解不开后续消息。
- **对象存储**：S3 凭据只在服务端；客户端仅申请 300 秒预签名 URL（`ObjectGrant`），按会话前缀与成员关系授权，转发以 `refer` 显式登记。附件/语音字节用服务端托管的**对象级独立密钥**（`object_keys`，32 字节，Put 时生成、Get 时下发）加密，与会话密钥解耦；转发到目标会话后，被授权成员取得同一对象密钥即可解密，不再受会话密钥轮换影响。对象密钥由客户端适配器持有，不返回给前端。

### Tauri 命令（`apps/desktop-tauri`）

| 类别 | 命令 |
| --- | --- |
| 配置与登录 | `server_url`、`set_server_url`、`auth_state`、`login`、`logout` |
| 会话与同步 | `bootstrap`、`list_conversations`、`list_messages`、`sync_conversation`、`group_members`、`list_users` |
| 群管理 | `create_group`、`invite_members`、`leave_group` |
| 发送 | `send_text`、`send_attachment`、`send_forward`、`send_file_card`、`send_voice`、`send_whiteboard_card` |
| 读取 | `get_attachment`、`get_voice` |
| 状态与回执 | `recall_message`、`mark_read`、`confirm_message` |
| 演示 | `demo_peer_reply` |

请求—响应走 `invoke`，服务端主动下发走 `emit`：`im://message`（消息批次，含 `silent` 标志）、`im://conversations`（会话列表变化）。前端只监听事件，不自行发起网络请求。

### 内嵌管理台路由（axum，只读）

全部需要 `Authorization: Bearer <IM_ADMIN_TOKEN>`。

| 路由 | 说明 |
| --- | --- |
| `GET /` | 单页控制台 |
| `GET /api/overview` | 后端类型、节点、运行时间、会话/消息/用户/在线设备数 |
| `GET /api/conversations` | 会话列表、类型、成员数、`max_seq` |
| `GET /api/messages?conv_id=&limit=` | 消息元数据；只显示密文字节数，不含明文 |
| `GET /api/routes` | 用户 → 设备 → 节点的在线路由 |

## 数据模型简述

- **Conversation**：`conv_id`、`conv_key`、`kind`（单聊/群聊）、`max_seq`、`last_msg_at`、`join_seq`、`unread`。会话是序号分配的唯一权威；单聊 `conv_id` 由双方 UID 确定性推导。
- **MemberState**：`read_seq / recv_seq / join_seq / unread`；`read_seq` 为用户级（跨端共享），`join_seq` 屏蔽入群前历史。
- **Message**：`msg_id / conv_id / seq / sender_id / client_msg_id / msg_type / content(密文) / status / send_at / reply_to`。只追加不修改；`(sender_id, client_msg_id)` 与 `(conv_id, seq>0)` 唯一去重。
- **状态机**：`sending → sent / failed`，`failed → sending`；`sent` 为终态。`seq = 0` 表示尚未拿到权威序号的本地 pending。
- **Receipt**：送达 / 阅读 / 确认三层（`kind = 1/2/3`），确认隐含阅读、阅读隐含送达。
- **同步**：读扩散（拉模式），消息只存一份，各端维护位点；`Pull(3)` 按 `(conv_id, seq)` 游标增量拉取。

## 验证命令

**所有 Rust 编译验证一律使用 release**（仓库根目录执行）：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --release -- -D warnings
cargo test --workspace --release
cargo build --release
npm run web:build          # vue-tsc --noEmit && vite build
npm run verify             # 串联 typecheck / web build / clippy / test / build（均 release）
```

条件集成测试（默认跳过）：

```bash
IM_TEST_DATABASE_URL=postgres://im:im_dev_password@127.0.0.1:5432/im \
IM_TEST_REDIS_URL=redis://127.0.0.1:6379 \
  cargo test --release -p im-server --test pg_redis_roundtrip
IM_SMOKE_SERVER_URL=wss://127.0.0.1:9443 \
  cargo test --release -p im-server --test container_smoke
```

CI（`.github/workflows/ci.yml`）在 Linux 上安装 WebKitGTK 后执行格式化检查与上述 release 验证，并单独构建服务端镜像；打 `v*` 标签或手动触发时构建 Windows NSIS 安装包并发布 Release。

## 许可证

Apache-2.0，见 [LICENSE](LICENSE)。第三方依赖说明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

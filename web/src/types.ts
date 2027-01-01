export type ConversationKind = 'single' | 'group'
export type MessageStatus = 'sending' | 'sent' | 'failed'
export type ReceiptKind = 'delivered' | 'read' | 'confirmed'

export interface Conversation {
  convId: string
  convKey: string
  kind: ConversationKind
  title: string
  maxSeq: number
  lastMsgAt: number
  joinSeq: number
  unread: number
}

export interface Receipt {
  msgId: string
  convId: string
  userId: string
  kind: ReceiptKind
  at: number
}

export interface AttachmentView {
  name: string
  mime: string
  size: number
  dataUrl?: string | null
  objectKey?: string | null
}

export interface ForwardItem {
  senderId: string
  sendAt: number
  msgType: number
  contentText: string
  attachment?: AttachmentView | null
}

export interface ForwardView {
  title: string
  items: ForwardItem[]
}

export interface VoiceView {
  durationMs: number
  mime: string
  size: number
  objectKey: string
}

/** 跨产品 FileRef（来自 drafftink-contracts，wire 为 camelCase）。 */
export interface FileRef {
  fileId: string
  objectKey: string
  contentHash: string
  sizeBytes: number
  mime: string
  versionId?: string | null
  capabilityJti?: string | null
}

/** msgType=8 文件卡：只含网盘引用与能力卡券 ID。 */
export interface FileCardView {
  title: string
  file: FileRef
  capabilityJti: string
}

/** msgType=9 白板快照卡：`.drn` 快照的网盘引用 + 文档哈希 + 能力卡券 ID。 */
export interface WhiteboardCardView {
  title: string
  docHash: string
  nodeId?: string | null
  file: FileRef
  capabilityJti: string
}

export interface MessageView {
  msgId: string
  convId: string
  seq: number
  senderId: string
  clientMsgId: string
  msgType: number
  contentText: string
  status: MessageStatus
  sendAt: number
  replyTo: string | null
  attachment: AttachmentView | null
  forward: ForwardView | null
  voice: VoiceView | null
  fileCard?: FileCardView | null
  whiteboardCard?: WhiteboardCardView | null
  receipts: Receipt[]
  /** 会话密钥未同步时的占位消息；拿到密钥后重新加载即恢复。 */
  undecryptable?: boolean
}

export interface MessageBatchEvent {
  convId: string
  messages: MessageView[]
  silent: boolean
}

export interface ConnectionStateEvent {
  connected: boolean
}

export interface GroupInfo {
  convId: string
  title: string
  ownerId: string
  members: string[]
}

export interface BootstrapDto {
  me: string
  activeConvId: string
  demoMode: boolean
  conversations: Conversation[]
  messages: MessageView[]
}

export interface OrgUnit {
  unitId: string
  name: string
  parentId: string | null
  kind: string
}

export interface OrgMember {
  unitId: string
  userId: string
  displayName: string
  role: string
}

export interface OrgSnapshot {
  units: OrgUnit[]
  members: OrgMember[]
}

export interface AuthState {
  loggedIn: boolean
  userId: string | null
  serverUrl: string | null
}

export interface ErrorPayload {
  code: string
  message: string
}

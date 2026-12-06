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
  receipts: Receipt[]
}

export interface MessageBatchEvent {
  convId: string
  messages: MessageView[]
  silent: boolean
}

export interface BootstrapDto {
  me: string
  activeConvId: string
  demoMode: boolean
  conversations: Conversation[]
  messages: MessageView[]
}

export interface ErrorPayload {
  code: string
  message: string
}

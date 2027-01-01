import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type {
  BootstrapDto,
  Conversation,
  FileCardView,
  ForwardItem,
  GroupInfo,
  OrgSnapshot,
  AuthState,
  ConnectionStateEvent,
  MessageBatchEvent,
  MessageView,
  WhiteboardCardView,
} from './types'

export const EVENT_MESSAGE = 'im://message'
export const EVENT_CONVERSATIONS = 'im://conversations'
export const EVENT_CONNECTION = 'im://connection'

export function authState(): Promise<AuthState> {
  return invoke<AuthState>('auth_state')
}

export function login(userId: string, password: string): Promise<void> {
  return invoke<void>('login', { userId, password })
}

export function logout(): Promise<void> {
  return invoke<void>('logout')
}

export function getServerUrl(): Promise<string | null> {
  return invoke<string | null>('server_url')
}

export function setServerUrl(url: string): Promise<void> {
  return invoke<void>('set_server_url', { url })
}

export function bootstrap(): Promise<BootstrapDto> {
  return invoke<BootstrapDto>('bootstrap')
}

export function listConversations(): Promise<Conversation[]> {
  return invoke<Conversation[]>('list_conversations')
}

export function createGroup(title: string, memberIds: string[]): Promise<GroupInfo> {
  return invoke<GroupInfo>('create_group', { title, memberIds })
}

export function inviteMembers(convId: string, memberIds: string[]): Promise<string[]> {
  return invoke<string[]>('invite_members', { convId, memberIds })
}

export function leaveGroup(convId: string): Promise<void> {
  return invoke<void>('leave_group', { convId })
}

export function groupMembers(convId: string): Promise<string[]> {
  return invoke<string[]>('group_members', { convId })
}

export function listUsers(): Promise<string[]> {
  return invoke<string[]>('list_users')
}

export function orgDirectory(): Promise<OrgSnapshot> {
  return invoke<OrgSnapshot>('org_directory')
}

export function openSingleChat(peerId: string, displayName?: string): Promise<string> {
  return invoke<string>('open_single_chat', { peerId, displayName: displayName ?? null })
}

export function listMessages(convId: string, limit = 200): Promise<MessageView[]> {
  return invoke<MessageView[]>('list_messages', { convId, limit })
}

export function syncConversation(convId: string, limit = 100): Promise<MessageView[]> {
  return invoke<MessageView[]>('sync_conversation', { convId, limit })
}

export function sendText(
  convId: string,
  text: string,
  replyTo?: string | null,
): Promise<MessageView> {
  return invoke<MessageView>('send_text', {
    convId,
    text,
    replyTo: replyTo ?? null,
  })
}

export function sendAttachment(
  convId: string,
  msgType: number,
  name: string,
  mime: string,
  bytes: Uint8Array,
  replyTo?: string | null,
): Promise<MessageView> {
  return invoke<MessageView>('send_attachment', {
    convId,
    attachment: {
      msgType,
      name,
      mime,
      bytes,
      replyTo: replyTo ?? null,
    },
  })
}

export function getAttachment(convId: string, msgId: string): Promise<Uint8Array> {
  return invoke<Uint8Array>('get_attachment', { convId, msgId })
}

export function sendForward(
  convId: string,
  title: string,
  items: ForwardItem[],
  replyTo?: string | null,
): Promise<MessageView> {
  return invoke<MessageView>('send_forward', {
    convId,
    payload: { title, items, sourceMsgId: null },
    replyTo: replyTo ?? null,
  })
}

export function sendVoice(
  convId: string,
  bytes: Uint8Array,
  durationMs: number,
  mime: string,
  replyTo?: string | null,
): Promise<MessageView> {
  return invoke<MessageView>('send_voice', {
    convId,
    voice: { bytes, durationMs, mime, replyTo: replyTo ?? null },
  })
}

/** 发送文件卡（msgType=8）：只传网盘引用与能力卡券 ID，不传文件字节。 */
export function sendFileCard(
  convId: string,
  card: FileCardView,
  replyTo?: string | null,
): Promise<MessageView> {
  return invoke<MessageView>('send_file_card', {
    convId,
    card,
    replyTo: replyTo ?? null,
  })
}

/** 发送白板快照卡（msgType=9）：只传 `.drn` 快照的网盘引用、文档哈希与能力卡券 ID。 */
export function sendWhiteboardCard(
  convId: string,
  card: WhiteboardCardView,
  replyTo?: string | null,
): Promise<MessageView> {
  return invoke<MessageView>('send_whiteboard_card', {
    convId,
    card,
    replyTo: replyTo ?? null,
  })
}

export function getVoice(convId: string, msgId: string): Promise<Uint8Array> {
  return invoke<Uint8Array>('get_voice', { convId, msgId })
}

export function recallMessage(convId: string, msgId: string): Promise<MessageView> {
  return invoke<MessageView>('recall_message', { convId, msgId })
}

export function markRead(convId: string): Promise<Conversation[]> {
  return invoke<Conversation[]>('mark_read', { convId })
}

export function confirmMessage(convId: string, msgId: string): Promise<MessageView> {
  return invoke<MessageView>('confirm_message', { convId, msgId })
}

export function demoPeerReply(convId: string, text: string): Promise<MessageView> {
  return invoke<MessageView>('demo_peer_reply', { convId, text })
}

export function listenMessages(handler: (event: MessageBatchEvent) => void) {
  return listen<MessageBatchEvent>(EVENT_MESSAGE, (event) => handler(event.payload))
}

export function listenConversations(handler: (conversations: Conversation[]) => void) {
  return listen<Conversation[]>(EVENT_CONVERSATIONS, (event) => handler(event.payload))
}

export function listenConnection(handler: (state: ConnectionStateEvent) => void) {
  return listen<ConnectionStateEvent>(EVENT_CONNECTION, (event) => handler(event.payload))
}

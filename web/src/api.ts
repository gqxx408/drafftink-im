import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type {
  BootstrapDto,
  Conversation,
  MessageBatchEvent,
  MessageView,
} from './types'

export const EVENT_MESSAGE = 'im://message'
export const EVENT_CONVERSATIONS = 'im://conversations'

export function bootstrap(): Promise<BootstrapDto> {
  return invoke<BootstrapDto>('bootstrap')
}

export function listConversations(): Promise<Conversation[]> {
  return invoke<Conversation[]>('list_conversations')
}

export function listMessages(convId: string, limit = 200): Promise<MessageView[]> {
  return invoke<MessageView[]>('list_messages', { conv_id: convId, limit })
}

export function syncConversation(convId: string, limit = 100): Promise<MessageView[]> {
  return invoke<MessageView[]>('sync_conversation', { conv_id: convId, limit })
}

export function sendText(convId: string, text: string): Promise<MessageView> {
  return invoke<MessageView>('send_text', { conv_id: convId, text })
}

export function markRead(convId: string): Promise<Conversation[]> {
  return invoke<Conversation[]>('mark_read', { conv_id: convId })
}

export function confirmMessage(convId: string, msgId: string): Promise<MessageView> {
  return invoke<MessageView>('confirm_message', { conv_id: convId, msg_id: msgId })
}

export function demoPeerReply(convId: string, text: string): Promise<MessageView> {
  return invoke<MessageView>('demo_peer_reply', { conv_id: convId, text })
}

export function listenMessages(handler: (event: MessageBatchEvent) => void) {
  return listen<MessageBatchEvent>(EVENT_MESSAGE, (event) => handler(event.payload))
}

export function listenConversations(handler: (conversations: Conversation[]) => void) {
  return listen<Conversation[]>(EVENT_CONVERSATIONS, (event) => handler(event.payload))
}

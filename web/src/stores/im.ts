import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import * as api from '../api'
import type { BootstrapDto, Conversation, MessageBatchEvent, MessageView } from '../types'

function errorText(err: unknown): string {
  if (err && typeof err === 'object' && 'message' in err) {
    return String((err as { message: unknown }).message)
  }
  return String(err)
}

function sortMessages(list: MessageView[]): MessageView[] {
  return [...list].sort((a, b) => {
    const pendingA = a.seq === 0 ? 1 : 0
    const pendingB = b.seq === 0 ? 1 : 0
    if (pendingA !== pendingB) return pendingA - pendingB
    if (a.seq !== b.seq) return a.seq - b.seq
    return a.sendAt - b.sendAt
  })
}

export const useImStore = defineStore('im', () => {
  const me = ref('')
  const demoMode = ref(false)
  const conversations = ref<Conversation[]>([])
  const activeConvId = ref('')
  const messagesByConv = ref<Record<string, MessageView[]>>({})
  const loading = ref(false)
  const busy = ref(false)
  const error = ref('')

  const activeConversation = computed(
    () => conversations.value.find((c) => c.convId === activeConvId.value) ?? null,
  )
  const messages = computed(() => messagesByConv.value[activeConvId.value] ?? [])

  let unlistenMessages: (() => void) | undefined
  let unlistenConversations: (() => void) | undefined

  function applyBatch(event: MessageBatchEvent) {
    const current = messagesByConv.value[event.convId] ?? []
    const merged = new Map<string, MessageView>()
    for (const message of current) merged.set(message.msgId, message)
    for (const message of event.messages) merged.set(message.msgId, message)
    messagesByConv.value = {
      ...messagesByConv.value,
      [event.convId]: sortMessages([...merged.values()]),
    }
  }

  function applyConversations(list: Conversation[]) {
    conversations.value = [...list].sort((a, b) => b.lastMsgAt - a.lastMsgAt)
  }

  async function reloadMessages(convId: string) {
    const list = await api.listMessages(convId, 200)
    messagesByConv.value = {
      ...messagesByConv.value,
      [convId]: sortMessages(list),
    }
  }

  async function initialize() {
    loading.value = true
    error.value = ''
    try {
      const boot: BootstrapDto = await api.bootstrap()
      me.value = boot.me
      demoMode.value = boot.demoMode
      applyConversations(boot.conversations)
      activeConvId.value = boot.activeConvId
      messagesByConv.value = {
        ...messagesByConv.value,
        [boot.activeConvId]: sortMessages(boot.messages),
      }
      await markRead(boot.activeConvId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      loading.value = false
    }
  }

  async function selectConversation(convId: string) {
    if (!convId || activeConvId.value === convId) return
    activeConvId.value = convId
    error.value = ''
    try {
      if ((messagesByConv.value[convId] ?? []).length === 0) {
        await reloadMessages(convId)
      }
      await markRead(convId)
    } catch (err) {
      error.value = errorText(err)
    }
  }

  async function markRead(convId = activeConvId.value) {
    if (!convId) return
    const list = await api.markRead(convId)
    applyConversations(list)
    await reloadMessages(convId)
  }

  async function sync() {
    const convId = activeConvId.value
    if (!convId || busy.value) return
    busy.value = true
    error.value = ''
    try {
      await api.syncConversation(convId, 100)
      await reloadMessages(convId)
      await markRead(convId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      busy.value = false
    }
  }

  async function send(text: string) {
    const convId = activeConvId.value
    const trimmed = text.trim()
    if (!convId || !trimmed || busy.value) return
    busy.value = true
    error.value = ''
    try {
      const view = await api.sendText(convId, trimmed)
      applyBatch({ convId, messages: [view], silent: false })
      await reloadMessages(convId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      busy.value = false
    }
  }

  async function confirm(msgId: string) {
    const convId = activeConvId.value
    if (!convId) return
    try {
      const view = await api.confirmMessage(convId, msgId)
      applyBatch({ convId, messages: [view], silent: false })
    } catch (err) {
      error.value = errorText(err)
    }
  }

  async function demoReply(text: string) {
    const convId = activeConvId.value
    if (!convId || !text.trim() || busy.value) return
    busy.value = true
    try {
      await api.demoPeerReply(convId, text.trim())
      await reloadMessages(convId)
      await markRead(convId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      busy.value = false
    }
  }

  async function startListeners() {
    unlistenMessages = await api.listenMessages(applyBatch)
    unlistenConversations = await api.listenConversations(applyConversations)
  }

  function stopListeners() {
    unlistenMessages?.()
    unlistenConversations?.()
  }

  return {
    me,
    demoMode,
    conversations,
    activeConvId,
    messagesByConv,
    loading,
    busy,
    error,
    messages,
    activeConversation,
    initialize,
    selectConversation,
    sync,
    send,
    confirm,
    demoReply,
    startListeners,
    stopListeners,
  }
})

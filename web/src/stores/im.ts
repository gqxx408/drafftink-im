import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import * as api from '../api'
import type {
  BootstrapDto,
  ConnectionStateEvent,
  Conversation,
  ForwardItem,
  MessageBatchEvent,
  OrgSnapshot,
  MessageView,
} from '../types'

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
  const users = ref<string[]>([])
  const org = ref<OrgSnapshot>({ units: [], members: [] })
  const groupMembersByConv = ref<Record<string, string[]>>({})
  const loading = ref(false)
  const connected = ref(false)
  const busy = ref(false)
  const error = ref('')
  const messageSearch = ref('')
  const replyingTo = ref<MessageView | null>(null)

  const activeConversation = computed(
    () => conversations.value.find((c) => c.convId === activeConvId.value) ?? null,
  )
  const messages = computed(() => messagesByConv.value[activeConvId.value] ?? [])
  const mentionCandidates = computed(() => {
    const ids = new Set<string>([
      ...users.value,
      ...org.value.members.map((member) => member.userId),
    ])
    for (const list of Object.values(messagesByConv.value)) {
      for (const message of list) ids.add(message.senderId)
    }
    ids.delete(me.value)
    return [me.value, ...Array.from(ids).sort()].filter(Boolean)
  })
  // 撤回用 tombstone 消息派生：msgType=7 的 replyTo 指向被撤回消息。
  const recalledIdsByConv = computed<Record<string, Set<string>>>(() => {
    const result: Record<string, Set<string>> = {}
    for (const [convId, list] of Object.entries(messagesByConv.value)) {
      const ids = new Set<string>()
      for (const message of list) {
        if (message.msgType === 7 && message.replyTo) ids.add(message.replyTo)
      }
      result[convId] = ids
    }
    return result
  })

  let unlistenMessages: (() => void) | undefined
  let unlistenConversations: (() => void) | undefined
  let unlistenConnection: (() => void) | undefined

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
      await refreshUsers()
      await refreshOrg()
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
    replyingTo.value = null
    try {
      // 切换会话时按 cursor 补拉离线增量（服务端只返回 join_seq 之后的消息）。
      await api.syncConversation(convId, 100)
      await markRead(convId)
      if (conversations.value.find((c) => c.convId === convId)?.kind === 'group') {
        await loadGroupMembers(convId)
      }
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
      const replyTo = replyingTo.value?.msgId ?? null
      const view = await api.sendText(convId, trimmed, replyTo)
      applyBatch({ convId, messages: [view], silent: false })
      replyingTo.value = null
      await reloadMessages(convId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      busy.value = false
    }
  }

  function readAsBytes(file: File): Promise<Uint8Array> {
    return file.arrayBuffer().then((buffer) => new Uint8Array(buffer))
  }

  async function sendAttachment(msgType: 2 | 3, file: File) {
    const convId = activeConvId.value
    if (!convId || busy.value) return
    busy.value = true
    error.value = ''
    try {
      const bytes = await readAsBytes(file)
      const replyTo = replyingTo.value?.msgId ?? null
      const view = await api.sendAttachment(
        convId,
        msgType,
        file.name,
        file.type || 'application/octet-stream',
        bytes,
        replyTo,
      )
      applyBatch({ convId, messages: [view], silent: false })
      replyingTo.value = null
      await reloadMessages(convId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      busy.value = false
    }
  }

  async function sendForward(targetConvId: string, title: string, items: ForwardItem[]) {
    if (!targetConvId || items.length === 0 || busy.value) return
    busy.value = true
    error.value = ''
    try {
      const view = await api.sendForward(targetConvId, title, items)
      applyBatch({ convId: targetConvId, messages: [view], silent: false })
      await reloadMessages(targetConvId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      busy.value = false
    }
  }

  async function sendVoice(bytes: Uint8Array, durationMs: number, mime: string) {
    const convId = activeConvId.value
    if (!convId || bytes.length === 0 || busy.value) return
    busy.value = true
    error.value = ''
    try {
      const replyTo = replyingTo.value?.msgId ?? null
      const view = await api.sendVoice(convId, bytes, durationMs, mime, replyTo)
      applyBatch({ convId, messages: [view], silent: false })
      replyingTo.value = null
      await reloadMessages(convId)
    } catch (err) {
      error.value = errorText(err)
    } finally {
      busy.value = false
    }
  }

  async function recall(msgId: string) {
    const convId = activeConvId.value
    if (!convId || busy.value) return
    busy.value = true
    error.value = ''
    try {
      const view = await api.recallMessage(convId, msgId)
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

  async function refreshUsers() {
    try {
      users.value = await api.listUsers()
    } catch (err) {
      error.value = errorText(err)
    }
  }

  async function refreshOrg() {
    try {
      org.value = await api.orgDirectory()
    } catch (err) {
      error.value = errorText(err)
    }
  }

  async function loadGroupMembers(convId: string) {
    try {
      groupMembersByConv.value = {
        ...groupMembersByConv.value,
        [convId]: await api.groupMembers(convId),
      }
    } catch (err) {
      error.value = errorText(err)
    }
  }

  async function createGroup(title: string, memberIds: string[]) {
    if (busy.value) return null
    busy.value = true
    error.value = ''
    try {
      const info = await api.createGroup(title, memberIds)
      groupMembersByConv.value = {
        ...groupMembersByConv.value,
        [info.convId]: info.members,
      }
      applyConversations(await api.listConversations())
      activeConvId.value = info.convId
      messagesByConv.value = { ...messagesByConv.value, [info.convId]: [] }
      await refreshUsers()
      return info
    } catch (err) {
      error.value = errorText(err)
      return null
    } finally {
      busy.value = false
    }
  }

  async function inviteMembers(convId: string, memberIds: string[]) {
    if (busy.value) return false
    busy.value = true
    error.value = ''
    try {
      const members = await api.inviteMembers(convId, memberIds)
      groupMembersByConv.value = { ...groupMembersByConv.value, [convId]: members }
      await refreshUsers()
      return true
    } catch (err) {
      error.value = errorText(err)
      return false
    } finally {
      busy.value = false
    }
  }

  async function leaveGroup(convId: string) {
    try {
      await api.leaveGroup(convId)
      applyConversations(await api.listConversations())
      if (activeConvId.value === convId) {
        activeConvId.value = conversations.value[0]?.convId ?? ''
      }
    } catch (err) {
      error.value = errorText(err)
    }
  }

  function setReply(message: MessageView | null) {
    replyingTo.value = message
  }

  function setMessageSearch(value: string) {
    messageSearch.value = value
  }

  function findMessage(msgId: string): MessageView | null {
    return messagesByConv.value[activeConvId.value]?.find((message) => message.msgId === msgId) ?? null
  }

  function applyConnection(state: ConnectionStateEvent) {
    connected.value = state.connected
  }

  async function startListeners() {
    unlistenMessages = await api.listenMessages(applyBatch)
    unlistenConversations = await api.listenConversations(applyConversations)
    unlistenConnection = await api.listenConnection(applyConnection)
  }

  function stopListeners() {
    unlistenMessages?.()
    unlistenConversations?.()
    unlistenConnection?.()
  }

  return {
    me,
    demoMode,
    conversations,
    activeConvId,
    messagesByConv,
    connected,
    users,
    org,
    groupMembersByConv,
    loading,
    busy,
    error,
    messages,
    mentionCandidates,
    recalledIdsByConv,
    activeConversation,
    replyingTo,
    messageSearch,
    setReply,
    setMessageSearch,
    findMessage,
    initialize,
    selectConversation,
    sync,
    send,
    sendAttachment,
    sendForward,
    sendVoice,
    recall,
    confirm,
    demoReply,
    refreshUsers,
    refreshOrg,
    loadGroupMembers,
    createGroup,
    inviteMembers,
    leaveGroup,
    startListeners,
    stopListeners,
  }
})

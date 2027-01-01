<!--
  来源：HuLaSpark/HuLa (Apache-2.0)，聊天记录弹窗参考 src/views/chatHistory/index.vue，
        @成员选择参考 src/components/rightBox/MsgInput.vue，多选转发参考 ChatMsgMultiChoose.vue；
        语音录制参考 src/components/rightBox/VoiceRecorder.vue 的交互流程。
  修改：2026-12-05 增加聊天记录、附件、@提醒；2026-12-06 增加多选转发、语音录制与转发预览。
  许可：本文件作为组合作品的一部分遵循 AGPLv3；原 Apache-2.0 声明见 THIRD_PARTY_NOTICES.md。
-->
<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from 'vue'
import { NButton, NModal, NPopover, NVirtualList } from 'naive-ui'
import { useImStore } from '../stores/im'
import type { ForwardItem, ForwardView, MessageView } from '../types'
import MessageBubble from './MessageBubble.vue'
import EmojiPanel from './EmojiPanel.vue'
import GroupDialog from './GroupDialog.vue'

const store = useImStore()
const draft = ref('')
const composerInput = ref<HTMLTextAreaElement | null>(null)

const selectionMode = ref(false)
const selectedIds = ref<string[]>([])
const forwardPreview = ref<ForwardView | null>(null)
const forwardPreviewVisible = ref(false)
const forwardPickerVisible = ref(false)

const recording = ref(false)
const recordSeconds = ref(0)
const voiceError = ref('')
let mediaRecorder: MediaRecorder | null = null
let recordStream: MediaStream | null = null
let recordChunks: Blob[] = []
let recordTimer: number | null = null

const keyword = computed(() => store.messageSearch.trim())
const visibleMessages = computed(() => {
  if (!keyword.value) return store.messages
  const needle = keyword.value.toLowerCase()
  return store.messages.filter(
    (message) =>
      message.contentText.toLowerCase().includes(needle) ||
      message.senderId.toLowerCase().includes(needle),
  )
})

const selectedMessages = computed(() =>
  store.messages.filter((message) => selectedIds.value.includes(message.msgId)),
)

function toggleSelected(msgId: string) {
  selectedIds.value = selectedIds.value.includes(msgId)
    ? selectedIds.value.filter((id) => id !== msgId)
    : [...selectedIds.value, msgId]
}

function toForwardItem(message: MessageView): ForwardItem {
  return {
    senderId: message.senderId,
    sendAt: message.sendAt,
    msgType: message.msgType,
    contentText: message.contentText,
    attachment: message.attachment,
  }
}

function startForward(message: MessageView) {
  selectionMode.value = true
  selectedIds.value = [message.msgId]
  forwardPickerVisible.value = true
}

async function confirmForward(targetConvId: string) {
  const items = selectedMessages.value.map(toForwardItem)
  if (items.length === 0 || targetConvId === store.activeConvId) return
  const title = items.length > 1 ? '合并转发' : '转发消息'
  await store.sendForward(targetConvId, title, items)
  selectionMode.value = false
  selectedIds.value = []
  forwardPickerVisible.value = false
}

function cancelSelection() {
  selectionMode.value = false
  selectedIds.value = []
  forwardPickerVisible.value = false
}

function previewForward(forward: ForwardView) {
  forwardPreview.value = forward
  forwardPreviewVisible.value = true
}

const historyVisible = ref(false)
const historyKeyword = ref('')
const historyGroups = computed(() => {
  const needle = historyKeyword.value.trim().toLowerCase()
  const groups = new Map<string, MessageView[]>()
  for (const message of store.messages) {
    if (
      needle &&
      !message.contentText.toLowerCase().includes(needle) &&
      !message.senderId.toLowerCase().includes(needle)
    ) {
      continue
    }
    const day = new Date(message.sendAt).toLocaleDateString('zh-CN')
    const list = groups.get(day) ?? []
    list.push(message)
    groups.set(day, list)
  }
  return Array.from(groups, ([day, messages]) => ({ day, messages }))
})

function openHistory() {
  historyKeyword.value = ''
  historyVisible.value = true
}

function jumpToMessage(message: MessageView) {
  store.setMessageSearch(message.contentText)
  historyVisible.value = false
}

const title = computed(() => store.activeConversation?.title ?? '请选择会话')
const kindLabel = computed(() =>
  store.activeConversation?.kind === 'group' ? '教研组 · 工作通知' : '家校通知 · 单线私聊',
)
const isGroup = computed(() => store.activeConversation?.kind === 'group')
const memberCount = computed(
  () => store.groupMembersByConv[store.activeConvId]?.length ?? 0,
)
const inviteVisible = ref(false)

watch(
  () => store.activeConvId,
  (id) => {
    if (id && isGroup.value) void store.loadGroupMembers(id)
  },
  { immediate: true },
)

function submit() {
  if (!draft.value.trim()) return
  void store.send(draft.value)
  draft.value = ''
}

function insertAtCursor(text: string) {
  const input = composerInput.value
  const start = input?.selectionStart ?? draft.value.length
  const end = input?.selectionEnd ?? draft.value.length
  draft.value = `${draft.value.slice(0, start)}${text}${draft.value.slice(end)}`
  nextTick(() => {
    input?.focus()
    const cursor = start + text.length
    input?.setSelectionRange(cursor, cursor)
  })
}

function insertEmoji(emoji: string) {
  insertAtCursor(emoji)
}

function insertMention(name: string) {
  insertAtCursor(`@${name} `)
}

function onAttachmentChange(event: Event, msgType: 2 | 3) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  if (file) void store.sendAttachment(msgType, file)
  input.value = ''
}

async function startRecording() {
  voiceError.value = ''
  if (!navigator.mediaDevices?.getUserMedia || typeof MediaRecorder === 'undefined') {
    voiceError.value = '当前环境不支持录音'
    return
  }
  try {
    recordStream = await navigator.mediaDevices.getUserMedia({ audio: true })
    recordChunks = []
    mediaRecorder = new MediaRecorder(recordStream)
    mediaRecorder.ondataavailable = (event) => {
      if (event.data.size > 0) recordChunks.push(event.data)
    }
    mediaRecorder.onstop = () => {
      const blob = new Blob(recordChunks, { type: mediaRecorder?.mimeType || 'audio/webm' })
      const durationMs = Math.max(1, recordSeconds.value) * 1000
      void blob.arrayBuffer().then((buffer) => store.sendVoice(new Uint8Array(buffer), durationMs, blob.type))
      recordStream?.getTracks().forEach((track) => track.stop())
      recordStream = null
      mediaRecorder = null
      recordChunks = []
    }
    mediaRecorder.start()
    recording.value = true
    recordSeconds.value = 0
    recordTimer = window.setInterval(() => {
      recordSeconds.value += 1
    }, 1000)
  } catch {
    voiceError.value = '无法访问麦克风，请检查权限'
    recording.value = false
  }
}

function stopRecording() {
  if (mediaRecorder && mediaRecorder.state !== 'inactive') mediaRecorder.stop()
  if (recordTimer !== null) {
    window.clearInterval(recordTimer)
    recordTimer = null
  }
  recording.value = false
}

onUnmounted(() => {
  if (recordTimer !== null) window.clearInterval(recordTimer)
  recordStream?.getTracks().forEach((track) => track.stop())
})

function onKeydown(event: KeyboardEvent) {
  if (event.key === 'Enter' && !event.shiftKey) {
    event.preventDefault()
    submit()
  }
}
</script>

<template>
  <section class="chat-pane">
    <header class="chat-header">
      <div class="chat-avatar">{{ title.slice(0, 1) }}</div>
      <div class="chat-heading">
        <div class="chat-title">{{ title }}</div>
        <div class="chat-subtitle">
          {{ kindLabel }} · {{ isGroup && memberCount ? `${memberCount} 人 · ` : ''
          }}{{ store.demoMode ? '离线演示' : store.connected ? 'WSS 已连接' : '连接中断 · 自动重连' }}
        </div>
        <div class="search-row">
          <input
            v-model="store.messageSearch"
            class="search-input"
            type="search"
            placeholder="搜索消息内容或发送者"
          />
          <span v-if="keyword" class="search-count">{{ visibleMessages.length }} 条匹配</span>
        </div>
      </div>
      <div class="chat-actions">
        <NButton v-if="isGroup" size="small" secondary @click="inviteVisible = true">
          邀请成员
        </NButton>
        <NButton
          v-if="isGroup"
          size="small"
          secondary
          @click="store.leaveGroup(store.activeConvId)"
        >
          退群
        </NButton>
        <NButton
          size="small"
          secondary
          :type="selectionMode ? 'primary' : 'default'"
          @click="selectionMode ? cancelSelection() : (selectionMode = true)"
        >
          {{ selectionMode ? '取消多选' : '多选' }}
        </NButton>
        <NButton size="small" secondary @click="openHistory">聊天记录</NButton>
        <NButton size="small" secondary :disabled="store.busy" @click="store.sync()">
          拉取增量
        </NButton>
        <NButton
          v-if="store.demoMode"
          size="small"
          secondary
          type="primary"
          :disabled="store.busy"
          @click="store.demoReply('收到，我会按时提交。')"
        >
          模拟家长回复
        </NButton>
        <span v-else class="mode-chip" :class="{ offline: !store.connected }">
          {{ store.connected ? 'WSS 已连接' : '连接中' }}
        </span>
      </div>
    </header>

    <div v-if="store.error" class="error-banner">{{ store.error }}</div>

    <div class="message-area">
      <div v-if="visibleMessages.length === 0" class="empty-hint chat-empty">
        {{ keyword ? '没有匹配的消息' : '暂无消息。发送一条通知，或点击「模拟家长回复」验证回执闭环。' }}
      </div>
      <NVirtualList v-else :items="visibleMessages" :item-size="86" style="height: 100%">
        <template #default="{ item }">
          <MessageBubble
            :message="item"
            :highlight="keyword"
            :selectable="selectionMode"
            :selected="selectedIds.includes(item.msgId)"
            :recalled="store.recalledIdsByConv[store.activeConvId]?.has(item.msgId)"
            @toggle="toggleSelected"
            @forward="startForward"
            @preview-forward="previewForward"
          />
        </template>
      </NVirtualList>
    </div>

    <div v-if="store.replyingTo" class="reply-bar">
      <span class="reply-label">回复 {{ store.replyingTo.senderId }}</span>
      <span class="reply-preview">{{ store.replyingTo.contentText }}</span>
      <NButton size="tiny" quaternary @click="store.setReply(null)">取消</NButton>
    </div>

    <div v-if="selectionMode" class="selection-bar">
      <span>已选 {{ selectedIds.length }} 条</span>
      <NPopover v-model:show="forwardPickerVisible" trigger="click" placement="top-end">
        <template #trigger>
          <NButton size="tiny" type="primary" :disabled="selectedIds.length === 0">
            合并转发
          </NButton>
        </template>
        <div class="forward-picker">
          <div class="mention-title">转发到会话</div>
          <button
            v-for="conv in store.conversations.filter((c) => c.convId !== store.activeConvId)"
            :key="conv.convId"
            type="button"
            class="mention-item"
            @click="confirmForward(conv.convId)"
          >
            {{ conv.title }}
          </button>
        </div>
      </NPopover>
      <NButton size="tiny" quaternary @click="cancelSelection">取消</NButton>
    </div>

    <footer class="composer">
      <div class="composer-tools">
        <NButton
          size="tiny"
          quaternary
          class="composer-tool"
          :type="recording ? 'error' : 'default'"
          :disabled="store.busy && !recording"
          @click="recording ? stopRecording() : startRecording()"
        >
          {{ recording ? `■ ${recordSeconds}s` : '🎙' }}
        </NButton>
        <span v-if="voiceError" class="voice-error">{{ voiceError }}</span>
        <label class="composer-file" title="发送图片">
          🖼️
          <input type="file" accept="image/*" hidden @change="onAttachmentChange($event, 2)" />
        </label>
        <label class="composer-file" title="发送文件">
          📎
          <input type="file" hidden @change="onAttachmentChange($event, 3)" />
        </label>
        <NPopover trigger="click" placement="top-end" :show-arrow="false">
          <template #trigger>
            <NButton size="tiny" quaternary class="composer-tool" aria-label="提及成员">@</NButton>
          </template>
          <div class="mention-panel">
            <div class="mention-title">选择成员</div>
            <button
              v-for="name in store.mentionCandidates"
              :key="name"
              type="button"
              class="mention-item"
              @click="insertMention(name)"
            >
              @{{ name }}
            </button>
          </div>
        </NPopover>
        <NPopover trigger="click" placement="top-end" :show-arrow="false">
          <template #trigger>
            <NButton size="tiny" quaternary class="composer-tool" aria-label="插入表情">☺</NButton>
          </template>
          <EmojiPanel @select="insertEmoji" />
        </NPopover>
      </div>
      <div class="composer-editor">
        <textarea
          ref="composerInput"
          v-model="draft"
          class="composer-input"
          rows="2"
          placeholder="输入消息，Enter 发送，Shift+Enter 换行"
          @keydown="onKeydown"
        />
        <NButton class="send-btn" type="primary" :disabled="!draft.trim() || store.busy" @click="submit">
          发送
        </NButton>
      </div>
    </footer>

    <NModal
      v-model:show="historyVisible"
      preset="card"
      title="聊天记录"
      class="history-modal"
      :style="{ width: '720px', maxWidth: '90vw' }"
    >
      <input
        v-model="historyKeyword"
        class="search-input"
        type="search"
        placeholder="在记录中搜索"
      />
      <div class="history-groups">
        <div v-if="historyGroups.length === 0" class="empty-hint">没有匹配的聊天记录</div>
        <section v-for="group in historyGroups" :key="group.day" class="history-group">
          <div class="history-day">{{ group.day }}</div>
          <button
            v-for="message in group.messages"
            :key="message.msgId"
            type="button"
            class="history-item"
            @click="jumpToMessage(message)"
          >
            <span class="history-sender">{{ message.senderId }}</span>
            <span class="history-time">
              {{ new Date(message.sendAt).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' }) }}
            </span>
            <span class="history-content">{{ message.contentText }}</span>
          </button>
        </section>
      </div>
    </NModal>

    <NModal
      v-model:show="forwardPreviewVisible"
      preset="card"
      title="转发内容预览"
      class="history-modal"
      :style="{ width: '640px', maxWidth: '90vw' }"
    >
      <template v-if="forwardPreview">
        <div class="forward-preview-title">{{ forwardPreview.title }}</div>
        <div class="history-groups">
          <div
            v-for="(item, index) in forwardPreview.items"
            :key="index"
            class="forward-preview-item"
          >
            <span class="history-sender">{{ item.senderId }}</span>
            <span class="history-content">{{ item.contentText }}</span>
          </div>
        </div>
      </template>
    </NModal>

    <GroupDialog
      v-if="inviteVisible"
      mode="invite"
      :conv-id="store.activeConvId"
      @close="inviteVisible = false"
    />
  </section>
</template>

<style scoped>
.chat-avatar {
  flex: none;
  display: grid;
  place-items: center;
  width: 42px;
  height: 42px;
  border-radius: 14px;
  background: linear-gradient(135deg, #6aa1ff, #3f6cf0);
  color: #fff;
  font-size: 15px;
  font-weight: 700;
  box-shadow: 0 6px 16px rgba(63, 108, 240, 0.25);
}

.chat-heading {
  min-width: 0;
}

.search-row {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 6px;
}

.search-input {
  width: 230px;
  max-width: 100%;
  padding: 5px 12px;
  border: 1px solid transparent;
  border-radius: 999px;
  background: var(--panel-soft);
  color: var(--text);
  font-size: 11px;
  outline: none;
}

.search-input:focus {
  border-color: var(--accent);
  background: var(--panel);
}

.search-count {
  color: var(--muted);
  font-size: 11px;
}

.reply-bar,
.selection-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  margin: 0 24px 8px;
  padding: 8px 12px;
  border-radius: 10px;
  background: var(--accent-soft);
  color: var(--muted);
  font-size: 12px;
}

.composer-tool {
  min-width: 32px;
  color: var(--muted);
  font-size: 16px;
}

.composer-file {
  display: grid;
  place-items: center;
  width: 32px;
  height: 30px;
  border-radius: 9px;
  color: var(--muted);
  font-size: 15px;
  cursor: pointer;
  transition: 180ms cubic-bezier(0.4, 0, 0.2, 1);
}

.composer-file:hover {
  background: var(--panel-soft);
  color: var(--accent);
}

.send-btn {
  flex: none;
  min-width: 84px;
  height: 36px;
  border-radius: 11px;
  box-shadow: 0 6px 16px rgba(79, 124, 255, 0.25);
}

.mention-panel {
  width: 180px;
  max-height: 240px;
  overflow-y: auto;
  padding: 6px;
}

.mention-title {
  padding: 4px 6px;
  color: var(--muted);
  font-size: 11px;
}

.mention-item {
  display: block;
  width: 100%;
  padding: 6px 8px;
  border: 0;
  border-radius: 7px;
  background: transparent;
  color: var(--text);
  text-align: left;
  cursor: pointer;
}

.mention-item:hover {
  background: var(--accent-soft);
  color: var(--accent);
}

.history-modal {
  padding: 16px;
}

.history-groups {
  max-height: 60vh;
  margin-top: 12px;
  overflow-y: auto;
}

.history-group {
  margin-bottom: 14px;
}

.history-day {
  padding: 6px 0;
  color: var(--muted);
  font-size: 11px;
  border-bottom: 1px solid var(--border);
}

.history-item {
  display: grid;
  grid-template-columns: 96px 52px 1fr;
  gap: 8px;
  width: 100%;
  padding: 8px 4px;
  border: 0;
  border-bottom: 1px solid var(--border);
  background: transparent;
  color: var(--text);
  text-align: left;
  cursor: pointer;
}

.history-item:hover {
  background: var(--panel-soft);
}

.history-sender {
  color: var(--accent);
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.history-time {
  color: var(--muted);
  font-size: 11px;
}

.history-content {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.forward-picker {
  width: 200px;
  max-height: 240px;
  overflow-y: auto;
  padding: 6px;
}

.voice-error {
  color: var(--danger);
  font-size: 11px;
}

.forward-preview-title {
  margin-bottom: 10px;
  color: var(--accent);
  font-weight: 600;
}

.forward-preview-item {
  display: grid;
  grid-template-columns: 100px 1fr;
  gap: 8px;
  padding: 8px 0;
  border-bottom: 1px solid var(--border);
}

.reply-label {
  flex: none;
  color: var(--accent);
  font-weight: 600;
}

.reply-preview {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--muted);
}

.mode-chip.offline {
  color: var(--danger);
  background: rgba(255, 107, 107, 0.12);
}
</style>

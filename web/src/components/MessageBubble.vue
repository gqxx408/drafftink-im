<!--
  来源：HuLaSpark/HuLa (Apache-2.0)，参考 src/components/rightBox/renderMessage/index.vue
        与 src/styles/scss/render-message.scss 的气泡圆角、左右布局与状态区组织；
        回复引用展示参考 src/utils/MessageReply.ts 的“按消息类型生成引用摘要”思路；
        右键菜单参考 src/components/common/ContextMenu.vue 与 src/hooks/useContextMenu.ts；
        图片/文件展示参考 src/components/rightBox/renderMessage/Image.vue 与 File.vue；
        语音播放参考 Voice.vue，撤回占位参考 special/RecallMessage.vue。
  修改：2026-12-03 按校本 IM 极简模型重写；2026-12-04 增加右键菜单；2026-12-05 增加附件展示；
        2026-12-06 增加多选、转发卡片、语音播放与撤回占位。
        去掉长按/翻译/A-I 徽章；保留气泡、状态点、回执徽标与操作入口。
  许可：本文件作为组合作品的一部分遵循 AGPLv3；原 Apache-2.0 声明见 THIRD_PARTY_NOTICES.md。
-->
<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { NButton, NDropdown, type DropdownOption } from 'naive-ui'
import * as api from '../api'
import { useImStore } from '../stores/im'
import MessageText from './MessageText.vue'
import type { MessageView, ReceiptKind } from '../types'

const props = defineProps<{
  message: MessageView
  highlight?: string
  selectable?: boolean
  selected?: boolean
  recalled?: boolean
}>()
const emit = defineEmits<{
  toggle: [msgId: string]
  forward: [message: MessageView]
  previewForward: [forward: NonNullable<MessageView['forward']>]
}>()
const store = useImStore()

const mine = computed(() => props.message.senderId === store.me)
const quoted = computed(() =>
  props.message.replyTo ? store.findMessage(props.message.replyTo) : null,
)

const resolvedObjectUrl = ref<string | null>(null)
let objectUrl: string | null = null

async function loadObjectAttachment() {
  const attachment = props.message.attachment
  if (!attachment?.objectKey || attachment.dataUrl) return
  try {
    const bytes = await api.getAttachment(props.message.convId, props.message.msgId)
    if (objectUrl) URL.revokeObjectURL(objectUrl)
    const blob = new Blob([bytes], { type: attachment.mime || 'application/octet-stream' })
    objectUrl = URL.createObjectURL(blob)
    resolvedObjectUrl.value = objectUrl
  } catch {
    resolvedObjectUrl.value = null
  }
}

watch(
  () => props.message.attachment?.objectKey,
  () => void loadObjectAttachment(),
  { immediate: true },
)
const resolvedVoiceUrl = ref<string | null>(null)
let voiceObjectUrl: string | null = null

async function loadVoice() {
  if (!props.message.voice?.objectKey) return
  try {
    const bytes = await api.getVoice(props.message.convId, props.message.msgId)
    if (voiceObjectUrl) URL.revokeObjectURL(voiceObjectUrl)
    const blob = new Blob([bytes], { type: props.message.voice.mime || 'audio/webm' })
    voiceObjectUrl = URL.createObjectURL(blob)
    resolvedVoiceUrl.value = voiceObjectUrl
  } catch {
    resolvedVoiceUrl.value = null
  }
}

watch(
  () => props.message.voice?.objectKey,
  () => void loadVoice(),
  { immediate: true },
)

onUnmounted(() => {
  if (objectUrl) URL.revokeObjectURL(objectUrl)
  if (voiceObjectUrl) URL.revokeObjectURL(voiceObjectUrl)
})

const attachmentUrl = computed(
  () => resolvedObjectUrl.value ?? props.message.attachment?.dataUrl ?? null,
)

function encodeParam(raw: string): string {
  let out = ''
  for (const byte of new TextEncoder().encode(raw)) {
    if (
      (byte >= 65 && byte <= 90) ||
      (byte >= 97 && byte <= 122) ||
      (byte >= 48 && byte <= 57) ||
      byte === 45 || byte === 95 || byte === 46 || byte === 126
    ) {
      out += String.fromCharCode(byte)
    } else {
      out += `%${byte.toString(16).toUpperCase().padStart(2, '0')}`
    }
  }
  return out
}

const fileCardLink = computed(() => {
  const card = props.message.fileCard
  if (!card) return ''
  return `drafftink://drive/open?file=${encodeParam(card.file.fileId)}&cap=${encodeParam(card.capabilityJti)}`
})

async function copyFileCardLink(): Promise<void> {
  if (fileCardLink.value) await navigator.clipboard?.writeText(fileCardLink.value)
}

const whiteboardCardLink = computed(() => {
  const card = props.message.whiteboardCard
  if (!card) return ''
  return `drafftink://notes/open?file=${encodeParam(card.file.fileId)}&cap=${encodeParam(card.capabilityJti)}&hash=${encodeParam(card.docHash)}`
})

async function copyWhiteboardCardLink(): Promise<void> {
  if (whiteboardCardLink.value) await navigator.clipboard?.writeText(whiteboardCardLink.value)
}

const time = computed(() =>
  new Date(props.message.sendAt).toLocaleTimeString('zh-CN', {
    hour: '2-digit',
    minute: '2-digit',
  }),
)

const statusText = computed(() => {
  switch (props.message.status) {
    case 'sending':
      return '发送中'
    case 'failed':
      return '发送失败'
    default:
      return '已发送'
  }
})

const statusIcon = computed(() => {
  switch (props.message.status) {
    case 'sending':
      return '◌'
    case 'failed':
      return '!'
    default:
      return '✓'
  }
})

const canConfirm = computed(() => !mine.value && props.message.seq > 0)
const canRecall = computed(
  () => mine.value && !props.recalled && props.message.msgType !== 7 && props.message.seq > 0,
)
const menuVisible = ref(false)

const menuOptions = computed<DropdownOption[]>(() => [
  { label: '复制消息', key: 'copy' },
  { label: '回复消息', key: 'reply' },
  { label: '转发消息', key: 'forward' },
  ...(canConfirm.value ? [{ label: '确认收到', key: 'confirm' }] : []),
  ...(canRecall.value ? [{ label: '撤回消息', key: 'recall' }] : []),
  { label: `筛选 ${props.message.senderId}`, key: 'filter_sender' },
])

function handleMenuSelect(key: string | number): void {
  menuVisible.value = false
  if (key === 'copy') copyMessage()
  if (key === 'reply') store.setReply(props.message)
  if (key === 'forward') emit('forward', props.message)
  if (key === 'confirm') void store.confirm(props.message.msgId)
  if (key === 'recall') void store.recall(props.message.msgId)
  if (key === 'filter_sender') store.setMessageSearch(props.message.senderId)
}

function copyMessage(): void {
  void navigator.clipboard?.writeText(props.message.contentText)
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
}

function formatDuration(ms: number): string {
  const seconds = Math.round(ms / 1000)
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

function receiptCount(kind: ReceiptKind): number {
  return props.message.receipts.filter((receipt) => receipt.kind === kind).length
}
</script>

<template>
  <div v-if="recalled || message.msgType === 7" class="recalled-row">
    {{ mine ? '你撤回了一条消息' : '对方撤回了一条消息' }}
  </div>
  <div v-else class="hula-msg-row" :class="{ mine, selected }">
    <button
      v-if="selectable"
      type="button"
      class="select-check"
      :class="{ active: selected }"
      @click="emit('toggle', message.msgId)"
    >
      {{ selected ? '✓' : '' }}
    </button>
    <div class="hula-msg-avatar">{{ mine ? '师' : '家' }}</div>
    <div class="hula-msg-body">
      <div class="hula-msg-head">
        <span class="hula-msg-sender">{{ mine ? '我' : message.senderId }}</span>
        <span class="hula-msg-time">{{ time }}</span>
        <span class="hula-msg-seq">#{{ message.seq || 'pending' }}</span>
      </div>
      <div v-if="quoted" class="hula-quote">
        <span class="quote-sender">{{ quoted.senderId === store.me ? '我' : quoted.senderId }}</span>
        <span class="quote-text">{{ quoted.contentText }}</span>
      </div>
      <NDropdown
        v-model:show="menuVisible"
        trigger="manual"
        placement="bottom-start"
        :options="menuOptions"
        @select="handleMenuSelect"
      >
        <div
          class="hula-bubble"
          :class="{
            'attachment-bubble': message.attachment || message.forward || message.voice || message.fileCard || message.whiteboardCard,
            undecryptable: message.undecryptable,
          }"
          @contextmenu.prevent="menuVisible = true"
        >
          <button
            v-if="message.whiteboardCard"
            type="button"
            class="forward-card file-card"
            :title="whiteboardCardLink"
            @click="copyWhiteboardCardLink"
          >
            <span class="forward-title">🖊️ {{ message.whiteboardCard.title }}</span>
            <span class="forward-count">
              {{ formatSize(message.whiteboardCard.file.sizeBytes) }} · {{ message.whiteboardCard.docHash.slice(0, 12) }}
            </span>
            <span class="forward-preview">点击复制白板快照深链</span>
          </button>
          <button
            v-else-if="message.fileCard"
            type="button"
            class="forward-card file-card"
            :title="fileCardLink"
            @click="copyFileCardLink"
          >
            <span class="forward-title">📄 {{ message.fileCard.title }}</span>
            <span class="forward-count">
              {{ formatSize(message.fileCard.file.sizeBytes) }} · {{ message.fileCard.file.mime }}
            </span>
            <span class="forward-preview">点击复制网盘深链</span>
          </button>
          <button
            v-else-if="message.forward"
            type="button"
            class="forward-card"
            @click="emit('previewForward', message.forward)"
          >
            <span class="forward-title">📤 {{ message.forward.title }}</span>
            <span class="forward-count">{{ message.forward.items.length }} 条消息</span>
            <span class="forward-preview">{{ message.forward.items[0]?.contentText }}</span>
          </button>
          <template v-else-if="message.voice">
            <audio
              v-if="resolvedVoiceUrl"
              class="voice-player"
              controls
              :src="resolvedVoiceUrl"
            />
            <span v-else class="attachment-fallback">语音加载中或已失效</span>
            <span class="voice-duration">{{ formatDuration(message.voice.durationMs) }}</span>
          </template>
          <template v-else-if="message.attachment && message.msgType === 2">
            <img
              v-if="attachmentUrl"
              class="attachment-image"
              :src="attachmentUrl"
              :alt="message.attachment.name"
            />
            <span v-else class="attachment-fallback">图片加载中或已失效</span>
          </template>
          <a
            v-else-if="message.attachment && message.msgType === 3 && attachmentUrl"
            class="attachment-file"
            :href="attachmentUrl"
            :download="message.attachment.name"
          >
            <span class="attachment-file-icon">📎</span>
            <span class="attachment-file-info">
              <span class="attachment-file-name">{{ message.attachment.name }}</span>
              <span class="attachment-file-meta">{{ formatSize(message.attachment.size) }}</span>
            </span>
            <span class="attachment-file-download">下载</span>
          </a>
          <span v-else-if="message.attachment" class="attachment-fallback">
            文件加载中或已失效
          </span>
          <MessageText
            v-else
            :text="message.contentText"
            :highlight="highlight"
            :mentions="store.mentionCandidates"
          />
        </div>
      </NDropdown>
      <div class="hula-msg-foot">
        <span class="hula-msg-status" :class="message.status">
          <span class="status-icon">{{ statusIcon }}</span>
          {{ statusText }}
        </span>
        <span v-if="receiptCount('delivered')" class="hula-receipt delivered">
          送达 {{ receiptCount('delivered') }}
        </span>
        <span v-if="receiptCount('read')" class="hula-receipt read">
          已读 {{ receiptCount('read') }}
        </span>
        <span v-if="receiptCount('confirmed')" class="hula-receipt confirmed">
          已确认 {{ receiptCount('confirmed') }}
        </span>
        <NButton size="tiny" quaternary class="action-btn" @click="copyMessage">复制</NButton>
        <NButton
          size="tiny"
          quaternary
          class="action-btn"
          @click="store.setReply(message)"
        >
          回复
        </NButton>
        <NButton size="tiny" quaternary class="action-btn" @click="emit('forward', message)">
          转发
        </NButton>
        <NButton
          v-if="canConfirm"
          size="tiny"
          quaternary
          type="primary"
          class="action-btn"
          @click="store.confirm(message.msgId)"
        >
          确认收到
        </NButton>
      </div>
    </div>
  </div>
</template>

<style scoped>
.hula-msg-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 8px 0;
}

.hula-msg-row.mine {
  flex-direction: row-reverse;
}

.hula-msg-avatar {
  flex: none;
  display: grid;
  place-items: center;
  width: 34px;
  height: 34px;
  border-radius: 50%;
  border: 1px solid var(--border);
  background: var(--panel-soft);
  color: var(--accent);
  font-weight: 700;
}

.hula-msg-row.mine .hula-msg-avatar {
  background: var(--accent);
  color: #fff;
  border-color: transparent;
}

.hula-msg-body {
  max-width: min(70%, 680px);
  min-width: 0;
}

.hula-msg-row.mine .hula-msg-body {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
}

.hula-msg-head {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 4px;
  color: var(--muted);
  font-size: 11px;
}

.hula-msg-sender {
  color: var(--text);
  font-weight: 600;
}

.hula-bubble {
  display: inline-block;
  max-width: 100%;
  padding: 8px 12px;
  border-radius: 2px 18px 18px 18px;
  background: var(--panel-soft);
  border: 1px solid var(--border);
  box-shadow: 0 2px 8px var(--shadow-bubble);
  line-height: 1.7;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.hula-msg-row.mine .hula-bubble {
  border-radius: 18px 2px 18px 18px;
  background: var(--accent);
  color: #fff;
  border-color: transparent;
}

.attachment-bubble {
  padding: 4px;
}

.attachment-fallback {
  color: var(--muted);
  font-size: 11px;
}

.attachment-image {
  display: block;
  max-width: 320px;
  max-height: 260px;
  border-radius: 14px;
  object-fit: contain;
}

.attachment-file {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 220px;
  max-width: 320px;
  padding: 8px 10px;
  border-radius: 14px;
  color: inherit;
  text-decoration: none;
}

.attachment-file-icon {
  font-size: 22px;
}

.attachment-file-info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}

.attachment-file-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
}

.attachment-file-meta {
  color: var(--muted);
  font-size: 11px;
}

.hula-msg-row.mine .attachment-file-meta {
  color: rgba(255, 255, 255, 0.8);
}

.attachment-file-download {
  flex: none;
  font-size: 11px;
  text-decoration: underline;
}

.hula-msg-foot {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 5px;
  font-size: 11px;
  color: var(--muted);
}

.hula-msg-status {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}

.hula-msg-status.sending {
  color: var(--warning);
}

.hula-msg-status.failed {
  color: #f87171;
}

.hula-msg-status.sent {
  color: var(--muted);
}

.status-icon {
  font-size: 12px;
  font-weight: 700;
}

.hula-receipt {
  padding: 1px 6px;
  border-radius: 6px;
  border: 1px solid var(--border);
}

.hula-receipt.delivered {
  color: var(--muted);
}

.hula-receipt.read {
  color: var(--warning);
}

.hula-receipt.confirmed {
  color: var(--success);
}

.hula-quote {
  display: flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  margin-bottom: 4px;
  padding: 4px 8px;
  border-left: 2px solid var(--accent);
  border-radius: 4px;
  background: rgba(76, 141, 255, 0.1);
  font-size: 11px;
  color: var(--muted);
}

.quote-sender {
  flex: none;
  color: var(--accent);
  font-weight: 600;
}

.quote-text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.action-btn {
  height: 22px;
  padding: 0 6px;
}

.recalled-row {
  width: 100%;
  padding: 8px 0;
  text-align: center;
  color: var(--muted);
  font-size: 11px;
}

.select-check {
  flex: none;
  width: 18px;
  height: 18px;
  margin-top: 22px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--panel);
  color: #fff;
  font-size: 11px;
  line-height: 1;
  cursor: pointer;
}

.select-check.active {
  border-color: var(--accent);
  background: var(--accent);
}

.forward-card {
  display: flex;
  flex-direction: column;
  gap: 4px;
  width: 260px;
  padding: 8px 10px;
  border: 0;
  border-radius: 14px;
  background: transparent;
  color: inherit;
  text-align: left;
  cursor: pointer;
}

.forward-title {
  font-weight: 600;
}

.file-card {
  width: 280px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background: var(--panel-soft);
}

.forward-count {
  color: var(--muted);
  font-size: 11px;
}

.forward-preview {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
}

.voice-player {
  width: 240px;
  max-width: 100%;
  height: 34px;
}

.voice-duration {
  display: block;
  margin-top: 2px;
  color: var(--muted);
  font-size: 11px;
}

/* HuLa-like visual pass */
.hula-msg-row {
  gap: 12px;
  padding: 10px 0;
}

.hula-msg-avatar {
  width: 38px;
  height: 38px;
  border: 0;
  border-radius: 13px;
  background: linear-gradient(135deg, #a98bff, #6d5cf0);
  color: #fff;
  font-size: 14px;
  box-shadow: 0 5px 14px rgba(109, 92, 240, 0.18);
}

.hula-msg-row.mine .hula-msg-avatar {
  background: linear-gradient(135deg, #6aa1ff, #3f6cf0);
  box-shadow: 0 5px 14px rgba(63, 108, 240, 0.22);
}

.hula-msg-body {
  max-width: min(72%, 720px);
}

.hula-msg-head {
  gap: 8px;
  margin-bottom: 6px;
  font-size: 11px;
}

.hula-bubble {
  padding: 10px 14px;
  border-radius: 4px 16px 16px 16px;
  background: var(--bubble-in);
  border: 1px solid var(--border);
  box-shadow: var(--shadow-bubble);
  line-height: 1.65;
}

.hula-bubble.undecryptable {
  color: var(--muted);
  font-style: italic;
  background: var(--panel-soft);
}

.hula-msg-row.mine .hula-bubble {
  border-radius: 16px 4px 16px 16px;
  background: var(--bubble-out);
  color: var(--bubble-out-text);
  border-color: transparent;
  box-shadow: 0 8px 20px rgba(63, 108, 240, 0.18);
}

.attachment-bubble {
  padding: 6px;
}

.hula-msg-foot {
  gap: 8px;
  margin-top: 6px;
}

.hula-receipt {
  padding: 1px 8px;
  border: 0;
  border-radius: 999px;
  background: var(--panel-soft);
}

.hula-quote {
  gap: 8px;
  margin-bottom: 6px;
  padding: 6px 10px;
  border-left: 3px solid var(--accent);
  border-radius: 8px;
  background: var(--accent-soft);
}

.action-btn {
  height: 24px;
  padding: 0 4px;
  font-size: 11px;
}

.hula-msg-row.mine .action-btn {
  color: rgba(255, 255, 255, 0.82);
}

.recalled-row {
  width: fit-content;
  margin: 6px auto;
  padding: 5px 14px;
  border-radius: 999px;
  background: var(--panel-soft);
  color: var(--muted);
}

.select-check {
  border-radius: 6px;
}
</style>

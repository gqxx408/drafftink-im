<script setup lang="ts">
import { computed } from 'vue'
import { NButton } from 'naive-ui'
import { useImStore } from '../stores/im'
import type { MessageView, ReceiptKind } from '../types'

const props = defineProps<{ message: MessageView }>()
const store = useImStore()

const mine = computed(() => props.message.senderId === store.me)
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
const canConfirm = computed(() => !mine.value && props.message.seq > 0)

function receiptCount(kind: ReceiptKind): number {
  return props.message.receipts.filter((receipt) => receipt.kind === kind).length
}
</script>

<template>
  <div class="message-row" :class="{ mine }">
    <div class="message-avatar">{{ mine ? '师' : '家' }}</div>
    <div class="message-body">
      <div class="message-head">
        <span class="message-sender">{{ mine ? '我' : message.senderId }}</span>
        <span class="message-time">{{ time }}</span>
        <span class="message-seq">#{{ message.seq || 'pending' }}</span>
      </div>
      <div class="bubble">{{ message.contentText }}</div>
      <div class="message-foot">
        <span class="status-text">{{ statusText }}</span>
        <span v-if="receiptCount('delivered')" class="receipt receipt-delivered">
          送达 {{ receiptCount('delivered') }}
        </span>
        <span v-if="receiptCount('read')" class="receipt receipt-read">
          已读 {{ receiptCount('read') }}
        </span>
        <span v-if="receiptCount('confirmed')" class="receipt receipt-confirmed">
          已确认 {{ receiptCount('confirmed') }}
        </span>
        <NButton
          v-if="canConfirm"
          size="tiny"
          quaternary
          type="primary"
          @click="store.confirm(message.msgId)"
        >
          确认收到
        </NButton>
      </div>
    </div>
  </div>
</template>

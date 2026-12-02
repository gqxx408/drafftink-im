<script setup lang="ts">
import { useImStore } from '../stores/im'
import type { Conversation } from '../types'

const store = useImStore()

function preview(conv: Conversation): string {
  const list = store.messagesByConv[conv.convId] ?? []
  const last = list[list.length - 1]
  if (!last) return '暂无消息'
  return `${last.senderId === store.me ? '我：' : ''}${last.contentText}`
}
</script>

<template>
  <section class="conversation-section">
    <div class="section-title">
      <span>会话</span>
      <span class="section-count">{{ store.conversations.length }}</span>
    </div>

    <div v-if="store.loading" class="empty-hint">正在加载本地会话…</div>

    <div v-else class="conversation-list">
      <button
        v-for="conv in store.conversations"
        :key="conv.convId"
        type="button"
        class="conversation-item"
        :class="{ active: conv.convId === store.activeConvId }"
        @click="store.selectConversation(conv.convId)"
      >
        <div class="conversation-head">
          <span class="conversation-title">{{ conv.title }}</span>
          <span v-if="conv.unread > 0" class="unread-badge">{{ conv.unread }}</span>
        </div>
        <div class="conversation-meta">
          <span class="conv-kind">{{ conv.kind === 'group' ? '教研群' : '家校通知' }}</span>
          <span class="conv-preview">{{ preview(conv) }}</span>
        </div>
      </button>
    </div>
  </section>
</template>

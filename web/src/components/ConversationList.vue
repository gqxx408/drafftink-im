<!--
  来源：HuLaSpark/HuLa (Apache-2.0)，参考 src/views/homeWindow/message/index.vue
        与 src/styles/scss/message.scss 的会话条目结构、选中态与 hover 过渡；
        会话筛选参考 src/views/homeWindow/SearchDetails.vue 的搜索交互。
  修改：2026-12-03 按校本 IM 极简模型重写；2026-12-04 增加会话列表搜索。
        去掉右键菜单、头像图片、置顶/免打扰/机器人徽章；数据源仍为本地 Pinia store。
  许可：本文件作为组合作品的一部分遵循 AGPLv3；原 Apache-2.0 声明见 THIRD_PARTY_NOTICES.md。
-->
<script setup lang="ts">
import { computed, ref } from 'vue'
import { useImStore } from '../stores/im'
import type { Conversation } from '../types'
import GroupDialog from './GroupDialog.vue'

const store = useImStore()
const search = ref('')
const createVisible = ref(false)

const keyword = computed(() => search.value.trim())
const visibleConversations = computed(() => {
  if (!keyword.value) return store.conversations
  const needle = keyword.value.toLowerCase()
  return store.conversations.filter(
    (conv) =>
      conv.title.toLowerCase().includes(needle) ||
      conv.convId.toLowerCase().includes(needle) ||
      preview(conv).toLowerCase().includes(needle),
  )
})

function preview(conv: Conversation): string {
  const list = store.messagesByConv[conv.convId] ?? []
  const last = list[list.length - 1]
  if (!last) return '暂无消息'
  return `${last.senderId === store.me ? '我：' : ''}${last.contentText}`
}

function formatTime(timestamp: number): string {
  if (!timestamp) return ''
  const date = new Date(timestamp)
  const today = new Date()
  const sameDay =
    date.getFullYear() === today.getFullYear() &&
    date.getMonth() === today.getMonth() &&
    date.getDate() === today.getDate()
  return sameDay
    ? date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
    : date.toLocaleDateString('zh-CN', { month: '2-digit', day: '2-digit' })
}

function avatarText(conv: Conversation): string {
  return conv.title.trim().slice(0, 1) || (conv.kind === 'group' ? '群' : '友')
}
</script>

<template>
  <section class="conversation-section">
    <div class="section-title">
      <span>会话</span>
      <div class="section-right">
        <span class="section-count">
          {{ keyword ? `${visibleConversations.length}/${store.conversations.length}` : store.conversations.length }}
        </span>
        <button
          type="button"
          class="new-group-btn"
          title="新建群聊"
          @click="createVisible = true"
        >
          + 建群
        </button>
      </div>
    </div>

    <input
      v-model="search"
      class="conv-search"
      type="search"
      placeholder="搜索会话标题或消息"
    />

    <div v-if="store.loading" class="empty-hint">正在加载本地会话…</div>
    <div v-else-if="keyword && visibleConversations.length === 0" class="empty-hint">
      没有匹配的会话
    </div>

    <div v-else class="hula-conversation-list">
      <button
        v-for="conv in visibleConversations"
        :key="conv.convId"
        type="button"
        class="hula-conv-item"
        :class="{ active: conv.convId === store.activeConvId }"
        @click="store.selectConversation(conv.convId)"
      >
        <span class="hula-conv-avatar" :class="conv.kind">{{ avatarText(conv) }}</span>
        <span class="hula-conv-main">
          <span class="hula-conv-row">
            <span class="hula-conv-title">{{ conv.title }}</span>
            <span class="hula-conv-time">{{ formatTime(conv.lastMsgAt) }}</span>
          </span>
          <span class="hula-conv-row hula-conv-sub">
            <span class="hula-conv-kind">{{ conv.kind === 'group' ? '教研群' : '家校通知' }}</span>
            <span class="hula-conv-preview">{{ preview(conv) }}</span>
            <span v-if="conv.unread > 0" class="hula-unread">
              {{ conv.unread > 99 ? '99+' : conv.unread }}
            </span>
          </span>
        </span>
      </button>
    </div>

    <GroupDialog v-if="createVisible" mode="create" @close="createVisible = false" />
  </section>
</template>

<style scoped>
.section-right {
  display: flex;
  align-items: center;
  gap: 8px;
}

.new-group-btn {
  padding: 3px 9px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--panel);
  color: var(--accent);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  transition: 180ms cubic-bezier(0.4, 0, 0.2, 1);
}

.new-group-btn:hover {
  border-color: var(--accent);
  background: var(--accent-soft);
}
.conv-search {
  flex: none;
  margin: 0 14px 8px;
  padding: 8px 14px;
  border: 1px solid transparent;
  border-radius: 999px;
  background: var(--panel-soft);
  color: var(--text);
  font-size: 12px;
  outline: none;
  transition: 180ms cubic-bezier(0.4, 0, 0.2, 1);
}

.conv-search:focus {
  border-color: var(--accent);
  background: var(--panel);
  box-shadow: 0 0 0 3px var(--accent-soft);
}

.hula-conversation-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 2px 10px 14px;
}

.hula-conv-item {
  display: flex;
  align-items: center;
  gap: 11px;
  width: 100%;
  min-height: 70px;
  margin-bottom: 4px;
  padding: 9px 10px;
  border: 1px solid transparent;
  border-radius: 14px;
  background: transparent;
  color: inherit;
  text-align: left;
  cursor: pointer;
  transition: 180ms cubic-bezier(0.4, 0, 0.2, 1);
}

.hula-conv-item:not(.active):hover {
  background: var(--panel-soft);
  transform: translateX(2px);
}

.hula-conv-item.active {
  border-color: var(--border);
  background: var(--panel);
  box-shadow: var(--shadow-card);
}

.hula-conv-avatar {
  flex: none;
  display: grid;
  place-items: center;
  width: 42px;
  height: 42px;
  border-radius: 14px;
  color: #fff;
  font-size: 15px;
  font-weight: 700;
  box-shadow: 0 5px 14px rgba(79, 124, 255, 0.18);
}

.hula-conv-avatar.single {
  background: linear-gradient(135deg, #6aa1ff, #3f6cf0);
}

.hula-conv-avatar.group {
  background: linear-gradient(135deg, #a98bff, #6d5cf0);
}

.hula-conv-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.hula-conv-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}

.hula-conv-title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  font-weight: 650;
}

.hula-conv-time {
  flex: none;
  color: var(--muted);
  font-size: 10px;
}

.hula-conv-item.active .hula-conv-title {
  color: var(--accent);
}

.hula-conv-sub {
  color: var(--muted);
  font-size: 11px;
}

.hula-conv-kind {
  flex: none;
  padding: 1px 7px;
  border-radius: 6px;
  background: var(--accent-soft);
  color: var(--accent);
  font-size: 10px;
}

.hula-conv-preview {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.hula-unread {
  flex: none;
  min-width: 19px;
  padding: 1px 6px;
  border-radius: 10px;
  background: var(--danger);
  color: #fff;
  font-size: 10px;
  font-weight: 700;
  text-align: center;
  box-shadow: 0 4px 10px rgba(255, 107, 107, 0.25);
}
</style>

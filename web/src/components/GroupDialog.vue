<!--
  建群 / 邀请成员弹窗：群名 + 按组织架构/已知用户勾选成员 + 自定义 ID。
  候选优先展示服务端组织架构中的姓名与所属班级，并支持按姓名/ID 搜索。
-->
<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { NButton, NInput, NModal } from 'naive-ui'
import { useImStore } from '../stores/im'

const props = defineProps<{
  mode: 'create' | 'invite'
  convId?: string
}>()

const emit = defineEmits<{ close: [] }>()
const store = useImStore()

const title = ref('')
const selected = ref<string[]>([])
const customId = ref('')
const keyword = ref('')
const localError = ref('')

const isCreate = computed(() => props.mode === 'create')
const existingMembers = computed(() =>
  isCreate.value ? [] : (store.groupMembersByConv[props.convId ?? ''] ?? []),
)
const unitNames = computed(() => {
  const map: Record<string, string> = {}
  for (const unit of store.org.units) map[unit.unitId] = unit.name
  return map
})
const candidates = computed(() => {
  const byId = new Map<string, { id: string; label: string; unit: string }>()
  for (const id of [...store.users, ...store.mentionCandidates]) {
    byId.set(id, { id, label: id, unit: '' })
  }
  for (const member of store.org.members) {
    byId.set(member.userId, {
      id: member.userId,
      label: member.displayName || member.userId,
      unit: unitNames.value[member.unitId] ?? '',
    })
  }
  for (const id of existingMembers.value) byId.delete(id)
  byId.delete(store.me)
  const needle = keyword.value.trim().toLowerCase()
  return Array.from(byId.values())
    .filter((item) =>
      !needle
        ? true
        : item.id.toLowerCase().includes(needle) ||
          item.label.toLowerCase().includes(needle) ||
          item.unit.toLowerCase().includes(needle),
    )
    .sort((a, b) => a.label.localeCompare(b.label, 'zh-CN'))
})

onMounted(() => {
  void store.refreshUsers()
  void store.refreshOrg()
  if (!isCreate.value && props.convId) {
    void store.loadGroupMembers(props.convId)
  }
})

function toggle(id: string) {
  selected.value = selected.value.includes(id)
    ? selected.value.filter((item) => item !== id)
    : [...selected.value, id]
}

function addCustom() {
  const id = customId.value.trim()
  if (!id) return
  if (id === store.me || existingMembers.value.includes(id)) {
    localError.value = '该用户已在群内或就是本人'
    return
  }
  if (!selected.value.includes(id)) selected.value = [...selected.value, id]
  customId.value = ''
  localError.value = ''
  void store.refreshUsers()
}

async function submit() {
  localError.value = ''
  if (isCreate.value && !title.value.trim()) {
    localError.value = '请填写群名称'
    return
  }
  const ok = isCreate.value
    ? Boolean(await store.createGroup(title.value.trim(), selected.value))
    : await store.inviteMembers(props.convId ?? '', selected.value)
  if (ok) emit('close')
}
</script>

<template>
  <NModal :show="true" :mask-closable="true" @update:show="(v: boolean) => !v && emit('close')">
    <div class="group-dialog">
      <div class="group-dialog-head">
        <span>{{ isCreate ? '新建群聊' : '邀请群成员' }}</span>
        <button type="button" class="dialog-close" @click="emit('close')">×</button>
      </div>

      <div v-if="isCreate" class="dialog-field">
        <label>群名称</label>
        <NInput
          v-model:value="title"
          placeholder="例如：三年级教研组"
          maxlength="40"
          clearable
        />
      </div>

      <div class="dialog-field">
        <label>选择成员（已选 {{ selected.length }} 人）</label>
        <NInput
          v-model:value="keyword"
          class="candidate-search"
          placeholder="按姓名、用户 ID 或班级筛选"
          clearable
        />
        <div class="candidate-list">
          <button
            v-for="item in candidates"
            :key="item.id"
            type="button"
            class="candidate-chip"
            :class="{ selected: selected.includes(item.id) }"
            :title="`${item.label} · ${item.id}${item.unit ? ' · ' + item.unit : ''}`"
            @click="toggle(item.id)"
          >
            {{ item.label }}
            <span v-if="item.unit" class="candidate-unit">{{ item.unit }}</span>
          </button>
          <div v-if="candidates.length === 0" class="candidate-empty">
            没有匹配的成员，可在下方手动输入 ID
          </div>
        </div>
      </div>

      <div class="dialog-field">
        <label>添加指定用户 ID</label>
        <div class="custom-row">
          <NInput v-model:value="customId" placeholder="例如：student_9" @keyup.enter="addCustom" />
          <NButton size="small" secondary @click="addCustom">添加</NButton>
        </div>
      </div>

      <div v-if="selected.length > 0" class="selected-row">
        <span v-for="id in selected" :key="id" class="selected-tag" @click="toggle(id)">
          {{ id }} ×
        </span>
      </div>

      <div v-if="localError || store.error" class="dialog-error">
        {{ localError || store.error }}
      </div>

      <div class="dialog-actions">
        <NButton size="small" secondary @click="emit('close')">取消</NButton>
        <NButton size="small" type="primary" :disabled="store.busy" @click="submit">
          {{ isCreate ? '创建群聊' : '确认邀请' }}
        </NButton>
      </div>
    </div>
  </NModal>
</template>

<style scoped>
.group-dialog {
  width: min(460px, 92vw);
  padding: 20px 22px;
  border-radius: 18px;
  background: var(--panel);
  color: var(--text);
  box-shadow: 0 24px 60px rgba(20, 30, 60, 0.25);
}

.group-dialog-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 16px;
  font-size: 16px;
  font-weight: 700;
}

.dialog-close {
  border: none;
  background: transparent;
  color: var(--muted);
  font-size: 20px;
  cursor: pointer;
}

.dialog-field {
  margin-bottom: 14px;
}

.dialog-field label {
  display: block;
  margin-bottom: 6px;
  color: var(--muted);
  font-size: 12px;
}

.candidate-list {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
  max-height: 150px;
  overflow-y: auto;
  padding: 8px;
  border: 1px solid var(--border);
  border-radius: 12px;
  background: var(--panel-soft);
}

.candidate-chip {
  padding: 5px 10px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--panel);
  color: var(--text);
  font-size: 12px;
  cursor: pointer;
}

.candidate-chip.selected {
  border-color: var(--accent);
  background: var(--accent-soft);
  color: var(--accent);
}

.candidate-empty {
  color: var(--muted);
  font-size: 12px;
}

.custom-row {
  display: flex;
  gap: 8px;
  align-items: center;
}

.selected-row {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-bottom: 10px;
}

.selected-tag {
  padding: 3px 9px;
  border-radius: 999px;
  background: var(--accent-soft);
  color: var(--accent);
  font-size: 11px;
  cursor: pointer;
}

.dialog-error {
  margin-bottom: 10px;
  color: var(--danger);
  font-size: 12px;
}

.dialog-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}

.candidate-search {
  margin-bottom: 8px;
}

.candidate-unit {
  margin-left: 5px;
  color: var(--muted);
  font-size: 10px;
}
</style>

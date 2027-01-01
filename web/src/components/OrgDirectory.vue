<!--
  组织架构与通讯录：展示服务端 org_units/org_memberships 权威目录，
  支持按姓名/ID/班级筛选、一键发起单聊、按组织选人建群。
-->
<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { NButton, NInput } from 'naive-ui'
import * as api from '../api'
import { useImStore } from '../stores/im'
import type { OrgMember, OrgUnit } from '../types'
import GroupDialog from './GroupDialog.vue'

const emit = defineEmits<{ openChat: [convId: string] }>()
const store = useImStore()
const keyword = ref('')
const createVisible = ref(false)
const busyPeer = ref('')
const localError = ref('')

const unitDepth = computed(() => {
  const byId = new Map<string, OrgUnit>(store.org.units.map((unit) => [unit.unitId, unit]))
  const depths: Record<string, number> = {}
  const depthOf = (unit: OrgUnit, seen: Set<string>): number => {
    if (depths[unit.unitId] !== undefined) return depths[unit.unitId]
    const parent = unit.parentId ? byId.get(unit.parentId) : undefined
    const depth = parent && !seen.has(unit.unitId) ? depthOf(parent, new Set([...seen, unit.unitId])) + 1 : 0
    depths[unit.unitId] = depth
    return depth
  }
  for (const unit of store.org.units) depthOf(unit, new Set())
  return depths
})

const sortedUnits = computed(() =>
  [...store.org.units].sort((a, b) => {
    const da = unitDepth.value[a.unitId] ?? 0
    const db = unitDepth.value[b.unitId] ?? 0
    return da !== db ? da - db : a.unitId.localeCompare(b.unitId)
  }),
)

const membersByUnit = computed(() => {
  const map: Record<string, OrgMember[]> = {}
  for (const member of store.org.members) {
    ;(map[member.unitId] ??= []).push(member)
  }
  return map
})

const groupedMembers = computed(() => {
  const needle = keyword.value.trim().toLowerCase()
  const units = sortedUnits.value
    .filter((unit) => !needle || unit.name.toLowerCase().includes(needle))
    .map((unit) => ({
      unit,
      depth: unitDepth.value[unit.unitId] ?? 0,
      members: (membersByUnit.value[unit.unitId] ?? []).filter(
        (m) =>
          !needle ||
          m.displayName.toLowerCase().includes(needle) ||
          m.userId.toLowerCase().includes(needle),
      ),
    }))
  const orgIds = new Set(store.org.members.map((m) => m.userId))
  const ungrouped = needle
    ? []
    : store.users.filter((id) => !orgIds.has(id) && id !== store.me)
  return { units, ungrouped }
})

const hasData = computed(
  () => store.org.units.length > 0 || store.org.members.length > 0 || store.users.length > 0,
)

onMounted(() => {
  void store.refreshOrg()
  void store.refreshUsers()
})

async function startChat(member: OrgMember) {
  busyPeer.value = member.userId
  localError.value = ''
  try {
    const convId = await api.openSingleChat(member.userId, member.displayName)
    emit('openChat', convId)
  } catch (err) {
    localError.value = err instanceof Error ? err.message : String(err)
  } finally {
    busyPeer.value = ''
  }
}
</script>

<template>
  <section class="org-section">
    <div class="section-title">
      <span>通讯录</span>
      <NButton size="tiny" secondary @click="createVisible = true">新建群</NButton>
    </div>

    <input
      v-model="keyword"
      class="org-search"
      type="search"
      placeholder="搜索姓名、用户 ID 或班级"
    />

    <div v-if="localError || store.error" class="org-error">{{ localError || store.error }}</div>

    <div v-if="!hasData" class="org-empty">
      暂无组织架构数据。<br />
      服务端设置 <code>IM_BOOTSTRAP_ORG</code> 指向组织 JSON 后即可显示学校/班级/成员。
    </div>

    <div v-else class="org-list">
      <div v-for="entry in groupedMembers.units" :key="entry.unit.unitId" class="org-unit">
        <div class="org-unit-title" :style="{ paddingLeft: `${10 + entry.depth * 14}px` }">
          <span class="org-unit-kind">{{ entry.unit.kind }}</span>
          <span>{{ entry.unit.name }}</span>
        </div>
        <button
          v-for="member in entry.members"
          :key="`${member.unitId}:${member.userId}`"
          type="button"
          class="org-member"
          :disabled="busyPeer === member.userId"
          @click="startChat(member)"
        >
          <span class="org-avatar">{{ member.displayName.slice(0, 1) || member.userId.slice(0, 1) }}</span>
          <span class="org-member-main">
            <span class="org-member-name">{{ member.displayName }}</span>
            <span class="org-member-id">{{ member.userId }} · {{ member.role }}</span>
          </span>
          <span class="org-member-action">单聊</span>
        </button>
      </div>

      <div v-if="groupedMembers.ungrouped.length > 0" class="org-unit">
        <div class="org-unit-title" style="padding-left: 10px">未分组成员</div>
        <button
          v-for="id in groupedMembers.ungrouped"
          :key="id"
          type="button"
          class="org-member"
          @click="startChat({ unitId: '', userId: id, displayName: id, role: '' })"
        >
          <span class="org-avatar">{{ id.slice(0, 1) }}</span>
          <span class="org-member-main">
            <span class="org-member-name">{{ id }}</span>
          </span>
          <span class="org-member-action">单聊</span>
        </button>
      </div>
    </div>

    <GroupDialog v-if="createVisible" mode="create" @close="createVisible = false" />
  </section>
</template>

<style scoped>
.org-section {
  display: flex;
  flex: 1;
  min-height: 0;
  flex-direction: column;
}

.section-title {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 14px 8px;
  font-size: 12px;
  font-weight: 700;
  color: var(--muted);
}

.org-search {
  flex: none;
  margin: 0 14px 8px;
  padding: 8px 14px;
  border: 1px solid transparent;
  border-radius: 999px;
  background: var(--panel-soft);
  color: var(--text);
  font-size: 12px;
  outline: none;
}

.org-search:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--accent-soft);
}

.org-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 0 10px 14px;
}

.org-unit {
  margin-bottom: 10px;
}

.org-unit-title {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 10px;
  color: var(--muted);
  font-size: 11px;
  font-weight: 700;
}

.org-unit-kind {
  padding: 1px 5px;
  border-radius: 5px;
  background: var(--accent-soft);
  color: var(--accent);
  font-size: 9px;
}

.org-member {
  display: flex;
  align-items: center;
  gap: 9px;
  width: 100%;
  padding: 7px 10px;
  border: 1px solid transparent;
  border-radius: 10px;
  background: transparent;
  color: var(--text);
  text-align: left;
  cursor: pointer;
}

.org-member:hover {
  border-color: var(--border);
  background: var(--panel);
}

.org-avatar {
  flex: none;
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  border-radius: 10px;
  background: linear-gradient(135deg, #6aa1ff, #3f6cf0);
  color: #fff;
  font-size: 12px;
  font-weight: 700;
}

.org-member-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.org-member-name {
  font-size: 12px;
  font-weight: 600;
}

.org-member-id {
  color: var(--muted);
  font-size: 10px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.org-member-action {
  color: var(--accent);
  font-size: 10px;
}

.org-empty,
.org-error {
  margin: 12px 14px;
  color: var(--muted);
  font-size: 11px;
  line-height: 1.7;
}

.org-error {
  color: var(--danger);
}

.org-empty code {
  padding: 1px 4px;
  border-radius: 4px;
  background: var(--panel-soft);
}
</style>

<script setup>
import { computed } from 'vue'
import { testAttrs } from '../../testAttrs.js'

const props = defineProps({
  title: { type: String, default: '' },
  contentType: { type: String, required: true },
  indexStatus: { type: String, default: '' },
  isDirty: { type: Boolean, default: false },
  saving: { type: Boolean, default: false },
  canUndoWrite: { type: Boolean, default: false },
  externalChange: { type: Object, default: null },
  ui: { type: Object, required: true },
})

const emit = defineEmits([
  'open-system',
  'reveal',
  'reindex',
  'save',
  'undo-write',
  'reload-external',
  'dismiss-external',
])

const typeBadge = computed(() => {
  const labels = props.ui?.contentTypeLabels || {}
  return labels[props.contentType] || String(props.contentType || '').toUpperCase()
})

const statusMeta = computed(() => {
  const status = props.indexStatus
  if (!status) return null
  if (status === 'indexed') return { tone: 'ready', label: props.ui.statusIndexed }
  if (status === 'indexing') return { tone: 'processing', label: props.ui.statusIndexing }
  if (status === 'stale') return { tone: 'stale', label: props.ui.statusStale }
  if (status === 'failed') return { tone: 'failed', label: props.ui.docStatusFailed }
  if (status === 'pending') return { tone: 'processing', label: props.ui.docStatusProcessing }
  return { tone: 'processing', label: status }
})

const externalMessage = computed(() => {
  if (!props.externalChange) return ''
  if (props.externalChange.kind === 'missing') return props.ui.officeExternalMissing
  return props.isDirty ? props.ui.officeExternalConflict : props.ui.officeExternalChanged
})
</script>

<template>
  <div class="office-toolbar-wrap" v-bind="testAttrs('office-toolbar')">
    <header class="office-toolbar">
      <div class="office-toolbar-left">
        <span class="office-type-badge" v-bind="testAttrs('office-type-badge')">{{ typeBadge }}</span>
        <span class="office-doc-title" :title="title">{{ title }}</span>
        <span
          v-if="statusMeta"
          class="office-index-pill"
          :class="`tone-${statusMeta.tone}`"
          v-bind="testAttrs('office-index-status')"
        >{{ statusMeta.label }}</span>
        <span
          v-if="saving"
          class="office-state-pill saving"
          v-bind="testAttrs('office-saving-badge')"
        >{{ ui.saving }}</span>
        <span
          v-else-if="isDirty"
          class="office-state-pill dirty"
          v-bind="testAttrs('office-dirty-badge')"
        >{{ ui.officeUnsaved }}</span>
      </div>

      <div class="office-toolbar-actions">
        <button
          v-if="contentType === 'xlsx' || isDirty"
          type="button"
          class="office-tb-btn primary"
          :disabled="!isDirty || saving"
          v-bind="testAttrs('office-save-btn')"
          @click="emit('save')"
        >{{ ui.save }}</button>

        <button
          v-if="canUndoWrite"
          type="button"
          class="office-tb-btn"
          :disabled="saving || isDirty"
          :title="isDirty ? ui.officeUndoDirtyHint : ''"
          v-bind="testAttrs('office-undo-write-btn')"
          @click="emit('undo-write')"
        >{{ ui.officeUndoWrite }}</button>

        <button
          type="button"
          class="office-tb-btn"
          v-bind="testAttrs('office-open-system-btn')"
          @click="emit('open-system')"
        >{{ ui.officeOpenInSystemApp }}</button>

        <button
          type="button"
          class="office-tb-btn"
          v-bind="testAttrs('office-reveal-btn')"
          @click="emit('reveal')"
        >{{ ui.revealInFileManager }}</button>

        <button
          type="button"
          class="office-tb-btn"
          :disabled="indexStatus === 'indexing'"
          v-bind="testAttrs('office-reindex-btn')"
          @click="emit('reindex')"
        >{{ ui.reindexDocument }}</button>
      </div>
    </header>

    <div
      v-if="externalChange"
      class="office-external-banner"
      :class="{ missing: externalChange.kind === 'missing', conflict: isDirty }"
      v-bind="testAttrs('office-external-banner')"
    >
      <span class="office-external-text">{{ externalMessage }}</span>
      <div class="office-external-actions">
        <button
          v-if="externalChange.kind !== 'missing'"
          type="button"
          class="office-tb-btn primary"
          v-bind="testAttrs('office-reload-external-btn')"
          @click="emit('reload-external')"
        >{{ ui.officeReloadFromDisk }}</button>
        <button
          type="button"
          class="office-tb-btn"
          v-bind="testAttrs('office-dismiss-external-btn')"
          @click="emit('dismiss-external')"
        >{{ isDirty ? ui.officeKeepLocalEdits : ui.dismiss }}</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.office-toolbar-wrap {
  flex: 0 0 auto;
  display: flex;
  flex-direction: column;
  border-bottom: 1px solid var(--line-soft);
  background: var(--bg-panel);
}

.office-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  min-height: 44px;
  padding: 6px 14px;
  flex-wrap: wrap;
}

.office-toolbar-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 220px;
}

.office-type-badge {
  flex: 0 0 auto;
  padding: 2px 7px;
  border-radius: 6px;
  font-size: 11px;
  font-weight: 600;
  background: var(--accent-soft);
  color: var(--accent);
}

.office-doc-title {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
}

.office-index-pill,
.office-state-pill {
  flex: 0 0 auto;
  padding: 2px 7px;
  border-radius: 999px;
  font-size: 11px;
  border: 1px solid var(--line-soft);
  color: var(--text-secondary);
}

.office-index-pill.tone-ready {
  border-color: rgba(74, 222, 128, 0.3);
  color: #86efac;
  background: rgba(74, 222, 128, 0.08);
}

.office-index-pill.tone-processing,
.office-index-pill.tone-stale {
  border-color: rgba(250, 204, 21, 0.35);
  color: #fde047;
  background: rgba(250, 204, 21, 0.08);
}

.office-index-pill.tone-failed {
  border-color: rgba(248, 113, 113, 0.38);
  color: #fca5a5;
  background: rgba(248, 113, 113, 0.1);
}

.office-state-pill.dirty {
  border-color: rgba(251, 191, 36, 0.4);
  color: #fcd34d;
  background: rgba(251, 191, 36, 0.12);
}

.office-state-pill.saving {
  border-color: rgba(106, 169, 255, 0.4);
  color: var(--accent);
  background: var(--accent-soft);
}

.office-toolbar-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.office-tb-btn {
  height: 28px;
  padding: 0 10px;
  border-radius: 7px;
  border: 1px solid var(--line-soft);
  background: rgba(255, 255, 255, 0.04);
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
  white-space: nowrap;
  transition: background 120ms ease, color 120ms ease, border-color 120ms ease;
}

.office-tb-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.09);
  color: var(--text-primary);
}

.office-tb-btn.primary {
  border-color: rgba(106, 169, 255, 0.45);
  background: rgba(106, 169, 255, 0.16);
  color: var(--text-primary);
}

.office-tb-btn.primary:hover:not(:disabled) {
  background: rgba(106, 169, 255, 0.26);
}

.office-tb-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.office-external-banner {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 14px;
  border-top: 1px solid rgba(250, 204, 21, 0.25);
  background: rgba(250, 204, 21, 0.08);
  font-size: 12px;
  color: #fde68a;
}

.office-external-banner.missing {
  border-top-color: rgba(248, 113, 113, 0.3);
  background: rgba(248, 113, 113, 0.1);
  color: #fecaca;
}

.office-external-text {
  min-width: 0;
  flex: 1;
}

.office-external-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
}
</style>

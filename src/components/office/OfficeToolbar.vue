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
  border-bottom: 1px solid var(--line);
  background: var(--surface-1);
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
  border-radius: var(--r-sm);
  font-size: 11px;
  font-weight: var(--w-strong);
  background: var(--accent-tint);
  color: var(--accent-ink);
}

.office-doc-title {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 13px;
  font-weight: var(--w-strong);
  color: var(--ink);
}

.office-index-pill,
.office-state-pill {
  flex: 0 0 auto;
  padding: 2px 7px;
  border-radius: var(--r-pill);
  font-size: 11px;
  border: 1px solid var(--line);
  color: var(--ink-2);
}

.office-index-pill.tone-ready {
  border-color: var(--success-line);
  color: var(--success);
  background: var(--success-tint);
}

.office-index-pill.tone-processing,
.office-index-pill.tone-stale {
  border-color: var(--warning-line);
  color: var(--warning);
  background: var(--warning-tint);
}

.office-index-pill.tone-failed {
  border-color: var(--danger-line);
  color: var(--danger);
  background: var(--danger-tint);
}

.office-state-pill.dirty {
  border-color: var(--warning-line);
  color: var(--warning);
  background: var(--warning-tint);
}

.office-state-pill.saving {
  border-color: var(--accent-line);
  color: var(--accent-ink);
  background: var(--accent-tint);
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
  border-radius: var(--r-sm);
  border: 1px solid var(--line);
  background: var(--surface-hover);
  color: var(--ink-2);
  font-size: 12px;
  cursor: pointer;
  white-space: nowrap;
  transition: background var(--dur-fast) var(--ease), color var(--dur-fast) var(--ease), border-color var(--dur-fast) var(--ease);
}

.office-tb-btn:hover:not(:disabled) {
  background: var(--surface-hover-strong);
  color: var(--ink);
}

.office-tb-btn.primary {
  border-color: var(--accent-line);
  background: var(--accent-tint);
  color: var(--ink);
}

.office-tb-btn.primary:hover:not(:disabled) {
  border-color: var(--accent);
  background: var(--accent-tint);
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
  border-top: 1px solid var(--warning-line);
  background: var(--warning-tint);
  font-size: 12px;
  color: var(--warning);
}

.office-external-banner.missing {
  border-top-color: var(--danger-line);
  background: var(--danger-tint);
  color: var(--danger);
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

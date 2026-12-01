<script setup>
import { ref, computed, watch } from 'vue'
import { testAttrs } from '../../testAttrs.js'

const props = defineProps({
  proposal: { type: Object, required: true },
  appliedState: { type: Object, default: null },
  collections: { type: Array, default: () => [] },
  busy: { type: Boolean, default: false },
  error: { type: String, default: '' },
  ui: { type: Object, required: true },
})

const emit = defineEmits([
  'apply-edit',
  'undo-edit',
  'generate-deliverable',
  'save-deliverable-as',
  'open-doc',
])

const editableTitle = ref(props.proposal?.suggestedTitle || '')
const selectedCollectionId = ref(props.proposal?.targetCollectionId || '')

watch(
  () => props.proposal?.key,
  () => {
    editableTitle.value = props.proposal?.suggestedTitle || ''
    selectedCollectionId.value = props.proposal?.targetCollectionId || ''
  },
)

const isApplied = computed(() => props.appliedState?.status === 'applied')
const isGenerated = computed(
  () => props.appliedState?.status === 'generated' || Boolean(props.appliedState?.generatedDocId),
)
const isUndone = computed(() => props.appliedState?.status === 'undone')

const cardTitle = computed(() => {
  if (props.proposal.kind === 'sheet_edit') return props.ui.officeProposalSheetEdit
  if (props.proposal.kind === 'docx_edit') return props.ui.officeProposalDocxEdit
  return props.ui.officeProposalDeliverable
})

const formatBadge = computed(() => {
  const labels = props.ui?.contentTypeLabels || {}
  const fmt = props.proposal.format || ''
  return labels[fmt] || fmt.toUpperCase()
})

const itemCountLabel = computed(() => {
  if (props.proposal.kind === 'sheet_edit') {
    return String(props.ui.officeProposalOpsCount || '').replace(
      '{n}',
      String(props.proposal.resolvedOps?.length || 0),
    )
  }
  if (props.proposal.kind === 'docx_edit') {
    return String(props.ui.proposedEditCount || '').replace(
      '{n}',
      String(props.proposal.patches?.length || 0),
    )
  }
  const spec = props.proposal.deliverableSpec || {}
  if (props.proposal.format === 'pptx') {
    const n = Array.isArray(spec.slides) ? spec.slides.length : 0
    return String(props.ui.officeProposalSlidesCount || '').replace('{n}', String(n))
  }
  if (props.proposal.format === 'xlsx') {
    const n = Array.isArray(spec.sheets) ? spec.sheets.length : 0
    return String(props.ui.officeProposalSheetsCount || '').replace('{n}', String(n))
  }
  const n = Array.isArray(spec.sections) ? spec.sections.length : 0
  return String(props.ui.officeProposalSectionsCount || '').replace('{n}', String(n))
})

const deliverableOutline = computed(() => {
  if (props.proposal.kind !== 'deliverable') return []
  const spec = props.proposal.deliverableSpec || {}
  if (props.proposal.format === 'pptx') {
    return (Array.isArray(spec.slides) ? spec.slides : []).map((slide, idx) => ({
      key: `slide-${idx}`,
      badge: String(slide?.layout || 'bullets'),
      label: String(slide?.title || `#${idx + 1}`),
      detail: String(slide?.subtitle || slide?.quote || (Array.isArray(slide?.bullets) ? slide.bullets[0] : '') || ''),
    }))
  }
  if (props.proposal.format === 'xlsx') {
    return (Array.isArray(spec.sheets) ? spec.sheets : []).map((sheet, idx) => ({
      key: `sheet-${idx}`,
      badge: String(sheet?.name || `#${idx + 1}`),
      label: Array.isArray(sheet?.columns) ? sheet.columns.join(' · ') : '',
      detail: String(Array.isArray(sheet?.rows) ? sheet.rows.length : 0),
    }))
  }
  return (Array.isArray(spec.sections) ? spec.sections : []).map((sec, idx) => ({
    key: `sec-${idx}`,
    badge: `H${sec?.level || 1}`,
    label: String(sec?.heading || `#${idx + 1}`),
    detail: String((Array.isArray(sec?.paragraphs) ? sec.paragraphs[0] : '') || ''),
  }))
})

function formatSheetOpDetail(op) {
  if (!op || typeof op !== 'object') return ''
  if (op.op === 'add_sheet') return `${props.ui.officeProposalOpAddSheet}: ${op.name || ''}`
  if (op.op === 'rename_sheet') return `${props.ui.officeProposalOpRenameSheet}: ${op.from || ''} → ${op.to || ''}`
  if (op.op === 'insert_rows') {
    return String(props.ui.officeProposalOpInsertRows || '')
      .replace('{count}', String(op.count ?? 1))
      .replace('{row}', String(op.beforeRow ?? op.before_row ?? 1))
  }
  return op.summary || ''
}

function triggerApply() {
  if (props.busy || isApplied.value) return
  emit('apply-edit', { proposal: props.proposal })
}

function triggerUndo() {
  if (props.busy || !props.appliedState?.backupId) return
  emit('undo-edit', {
    proposal: props.proposal,
    backupId: props.appliedState.backupId,
  })
}

function triggerGenerate(saveAs) {
  if (props.busy || isGenerated.value) return
  const payload = {
    proposal: props.proposal,
    title: editableTitle.value.trim() || props.proposal.suggestedTitle || '',
    collectionId: selectedCollectionId.value || null,
    saveAs,
  }
  emit(saveAs ? 'save-deliverable-as' : 'generate-deliverable', payload)
}
</script>

<template>
  <section
    class="office-proposal-card"
    v-bind="testAttrs('office-proposal-card', { kind: proposal.kind, tool: proposal.toolName })"
  >
    <header class="office-proposal-head">
      <div class="office-proposal-title-row">
        <span class="office-proposal-badge">{{ formatBadge }}</span>
        <span class="office-proposal-title">{{ cardTitle }}</span>
        <button
          v-if="proposal.kind !== 'deliverable' && proposal.documentId && proposal.documentTitle"
          type="button"
          class="office-proposal-doc-link"
          @click="emit('open-doc', proposal.documentId)"
        >{{ proposal.documentTitle }}</button>
      </div>
      <span class="office-proposal-meta">{{ itemCountLabel }}</span>
    </header>

    <p v-if="proposal.summary" class="office-proposal-summary">{{ proposal.summary }}</p>

    <!-- Sheet edit diff table -->
    <details v-if="proposal.kind === 'sheet_edit'" class="office-proposal-details" open>
      <summary>{{ ui.proposedEditPreview }}</summary>
      <div class="office-diff-table-wrap">
        <table class="office-diff-table">
          <thead>
            <tr>
              <th>{{ ui.officeProposalSheetCol }}</th>
              <th>{{ ui.officeProposalCellCol }}</th>
              <th>{{ ui.officeProposalBeforeCol }}</th>
              <th>{{ ui.officeProposalAfterCol }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="(op, idx) in proposal.resolvedOps" :key="`op-${idx}`">
              <td>{{ op.sheet || op.name || '' }}</td>
              <td class="mono">{{ op.cell || op.op }}</td>
              <td class="diff-old">{{ op.beforeValue ?? '' }}</td>
              <td class="diff-new">{{ op.afterValue ?? op.value ?? formatSheetOpDetail(op) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </details>

    <!-- Docx paragraph diff list -->
    <details v-else-if="proposal.kind === 'docx_edit'" class="office-proposal-details" open>
      <summary>{{ ui.proposedEditPreview }}</summary>
      <div class="office-docx-hunks">
        <div v-for="(patch, idx) in proposal.patches" :key="`patch-${idx}`" class="office-docx-hunk">
          <div class="office-docx-hunk-head">
            {{ String(ui.officeProposalParagraph || '').replace('{n}', String(patch.paragraphIndex ?? idx + 1)) }}
          </div>
          <pre class="office-diff-old-block">{{ patch.beforeText ?? patch.oldText ?? '' }}</pre>
          <pre
            v-if="(patch.afterText ?? patch.newText ?? '') !== ''"
            class="office-diff-new-block"
          >{{ patch.afterText ?? patch.newText }}</pre>
          <div v-else class="office-diff-deleted">{{ ui.proposedEditDeleted }}</div>
        </div>
      </div>
    </details>

    <!-- Deliverable outline + filename/collection -->
    <div v-else-if="proposal.kind === 'deliverable'" class="office-deliverable-body">
      <div class="office-deliverable-fields">
        <label class="office-field">
          <span>{{ ui.officeProposalFileName }}</span>
          <input
            v-model="editableTitle"
            type="text"
            :disabled="busy || isGenerated"
            v-bind="testAttrs('office-deliverable-filename')"
          />
        </label>
        <label class="office-field">
          <span>{{ ui.officeProposalCollection }}</span>
          <select
            v-model="selectedCollectionId"
            :disabled="busy || isGenerated"
            v-bind="testAttrs('office-deliverable-collection')"
          >
            <option value="">{{ ui.unfiled }}</option>
            <option v-for="col in collections" :key="col.id" :value="col.id">
              {{ col.name }}
            </option>
          </select>
        </label>
      </div>

      <details v-if="deliverableOutline.length" class="office-proposal-details">
        <summary>{{ ui.officeProposalOutline }}</summary>
        <ul class="office-outline-list">
          <li v-for="item in deliverableOutline" :key="item.key">
            <span class="office-outline-badge">{{ item.badge }}</span>
            <span class="office-outline-label">{{ item.label }}</span>
            <span v-if="item.detail" class="office-outline-detail">{{ item.detail }}</span>
          </li>
        </ul>
      </details>
    </div>

    <p v-if="error" class="office-proposal-error" v-bind="testAttrs('office-proposal-error')">{{ error }}</p>

    <footer class="office-proposal-actions">
      <template v-if="proposal.kind === 'deliverable'">
        <template v-if="isGenerated">
          <span class="office-proposal-status-done" v-bind="testAttrs('office-deliverable-status-done')">
            {{ ui.officeProposalGenerated }}
          </span>
          <button
            v-if="appliedState?.generatedDocId"
            type="button"
            class="office-proposal-btn primary"
            v-bind="testAttrs('office-deliverable-open')"
            @click="emit('open-doc', appliedState.generatedDocId)"
          >{{ ui.officeProposalOpenDoc }}</button>
        </template>
        <template v-else>
          <button
            type="button"
            class="office-proposal-btn"
            :disabled="busy"
            v-bind="testAttrs('office-deliverable-save-as')"
            @click="triggerGenerate(true)"
          >{{ ui.officeProposalSaveAs }}</button>
          <button
            type="button"
            class="office-proposal-btn primary"
            :disabled="busy"
            v-bind="testAttrs('office-deliverable-generate')"
            @click="triggerGenerate(false)"
          >{{ busy ? ui.officeProposalGenerating : ui.officeProposalGenerateOpen }}</button>
        </template>
      </template>

      <template v-else>
        <template v-if="isApplied">
          <span class="office-proposal-status-done" v-bind="testAttrs('office-proposal-status-applied')">
            {{ ui.proposedEditApplied }}
          </span>
          <button
            v-if="appliedState?.backupId"
            type="button"
            class="office-proposal-btn"
            :disabled="busy"
            v-bind="testAttrs('office-proposal-undo')"
            @click="triggerUndo"
          >{{ ui.officeUndoWrite }}</button>
        </template>
        <template v-else>
          <span
            v-if="isUndone"
            class="office-proposal-status-undone"
            v-bind="testAttrs('office-proposal-status-undone')"
          >{{ ui.officeProposalUndone }}</span>
          <button
            type="button"
            class="office-proposal-btn primary"
            :disabled="busy"
            v-bind="testAttrs('office-proposal-apply')"
            @click="triggerApply"
          >{{ busy ? ui.officeProposalApplying : ui.officeProposalApply }}</button>
        </template>
      </template>
    </footer>
  </section>
</template>

<style scoped>
.office-proposal-card {
  margin-top: 12px;
  padding: 12px;
  border: 1px solid rgba(106, 169, 255, 0.32);
  border-radius: 12px;
  background: rgba(106, 169, 255, 0.07);
}

.office-proposal-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.office-proposal-title-row {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex-wrap: wrap;
}

.office-proposal-badge {
  padding: 2px 6px;
  border-radius: 5px;
  background: rgba(106, 169, 255, 0.2);
  color: var(--accent);
  font-size: 11px;
  font-weight: 700;
}

.office-proposal-title {
  color: var(--text-primary);
  font-size: 12.5px;
  font-weight: 700;
}

.office-proposal-doc-link {
  border: none;
  padding: 0;
  background: transparent;
  color: var(--accent);
  font-size: 12px;
  cursor: pointer;
  text-decoration: underline;
}

.office-proposal-meta {
  flex: 0 0 auto;
  color: var(--text-muted);
  font-size: 11.5px;
}

.office-proposal-summary {
  margin: 6px 0 0;
  color: var(--text-secondary);
  font-size: 12.5px;
  line-height: 1.5;
}

.office-proposal-details {
  margin-top: 8px;
}

.office-proposal-details summary {
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
}

.office-diff-table-wrap {
  margin-top: 8px;
  max-height: 220px;
  overflow: auto;
  border-radius: 8px;
  border: 1px solid var(--line-soft);
}

.office-diff-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 11.5px;
}

.office-diff-table th,
.office-diff-table td {
  padding: 5px 8px;
  border-bottom: 1px solid var(--line-soft);
  text-align: left;
  color: var(--text-secondary);
}

.office-diff-table th {
  background: rgba(0, 0, 0, 0.25);
  color: var(--text-primary);
  font-weight: 600;
}

.office-diff-table td.mono {
  font-family: 'SF Mono', Menlo, Monaco, monospace;
}

.office-diff-table td.diff-old {
  background: rgba(255, 102, 102, 0.1);
  color: rgba(255, 179, 179, 0.95);
}

.office-diff-table td.diff-new {
  background: rgba(106, 220, 140, 0.1);
  color: rgba(160, 230, 180, 0.95);
}

.office-docx-hunks {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-top: 8px;
}

.office-docx-hunk {
  border-radius: 8px;
  overflow: hidden;
  border: 1px solid var(--line-soft);
}

.office-docx-hunk-head {
  padding: 4px 8px;
  background: rgba(0, 0, 0, 0.22);
  color: var(--text-muted);
  font-size: 11px;
}

.office-diff-old-block,
.office-diff-new-block {
  margin: 0;
  padding: 6px 9px;
  max-height: 150px;
  overflow: auto;
  font-family: 'SF Mono', Menlo, Monaco, monospace;
  font-size: 11.5px;
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-word;
}

.office-diff-old-block {
  background: rgba(255, 102, 102, 0.12);
  color: rgba(255, 179, 179, 0.95);
}

.office-diff-new-block {
  background: rgba(106, 220, 140, 0.12);
  color: rgba(160, 230, 180, 0.95);
}

.office-diff-deleted {
  padding: 6px 9px;
  background: rgba(255, 255, 255, 0.03);
  color: var(--text-muted);
  font-size: 11.5px;
}

.office-deliverable-body {
  margin-top: 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.office-deliverable-fields {
  display: grid;
  grid-template-columns: 1fr 180px;
  gap: 8px;
}

.office-field {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 11px;
  color: var(--text-muted);
}

.office-field input,
.office-field select {
  height: 30px;
  padding: 0 8px;
  border-radius: 7px;
  border: 1px solid var(--line-soft);
  background: var(--bg-panel);
  color: var(--text-primary);
  font-size: 12px;
  outline: none;
}

.office-field input:disabled,
.office-field select:disabled {
  opacity: 0.6;
}

.office-outline-list {
  list-style: none;
  margin: 8px 0 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 5px;
  max-height: 180px;
  overflow: auto;
}

.office-outline-list li {
  display: flex;
  align-items: baseline;
  gap: 6px;
  font-size: 12px;
  color: var(--text-secondary);
}

.office-outline-badge {
  flex: 0 0 auto;
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(255, 255, 255, 0.07);
  color: var(--text-muted);
  font-size: 10.5px;
}

.office-outline-label {
  color: var(--text-primary);
  font-weight: 500;
}

.office-outline-detail {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text-muted);
}

.office-proposal-error {
  margin: 8px 0 0;
  color: #fca5a5;
  font-size: 12px;
}

.office-proposal-actions {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 10px;
}

.office-proposal-btn {
  padding: 5px 12px;
  border: 1px solid var(--line-soft);
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.06);
  color: var(--text-primary);
  font-size: 12px;
  cursor: pointer;
}

.office-proposal-btn.primary {
  border-color: rgba(106, 169, 255, 0.45);
  background: rgba(106, 169, 255, 0.16);
}

.office-proposal-btn.primary:hover:not(:disabled) {
  background: rgba(106, 169, 255, 0.28);
}

.office-proposal-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.office-proposal-status-done {
  font-size: 12px;
  font-weight: 600;
  color: #86efac;
}

.office-proposal-status-undone {
  font-size: 12px;
  color: var(--text-muted);
}
</style>

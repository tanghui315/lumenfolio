<script setup>
import { ref, watch, onMounted, onBeforeUnmount } from 'vue'
import { testAttrs } from '../../testAttrs.js'

const MIN_SELECTION_CHARS = 4
const BAR_ESTIMATED_WIDTH = 220

const props = defineProps({
  hostEl: { type: Object, default: null },
  boundsEl: { type: Object, default: null },
  contentType: { type: String, required: true },
  documentId: { type: String, required: true },
  ui: { type: Object, required: true },
})

const emit = defineEmits(['ask-selection', 'copy'])

const barState = ref(null)
const copied = ref(false)
let copiedTimer = null
let activeHost = null

function clearSelectionBar() {
  barState.value = null
  copied.value = false
}

function resolveSlidePage(node) {
  const el = node?.nodeType === 1 ? node : node?.parentElement
  const slideEl = el?.closest?.('[data-slide-index]')
  if (!slideEl) return 0
  const idx = Number.parseInt(slideEl.dataset.slideIndex ?? '', 10)
  return Number.isInteger(idx) && idx >= 0 ? idx + 1 : 0
}

function resolveLocationLabel(page) {
  if (props.contentType === 'pptx') {
    if (page > 0) {
      return String(props.ui.officeSlideLabel || '').replace('{n}', String(page))
    }
    return props.ui.contentTypeLabels?.pptx || ''
  }
  return props.ui.officeWordSelection || ''
}

function inspectSelection() {
  const host = props.hostEl
  if (!host || !['docx', 'pptx'].includes(props.contentType)) {
    clearSelectionBar()
    return
  }
  const sel = window.getSelection?.()
  if (!sel || sel.rangeCount === 0 || sel.isCollapsed) {
    clearSelectionBar()
    return
  }
  const range = sel.getRangeAt(0)
  const ancestor = range.commonAncestorContainer
  if (!host.contains(ancestor)) {
    clearSelectionBar()
    return
  }
  const text = sel.toString().replace(/\s+/g, ' ').trim()
  if (text.length < MIN_SELECTION_CHARS) {
    clearSelectionBar()
    return
  }

  const rect = range.getBoundingClientRect()
  if (!rect || (rect.width === 0 && rect.height === 0)) {
    clearSelectionBar()
    return
  }

  const bounds = props.boundsEl || host.parentElement || host
  const boundsRect = bounds.getBoundingClientRect()
  const scrollLeft = bounds.scrollLeft || 0
  const scrollTop = bounds.scrollTop || 0

  const rawLeft = rect.left - boundsRect.left + scrollLeft + rect.width / 2 - BAR_ESTIMATED_WIDTH / 2
  const viewWidth = bounds.clientWidth || boundsRect.width
  const minLeft = scrollLeft + 8
  const maxLeft = Math.max(minLeft, scrollLeft + viewWidth - BAR_ESTIMATED_WIDTH - 8)
  const left = Math.max(minLeft, Math.min(rawLeft, maxLeft))

  const aboveTop = rect.top - boundsRect.top + scrollTop - 46
  const belowTop = rect.bottom - boundsRect.top + scrollTop + 8
  const top = aboveTop >= scrollTop + 6 ? aboveTop : belowTop

  const page = props.contentType === 'pptx' ? resolveSlidePage(range.startContainer) : 0
  const locationLabel = resolveLocationLabel(page)

  copied.value = false
  barState.value = {
    text,
    page,
    locationLabel,
    left: Math.round(left),
    top: Math.round(top),
  }
}

function onHostPointerOrKeyUp() {
  window.requestAnimationFrame(inspectSelection)
}

function onDocumentMouseDown(event) {
  const target = event?.target
  if (target?.closest?.('.office-selection-bar')) return
  if (props.hostEl && !props.hostEl.contains(target)) {
    clearSelectionBar()
  }
}

function onSelectionChange() {
  const sel = window.getSelection?.()
  if (!sel || sel.isCollapsed) {
    clearSelectionBar()
  }
}

function bindHost(el) {
  if (activeHost === el) return
  if (activeHost) {
    activeHost.removeEventListener('mouseup', onHostPointerOrKeyUp)
    activeHost.removeEventListener('keyup', onHostPointerOrKeyUp)
  }
  activeHost = el
  if (activeHost) {
    activeHost.addEventListener('mouseup', onHostPointerOrKeyUp)
    activeHost.addEventListener('keyup', onHostPointerOrKeyUp)
  }
}

function askSelection() {
  if (!barState.value) return
  const { text, page, locationLabel } = barState.value
  emit('ask-selection', {
    documentId: props.documentId,
    text,
    page,
    blockId: '',
    bboxList: [],
    sourceType: 'selection',
    locationLabel,
    source: 'office-viewer',
  })
  window.getSelection?.()?.removeAllRanges?.()
  clearSelectionBar()
}

async function copySelection() {
  if (!barState.value) return
  const { text, page, locationLabel } = barState.value
  try {
    await navigator.clipboard?.writeText?.(text)
  } catch {
    // Clipboard access may be unavailable in headless contexts.
  }
  copied.value = true
  if (copiedTimer) clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    copied.value = false
  }, 1500)
  emit('copy', { text, page, locationLabel })
}

watch(() => props.hostEl, (el) => {
  clearSelectionBar()
  bindHost(el)
}, { immediate: true })

watch(() => [props.documentId, props.contentType], () => {
  clearSelectionBar()
})

onMounted(() => {
  window.addEventListener('mouseup', onHostPointerOrKeyUp)
  document.addEventListener('mousedown', onDocumentMouseDown)
  document.addEventListener('selectionchange', onSelectionChange)
})

onBeforeUnmount(() => {
  bindHost(null)
  window.removeEventListener('mouseup', onHostPointerOrKeyUp)
  document.removeEventListener('mousedown', onDocumentMouseDown)
  document.removeEventListener('selectionchange', onSelectionChange)
  if (copiedTimer) clearTimeout(copiedTimer)
})
</script>

<template>
  <div
    v-if="barState"
    class="office-selection-bar"
    :style="{ left: `${barState.left}px`, top: `${barState.top}px` }"
    v-bind="testAttrs('office-selection-bar')"
    @mousedown.stop.prevent
  >
    <span v-if="barState.locationLabel" class="office-selection-loc">{{ barState.locationLabel }}</span>
    <button
      type="button"
      class="office-selection-btn primary"
      v-bind="testAttrs('office-selection-ask')"
      @click="askSelection"
    >{{ ui.officeAskAi }}</button>
    <button
      type="button"
      class="office-selection-btn"
      v-bind="testAttrs('office-selection-copy')"
      @click="copySelection"
    >{{ copied ? ui.copied : ui.officeCopyQuote }}</button>
  </div>
</template>

<style scoped>
.office-selection-bar {
  position: absolute;
  z-index: 12;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 8px;
  border-radius: 12px;
  border: 1px solid rgba(148, 163, 184, 0.28);
  background: rgba(24, 28, 34, 0.96);
  box-shadow: 0 14px 28px rgba(15, 23, 42, 0.35);
  backdrop-filter: blur(14px);
  white-space: nowrap;
}

.office-selection-loc {
  padding: 0 4px;
  font-size: 11px;
  color: var(--text-muted);
}

.office-selection-btn {
  height: 28px;
  padding: 0 10px;
  border: none;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.06);
  color: var(--text-primary);
  font-size: 12px;
  cursor: pointer;
}

.office-selection-btn:hover {
  background: rgba(255, 255, 255, 0.14);
}

.office-selection-btn.primary {
  background: rgba(106, 169, 255, 0.22);
  color: #ffffff;
}

.office-selection-btn.primary:hover {
  background: rgba(106, 169, 255, 0.34);
}
</style>

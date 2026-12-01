<script setup>
import { ref, watch, onMounted, onBeforeUnmount, nextTick, defineAsyncComponent } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { testAttrs } from '../testAttrs'
import OfficeToolbar from './office/OfficeToolbar.vue'
import OfficeSelectionBar from './office/OfficeSelectionBar.vue'

const OfficeSheetEditor = defineAsyncComponent(() => import('./office/OfficeSheetEditor.vue'))

// Knowledge-base pivot (P3): client-side Office preview & editing.
// docx → docx-preview; pptx → @aiden0z/pptx-renderer; xlsx → OfficeSheetEditor
// backed by Rust read_xlsx_sheet_window + apply_xlsx_patches.
const props = defineProps({
  documentId: { type: String, required: true },
  contentType: { type: String, required: true },
  title: { type: String, default: '' },
  indexStatus: { type: String, default: '' },
  externalChange: { type: Object, default: null },
  // The citation the user clicked in chat, if any. Office sources carry no PDF
  // geometry, so evidence is anchored by content/location instead — see applyCitation().
  citation: { type: Object, default: null },
  ui: { type: Object, required: true },
})

const emit = defineEmits([
  'ask-selection',
  'reindex',
  'reveal',
  'saved',
  'dirty-change',
  'reload-external',
  'dismiss-external',
  'error',
])

const loading = ref(false)
const error = ref('')
const actionError = ref('')
const docxHost = ref(null)
const docxScrollEl = ref(null)
const pptxHost = ref(null)
const pptxScrollEl = ref(null)
const sheetEditorRef = ref(null)
const sheetDirty = ref(false)
const sheetSaving = ref(false)
const sheetCanUndoWrite = ref(false)
// True when the deck could not be rendered; falls back to the "text is indexed,
// ask in chat" note rather than showing an empty pane.
const pptxFailed = ref(false)
let pptxViewer = null
let renderSeq = 0
let isUnmounted = false

async function fetchBytes() {
  const bytes = await invoke('read_document_bytes', { docId: props.documentId })
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes)
  return u8.buffer.slice(u8.byteOffset, u8.byteOffset + u8.byteLength)
}

// pptx renders through @aiden0z/pptx-renderer (Apache-2.0): OOXML → HTML/SVG DOM,
// checked against PowerPoint output by visual regression. Fidelity was the goal
// here, so we take the real layout engine rather than an outline approximation.
// Windowed + lazy so a 200-slide deck doesn't build every slide up front, and
// RECOMMENDED_ZIP_LIMITS guards against a zip bomb — these are user files.
async function renderPptx(buffer) {
  const { PptxViewer, RECOMMENDED_ZIP_LIMITS } = await import('@aiden0z/pptx-renderer')
  await nextTick()
  if (!pptxHost.value) return
  destroyPptxViewer()
  pptxViewer = await PptxViewer.open(buffer, pptxHost.value, {
    scrollContainer: pptxScrollEl.value || undefined,
    zipLimits: RECOMMENDED_ZIP_LIMITS,
    lazySlides: true,
    lazyMedia: true,
    listOptions: { windowed: true, initialSlides: 4, batchSize: 4 },
    // PowerPoint stores SmartArt / pasted vector art as EMF with an embedded PDF
    // preview. pdfjs-dist is already a dependency for the PDF reader, so wiring
    // it in costs nothing and recovers those slides instead of dropping them.
    pdfjs: {
      moduleUrl: new URL('pdfjs-dist/build/pdf.min.mjs', import.meta.url).toString(),
      workerUrl: new URL('pdfjs-dist/build/pdf.worker.min.mjs', import.meta.url).toString(),
    },
  })
}

function destroyPptxViewer() {
  // Releases blob URLs, observers and DOM — without this every reopen leaks the
  // deck's decoded media.
  try {
    pptxViewer?.clearSearchHighlights?.()
    pptxViewer?.destroy?.()
  } catch {
    // A half-initialized viewer can throw here; nothing useful to do.
  }
  pptxViewer = null
}

async function renderDocx(buffer) {
  const { renderAsync } = await import('docx-preview')
  await nextTick()
  if (!docxHost.value) return
  docxHost.value.innerHTML = ''
  await renderAsync(buffer, docxHost.value, undefined, {
    className: 'docx',
    inWrapper: true,
    ignoreWidth: false,
    breakPages: true,
  })
}

function normalizeText(value) {
  return String(value || '').replace(/\s+/g, ' ').trim()
}

function clearPptxHighlights() {
  try {
    pptxViewer?.clearSearchHighlights?.()
  } catch {
    // Viewer may already be disposed.
  }
  pptxHost.value
    ?.querySelectorAll('.office-cite-hit')
    .forEach((el) => el.classList.remove('office-cite-hit'))
}

function stripSlideQuotePrefix(quote) {
  return normalizeText(
    String(quote || '')
      .replace(/^Slide\s+\d+(?:\s+notes)?\s*·\s*/i, '')
      .replace(/(\.{3}|…)$/, ''),
  )
}

function findPptxSearchHits(viewer, query, targetSlideIndex = -1) {
  if (!viewer?.searchText || !query || query.length < 3) return []
  const candidates = [query]
  if (query.length > 48) {
    const firstSentence = query.split(/[。.!?;\n]/).map((s) => s.trim()).find((s) => s.length >= 6)
    if (firstSentence) candidates.push(firstSentence.slice(0, 48))
    candidates.push(query.slice(0, 36))
  }
  for (const candidate of candidates) {
    try {
      const rawHits = viewer.searchText(candidate)
      if (!Array.isArray(rawHits) || rawHits.length === 0) continue
      const scopedHits = targetSlideIndex >= 0
        ? rawHits.filter((hit) => hit?.slideIndex === targetSlideIndex)
        : rawHits
      if (scopedHits.length > 0) return scopedHits
    } catch {
      // Ignore query edge cases and continue to fallback.
    }
  }
  return []
}

async function applyPptxCitation(citation) {
  clearPptxHighlights()
  if (!pptxViewer || !pptxHost.value) return

  const pageNum = Number(citation?.page || 0)
  const targetSlideIndex = pageNum > 0 ? pageNum - 1 : -1
  const query = stripSlideQuotePrefix(citation?.quote || '')

  let hits = findPptxSearchHits(pptxViewer, query, targetSlideIndex)
  if (targetSlideIndex >= 0) {
    hits = hits.filter((hit) => hit?.slideIndex === targetSlideIndex)
  }

  if (hits.length > 0 && typeof pptxViewer.highlightSearchResult === 'function') {
    await pptxViewer.highlightSearchResult(hits[0], {
      className: 'office-cite-hit',
      scrollIntoView: { behavior: 'smooth', block: 'center' },
    })
    return
  }

  if (targetSlideIndex >= 0) {
    if (typeof pptxViewer.goToSlide === 'function') {
      await pptxViewer.goToSlide(targetSlideIndex, { behavior: 'smooth', block: 'center' })
    }
    await nextTick()
    const slideEl = pptxHost.value?.querySelector(`[data-slide-index="${targetSlideIndex}"]`)
    if (slideEl) {
      slideEl.classList.add('office-cite-hit')
      slideEl.scrollIntoView({ block: 'center', behavior: 'smooth' })
    }
  }
}

function applyDocxCitation(quote) {
  const host = docxHost.value
  if (!host) return
  host.querySelectorAll('.office-cite-hit').forEach((el) => el.classList.remove('office-cite-hit'))
  // Long quotes are truncated head-first with a trailing "..." (truncate_chars in
  // the RAG layer); also strip read_docx_paragraphs headers ("### Title ..."),
  // pagination footers, and per-paragraph markers ("[P12 · body · editable]").
  const cleanedRaw = String(quote || '')
    .replace(/^###[^\n]*\n+/, '')
    .replace(/\n_\[showing[^\n]*\]_\s*$/i, '')
  const candidateLines = cleanedRaw
    .split(/\r?\n/)
    .map((line) => line.replace(/^\[P\d+(?:\s*·\s*[^\]]+)?\]\s*/i, ''))
    .map((line) => normalizeText(line).replace(/(\.{3}|…)$/, '').trim())
    .filter((line) => line.length >= 4)
  const combinedNeedle = normalizeText(candidateLines.join(' '))
  if (combinedNeedle.length < 4) return

  const nodes = Array.from(host.querySelectorAll('p, li, td, th, h1, h2, h3, h4, h5, h6'))
  const scored = nodes
    .map((el) => ({ el, text: normalizeText(el.textContent) }))
    .filter((entry) => entry.text.length > 0)

  const needles = [combinedNeedle, ...candidateLines]
  let hit = null
  for (const needle of needles) {
    hit =
      scored.find((entry) => entry.text === needle)
      // The quote may be truncated by the retrieval quote cap, so a prefix counts.
      || scored.find((entry) => entry.text.includes(needle))
      // Or the block may have merged runs the renderer splits across elements.
      || scored.find((entry) => entry.text.length > 24 && needle.includes(entry.text))
    if (hit) break
  }
  if (!hit) return
  hit.el.classList.add('office-cite-hit')
  hit.el.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

async function applyCitation() {
  const citation = props.citation
  if (!citation || citation.documentId !== props.documentId) {
    clearPptxHighlights()
    docxHost.value
      ?.querySelectorAll('.office-cite-hit')
      .forEach((el) => el.classList.remove('office-cite-hit'))
    return
  }
  if (props.contentType === 'xlsx') {
    await nextTick()
    await sheetEditorRef.value?.applyCitation?.(citation)
  } else if (props.contentType === 'docx') {
    if (citation.quote) applyDocxCitation(citation.quote)
  } else if (props.contentType === 'pptx') {
    await applyPptxCitation(citation)
  }
}

async function load() {
  const seq = ++renderSeq
  loading.value = true
  error.value = ''
  actionError.value = ''
  sheetDirty.value = false
  sheetSaving.value = false
  sheetCanUndoWrite.value = false
  pptxFailed.value = false
  destroyPptxViewer()
  try {
    if (props.contentType === 'xlsx') {
      // OfficeSheetEditor loads paged windows directly via read_xlsx_sheet_window.
      loading.value = false
      await nextTick()
      if (seq !== renderSeq || isUnmounted) return
      await applyCitation()
      return
    }
    const buffer = await fetchBytes()
    if (seq !== renderSeq || isUnmounted) return
    if (props.contentType === 'pptx') {
      // Same ordering reason as docx: the host is behind the `v-if="loading"`
      // chain, so drop the flag first to mount it, then render into it.
      loading.value = false
      try {
        await renderPptx(buffer)
      } catch (err) {
        if (seq !== renderSeq || isUnmounted) return
        // A deck we can't lay out is still fully indexed and askable — degrade to
        // the notice instead of an error page.
        console.warn('pptx render failed', err)
        pptxFailed.value = true
      }
      if (seq !== renderSeq || isUnmounted) return
      if (!pptxFailed.value) await applyCitation()
      return
    }
    if (props.contentType === 'docx') {
      // The docx host sits behind the `v-if="loading"` chain, so it is NOT in the
      // DOM while loading. Drop the flag first so the host mounts, then render into
      // it (renderDocx awaits nextTick before touching docxHost).
      loading.value = false
      await renderDocx(buffer)
      if (seq !== renderSeq || isUnmounted) return
    }
    // A cross-document citation click switches tabs, so this component often
    // mounts with a citation already pending — anchor once the render exists.
    await applyCitation()
  } catch (err) {
    if (seq === renderSeq && !isUnmounted) {
      error.value = err?.message || String(err)
    }
  } finally {
    if (seq === renderSeq && !isUnmounted) {
      loading.value = false
    }
  }
}

async function reloadFromDisk() {
  const seq = ++renderSeq
  actionError.value = ''
  if (props.contentType === 'xlsx') {
    await nextTick()
    if (seq !== renderSeq || isUnmounted) return false
    const reloaded = await sheetEditorRef.value?.reloadFromDisk?.()
    return reloaded !== false
  }
  const scrollEl = props.contentType === 'docx' ? docxScrollEl.value : pptxScrollEl.value
  const prevTop = scrollEl?.scrollTop || 0
  const prevLeft = scrollEl?.scrollLeft || 0
  try {
    const buffer = await fetchBytes()
    if (seq !== renderSeq || isUnmounted) return false
    error.value = ''
    if (props.contentType === 'docx') {
      await renderDocx(buffer)
      if (seq !== renderSeq || isUnmounted) return false
    } else if (props.contentType === 'pptx') {
      pptxFailed.value = false
      await nextTick()
      if (seq !== renderSeq || isUnmounted) return false
      try {
        await renderPptx(buffer)
      } catch (err) {
        if (seq !== renderSeq || isUnmounted) return false
        console.warn('pptx reload failed', err)
        pptxFailed.value = true
      }
      if (seq !== renderSeq || isUnmounted) return false
    }
    await nextTick()
    if (seq !== renderSeq || isUnmounted) return false
    const targetScroll = props.contentType === 'docx' ? docxScrollEl.value : pptxScrollEl.value
    if (targetScroll) {
      targetScroll.scrollTop = prevTop
      targetScroll.scrollLeft = prevLeft
    }
    return true
  } catch (err) {
    if (seq === renderSeq && !isUnmounted) {
      actionError.value = err?.message || String(err)
    }
    return false
  }
}

async function openInSystemApp() {
  actionError.value = ''
  try {
    await invoke('open_document_in_default_app', { documentId: props.documentId })
  } catch (err) {
    actionError.value = err?.message || String(err)
  }
}

function handleDirtyChange(dirty) {
  sheetDirty.value = Boolean(dirty)
  emit('dirty-change', Boolean(dirty))
}

function handleSavingChange(saving) {
  sheetSaving.value = Boolean(saving)
}

function handleCanUndoWriteChange(canUndo) {
  sheetCanUndoWrite.value = Boolean(canUndo)
}

function handleSheetSaved(payload) {
  actionError.value = ''
  emit('saved', payload)
}

function handleSheetError(err) {
  const msg = typeof err === 'string' ? err : (err?.message || String(err || ''))
  actionError.value = msg
  if (msg) emit('error', msg)
}

function handleReloadExternalClick() {
  void reloadFromDisk().then((ok) => {
    if (ok) emit('reload-external')
  })
}

function isDirty() {
  if (props.contentType !== 'xlsx') return false
  return Boolean(sheetDirty.value || sheetEditorRef.value?.isDirty?.())
}

async function flushSave() {
  if (props.contentType !== 'xlsx') return true
  return await sheetEditorRef.value?.flushSave?.()
}

function discardChanges() {
  if (props.contentType === 'xlsx') {
    sheetEditorRef.value?.discardChanges?.()
    sheetDirty.value = false
    emit('dirty-change', false)
  }
}

async function undoLastWrite() {
  if (isDirty()) {
    actionError.value = props.ui?.officeUndoDirtyHint || ''
    return
  }
  if (props.contentType === 'xlsx') {
    await sheetEditorRef.value?.undoLastWrite?.()
  }
}

defineExpose({
  isDirty,
  flushSave,
  discardChanges,
  reloadFromDisk,
})

onMounted(() => {
  isUnmounted = false
  void load()
})
watch(() => props.documentId, load)
// Clicking another citation in the same open document re-anchors without reload.
watch(() => props.citation, applyCitation)
onBeforeUnmount(() => {
  isUnmounted = true
  renderSeq += 1
  destroyPptxViewer()
})
</script>

<template>
  <div class="office-viewer" v-bind="testAttrs('office-viewer', { contentType })">
    <OfficeToolbar
      :title="title"
      :content-type="contentType"
      :index-status="indexStatus"
      :is-dirty="sheetDirty"
      :saving="sheetSaving"
      :can-undo-write="sheetCanUndoWrite"
      :external-change="externalChange"
      :ui="ui"
      @open-system="openInSystemApp"
      @reveal="emit('reveal')"
      @reindex="emit('reindex')"
      @save="flushSave"
      @undo-write="undoLastWrite"
      @reload-external="handleReloadExternalClick"
      @dismiss-external="emit('dismiss-external')"
    />

    <div v-if="actionError" class="office-action-error" role="alert">
      <span>{{ actionError }}</span>
      <button
        type="button"
        class="office-action-error-close"
        :aria-label="ui.dismiss || 'Dismiss'"
        @click="actionError = ''"
      >×</button>
    </div>

    <p v-if="loading" class="office-status">{{ ui.loading || 'Loading…' }}</p>
    <p v-else-if="error" class="office-status office-error">{{ error }}</p>

    <!-- pptx: rendered to HTML/SVG by pptx-renderer; the notice is the fallback
         for a deck it cannot lay out (still indexed and askable). -->
    <div v-else-if="contentType === 'pptx' && pptxFailed" class="office-placeholder">
      <div class="office-placeholder-icon" aria-hidden="true">📊</div>
      <p class="office-placeholder-title">{{ title || ui.slidesPreviewUnavailable }}</p>
      <p class="office-placeholder-note">{{ ui.pptxPreviewNote }}</p>
    </div>

    <div v-else-if="contentType === 'pptx'" ref="pptxScrollEl" class="office-pptx-scroll">
      <div ref="pptxHost" class="office-pptx-host" v-bind="testAttrs('office-pptx-host')"></div>
      <OfficeSelectionBar
        :host-el="pptxHost"
        :bounds-el="pptxScrollEl"
        :content-type="contentType"
        :document-id="documentId"
        :ui="ui"
        @ask-selection="emit('ask-selection', $event)"
      />
    </div>

    <!-- docx: rendered by docx-preview into this host. -->
    <div v-else-if="contentType === 'docx'" ref="docxScrollEl" class="office-docx-scroll">
      <div ref="docxHost" class="office-docx-host" v-bind="testAttrs('office-docx-host')"></div>
      <OfficeSelectionBar
        :host-el="docxHost"
        :bounds-el="docxScrollEl"
        :content-type="contentType"
        :document-id="documentId"
        :ui="ui"
        @ask-selection="emit('ask-selection', $event)"
      />
    </div>

    <!-- xlsx: Rust-paged virtual-scroll spreadsheet editor. -->
    <OfficeSheetEditor
      v-else-if="contentType === 'xlsx'"
      ref="sheetEditorRef"
      :document-id="documentId"
      :citation="citation"
      :ui="ui"
      @dirty-change="handleDirtyChange"
      @saving-change="handleSavingChange"
      @can-undo-write-change="handleCanUndoWriteChange"
      @ask-selection="emit('ask-selection', $event)"
      @saved="handleSheetSaved"
      @error="handleSheetError"
    />
  </div>
</template>

<style scoped>
.office-viewer {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--bg-base, var(--bg-panel));
}

.office-action-error {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 6px 14px;
  background: rgba(224, 106, 106, 0.14);
  border-bottom: 1px solid rgba(224, 106, 106, 0.3);
  color: #ffb3b3;
  font-size: 12px;
}

.office-action-error-close {
  border: none;
  background: transparent;
  color: inherit;
  cursor: pointer;
  font-size: 15px;
  line-height: 1;
  padding: 2px 4px;
}

.office-status {
  padding: 24px;
  color: var(--text-muted, var(--text-secondary));
  font-size: 14px;
}

.office-error {
  color: var(--danger, #e06a6a);
}

.office-placeholder {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  color: var(--text-muted, var(--text-secondary));
  padding: 24px;
  text-align: center;
}

.office-placeholder-icon {
  font-size: 40px;
}

.office-placeholder-title {
  font-size: 16px;
  color: var(--text-primary);
  margin: 0;
}

.office-placeholder-note {
  font-size: 13px;
  margin: 0;
  max-width: 420px;
}

.office-docx-scroll,
.office-pptx-scroll {
  position: relative;
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 16px;
}

/* Slides carry their own (usually light) backgrounds; centre them on the app's
   surface and let each scale down to the pane instead of forcing a sideways
   scroll on a narrow window. */
.office-pptx-host {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 16px;
}

.office-pptx-host :deep(svg),
.office-pptx-host :deep(img) {
  max-width: 100%;
}

/* docx-preview emits its own light-themed page; keep it on a neutral surface. */
.office-docx-host {
  display: flex;
  flex-direction: column;
  align-items: center;
}

.office-docx-host :deep(.docx-wrapper) {
  background: transparent;
  padding: 0;
}

/* Evidence anchoring: the paragraph (docx) or slide/match (pptx) a chat
   citation points at. Sustained tint so it stays findable after the scroll,
   plus a one-shot pulse to catch the eye on arrival. */
.office-docx-host :deep(.office-cite-hit),
.office-pptx-host :deep(.office-cite-hit) {
  background: rgba(240, 181, 74, 0.28);
  border-radius: 3px;
  box-shadow: 0 0 0 3px rgba(240, 181, 74, 0.28);
}

.office-pptx-host :deep([data-slide-index].office-cite-hit) {
  background: transparent;
  box-shadow: 0 0 0 3px rgba(240, 181, 74, 0.7), 0 8px 24px rgba(240, 181, 74, 0.2);
}

.office-docx-host :deep(.office-cite-hit),
.office-pptx-host :deep(.office-cite-hit) {
  animation: office-cite-pulse 1.1s ease-out 1;
}

@keyframes office-cite-pulse {
  0% {
    background: rgba(240, 181, 74, 0.55);
  }
}

@media (prefers-reduced-motion: reduce) {
  .office-docx-host :deep(.office-cite-hit),
  .office-pptx-host :deep(.office-cite-hit) {
    animation: none;
  }
}
</style>

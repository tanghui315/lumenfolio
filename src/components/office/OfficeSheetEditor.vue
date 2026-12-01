<script setup>
import { ref, shallowRef, computed, watch, onMounted, onBeforeUnmount, nextTick } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { testAttrs } from '../../testAttrs.js'
import {
  columnIndexToLetters,
  computeViewRowOrder,
  computeWindowTiles,
  formatCellAddress,
  formatRangeAddress,
  formatSelectionAsMarkdown,
  parseSheetCitation,
} from '../../office/sheetHelpers.js'
import {
  createFormulaEvaluator,
  isFormulaInput,
} from '../../office/formulaPreview.js'

const WINDOW_ROWS = 200
const WINDOW_COLS = 60
const ROW_HEIGHT = 28
const DEFAULT_COL_WIDTH = 128
const ROW_HEAD_WIDTH = 56
const OVERSCAN_ROWS = 8
const OVERSCAN_COLS = 4
const MAX_VIEW_FILTER_ROWS = 5000

const props = defineProps({
  documentId: { type: String, required: true },
  citation: { type: Object, default: null },
  ui: { type: Object, required: true },
})

const emit = defineEmits([
  'dirty-change',
  'saving-change',
  'can-undo-write-change',
  'ask-selection',
  'saved',
  'error',
])

const viewportRef = ref(null)
const inlineInputRef = ref(null)

const loading = ref(false)
const loadingWindow = ref(false)
const saving = ref(false)
const loadError = ref('')

const sheetNames = ref([])
const activeSheet = ref('')
const lastModified = ref(null)
const fileSize = ref(0)
const hasUndoBackup = ref(false)

// Per-sheet window caches: Map<sheetName, SheetCache>
const sheetCaches = shallowRef(new Map())
// Pending unsaved cell edits: Map<`${sheet}!${cell}`, EditEntry>
const pendingEdits = ref(new Map())
// Evaluated uncached disk formulas: Map<`${sheet}!${row},${col}`, string>
const evaluatedDiskFormulas = ref(new Map())
// Live formula overrides when pendingEdits exist: Map<`${sheet}!${row},${col}`, string>
const liveFormulaOverrides = ref(new Map())
const undoStack = ref([])
const redoStack = ref([])

// Active selection & editing
const activeCell = ref({ row: 1, col: 1 })
const selectionEndpoints = ref({ r1: 1, c1: 1, r2: 1, c2: 1 })
const selectionRange = ref({ startRow: 1, startCol: 1, endRow: 1, endCol: 1 })
const draggingSelection = ref(false)
const editingCell = ref(null) // { sheet, row, col, draft }
const formulaBarDraft = ref('')
const formulaBarFocused = ref(false)
const formulaBarEditTarget = ref(null) // { sheet, row, col } | null
let formulaBarCancelling = false

// View-only sort/filter (never dirties the file)
const sortState = ref({ col: 0, dir: '' }) // '' | 'asc' | 'desc'
const filterState = ref({ col: 0, query: '' })
const filterInputDraft = ref('')

// Citation highlight: { sheet, kind, startRow, endRow, startCol, endCol } | null
const citedTarget = ref(null)

// Virtual viewport scroll geometry
const scrollTop = ref(0)
const scrollLeft = ref(0)
const viewportWidth = ref(800)
const viewportHeight = ref(500)
let scrollRafId = 0
let resizeObserver = null
let formulaEvaluator = null
let activeCommitPromise = Promise.resolve()

const hasUncommittedInlineEdit = computed(() => {
  if (!editingCell.value) return false
  const { sheet, row, col, draft } = editingCell.value
  return String(draft ?? '') !== String(getCellRawInput(sheet, row, col) ?? '')
})

const hasUncommittedFormulaBarEdit = computed(() => {
  const target = formulaBarEditTarget.value
  if (!formulaBarFocused.value || !target?.sheet) return false
  return String(formulaBarDraft.value ?? '') !== String(getCellRawInput(target.sheet, target.row, target.col) ?? '')
})

const dirty = computed(() => (
  pendingEdits.value.size > 0
  || hasUncommittedInlineEdit.value
  || hasUncommittedFormulaBarEdit.value
))

watch(dirty, (val) => emit('dirty-change', val), { immediate: true })
watch(saving, (val) => emit('saving-change', val), { immediate: true })
watch(hasUndoBackup, (val) => emit('can-undo-write-change', val), { immediate: true })

// In-flight window deduplication keyed by `${gen}:${sheetName}:${rPage},${cPage}`
const inFlightWindows = new Map()
let cacheGeneration = 0

function getSheetCache(sheetName = activeSheet.value) {
  return sheetCaches.value.get(sheetName) || null
}

function makeEmptySheetCache() {
  return {
    totalRows: 0,
    totalCols: 0,
    cells: new Map(),
    merges: [],
    mergeTopLeft: new Map(),
    mergeCovered: new Map(),
    colWidths: new Map(),
    loadedPages: new Set(),
  }
}

function triggerCacheReactivity() {
  sheetCaches.value = new Map(sheetCaches.value)
}

function rebuildMergeMaps(cache) {
  const topLeft = new Map()
  const covered = new Map()
  for (const merge of cache.merges) {
    const r1 = Number(merge.startRow)
    const c1 = Number(merge.startCol)
    const r2 = Number(merge.endRow)
    const c2 = Number(merge.endCol)
    if (!r1 || !c1 || r2 < r1 || c2 < c1) continue
    topLeft.set(`${r1},${c1}`, { startRow: r1, startCol: c1, endRow: r2, endCol: c2 })
    for (let r = r1; r <= r2; r += 1) {
      for (let c = c1; c <= c2; c += 1) {
        if (r !== r1 || c !== c1) covered.set(`${r},${c}`, `${r1},${c1}`)
      }
    }
  }
  cache.mergeTopLeft = topLeft
  cache.mergeCovered = covered
}

function excelWidthToPx(widthChars) {
  const num = Number(widthChars)
  if (!Number.isFinite(num) || num <= 0) return DEFAULT_COL_WIDTH
  return Math.max(64, Math.min(340, Math.round(num * 8 + 16)))
}

const currentCache = computed(() => getSheetCache(activeSheet.value))

const displayRowCount = computed(() => {
  const total = currentCache.value?.totalRows || 0
  return Math.max(total + 10, 40)
})

const displayColCount = computed(() => {
  const total = currentCache.value?.totalCols || 0
  return Math.max(total + 4, 16)
})

const colWidthsPx = computed(() => {
  const cache = currentCache.value
  const count = displayColCount.value
  const widths = new Array(count + 1)
  const offsets = new Array(count + 2)
  offsets[1] = 0
  for (let c = 1; c <= count; c += 1) {
    const w = cache?.colWidths.get(c) || DEFAULT_COL_WIDTH
    widths[c] = w
    offsets[c + 1] = offsets[c] + w
  }
  return { widths, offsets, totalWidth: offsets[count + 1] || 0 }
})

const viewSortOrFilterActive = computed(
  () => Boolean(sortState.value.dir && sortState.value.col > 0) || Boolean(filterState.value.query.trim() && filterState.value.col > 0),
)

function getRawCellEntry(sheet, row, col) {
  const address = formatCellAddress(row, col)
  const pending = pendingEdits.value.get(`${sheet}!${address}`)
  if (pending) return pending
  const cache = getSheetCache(sheet)
  return cache?.cells.get(`${row},${col}`) || null
}

function getCellRawInput(sheet, row, col) {
  const address = formatCellAddress(row, col)
  const pending = pendingEdits.value.get(`${sheet}!${address}`)
  if (pending) return pending.value
  const base = getSheetCache(sheet)?.cells.get(`${row},${col}`)
  if (!base) return ''
  if (base.formula) return base.formula
  return base.rawValue ?? base.displayValue ?? ''
}

function getCellDisplay(sheet, row, col) {
  const address = formatCellAddress(row, col)
  const pending = pendingEdits.value.get(`${sheet}!${address}`)
  if (pending) return pending.displayValue ?? pending.value ?? ''
  const base = getSheetCache(sheet)?.cells.get(`${row},${col}`)
  if (!base) return ''
  if (base.formula) {
    if (pendingEdits.value.size > 0) {
      const live = liveFormulaOverrides.value.get(`${sheet}!${row},${col}`)
      if (live !== undefined) return live
    }
    if (!base.displayValue) {
      const evaluated = evaluatedDiskFormulas.value.get(`${sheet}!${row},${col}`)
      if (evaluated !== undefined) return evaluated
    }
  }
  return base.displayValue ?? base.rawValue ?? ''
}

// View row mapping (keeps row 1 header pinned when sorting/filtering multi-row sheets)
const viewRowIndices = computed(() => {
  const totalPopulated = currentCache.value?.totalRows || 0
  if (!viewSortOrFilterActive.value || totalPopulated === 0) return null
  const sheet = activeSheet.value
  return computeViewRowOrder({
    totalRows: totalPopulated,
    sortCol: sortState.value.col,
    sortDir: sortState.value.dir,
    filterCol: filterState.value.col,
    filterQuery: filterState.value.query,
    getCellDisplay: (r, c) => getCellDisplay(sheet, r, c),
    maxRows: MAX_VIEW_FILTER_ROWS,
  })
})

const effectiveRowCount = computed(() => (
  viewRowIndices.value ? viewRowIndices.value.length : displayRowCount.value
))

function displayIdxToOrigRow(displayIdx) {
  if (!viewRowIndices.value) return displayIdx + 1
  return viewRowIndices.value[displayIdx] ?? (displayIdx + 1)
}

function origRowToDisplayIdx(origRow) {
  if (!viewRowIndices.value) return origRow - 1
  return viewRowIndices.value.indexOf(origRow)
}

watch(viewRowIndices, (rows) => {
  if (!rows || !rows.length) return
  if (!rows.includes(activeCell.value.row)) {
    const fallbackRow = rows.length > 1 ? rows[1] : rows[0]
    selectCell(fallbackRow, activeCell.value.col)
  }
})

const totalGridHeight = computed(() => effectiveRowCount.value * ROW_HEIGHT)
const totalGridWidth = computed(() => colWidthsPx.value.totalWidth)

const visibleRowBounds = computed(() => {
  const start = Math.max(0, Math.floor(scrollTop.value / ROW_HEIGHT) - OVERSCAN_ROWS)
  const visibleCount = Math.ceil((viewportHeight.value || 500) / ROW_HEIGHT)
  const end = Math.min(effectiveRowCount.value - 1, start + visibleCount + OVERSCAN_ROWS * 2)
  return { start, end: Math.max(start, end) }
})

const visibleColBounds = computed(() => {
  const { offsets } = colWidthsPx.value
  const leftEdge = Math.max(0, scrollLeft.value)
  const rightEdge = leftEdge + (viewportWidth.value || 800)
  const maxCol = displayColCount.value

  let start = 1
  while (start < maxCol && (offsets[start + 1] ?? 0) < leftEdge) start += 1
  start = Math.max(1, start - OVERSCAN_COLS)

  let end = start
  while (end < maxCol && (offsets[end] ?? 0) < rightEdge) end += 1
  end = Math.min(maxCol, end + OVERSCAN_COLS)
  return { start, end }
})

const visibleRows = computed(() => {
  const out = []
  const { start, end } = visibleRowBounds.value
  for (let idx = start; idx <= end; idx += 1) {
    out.push({
      displayIdx: idx,
      origRow: displayIdxToOrigRow(idx),
      top: idx * ROW_HEIGHT,
    })
  }
  return out
})

const visibleCols = computed(() => {
  const out = []
  const { start, end } = visibleColBounds.value
  const { widths, offsets } = colWidthsPx.value
  for (let c = start; c <= end; c += 1) {
    out.push({
      col: c,
      letter: columnIndexToLetters(c),
      left: offsets[c] ?? 0,
      width: widths[c] ?? DEFAULT_COL_WIDTH,
    })
  }
  return out
})

function buildVisibleCellItem(sheet, cache, r, c, left, top, width, height) {
  const address = formatCellAddress(r, c)
  const pending = pendingEdits.value.get(`${sheet}!${address}`)
  const base = cache?.cells.get(`${r},${c}`)
  const display = getCellDisplay(sheet, r, c)
  const hasFormula = Boolean(pending ? (pending.formula || isFormulaInput(pending.value)) : base?.formula)
  return {
    key: `${r},${c}`,
    row: r,
    col: c,
    address,
    left,
    top,
    width,
    height,
    display,
    bold: Boolean(base?.bold),
    italic: Boolean(base?.italic),
    align: base?.align || '',
    hasFormula,
    isDirtyCell: Boolean(pending),
    isActive: activeCell.value.row === r && activeCell.value.col === c,
    isSelected: isCellInSelection(r, c),
    isCited: isCellCited(sheet, r, c),
  }
}

const visibleCells = computed(() => {
  const sheet = activeSheet.value
  const cache = currentCache.value
  const { offsets } = colWidthsPx.value
  const useMerges = !viewRowIndices.value
  const result = []
  const renderedMergeAnchors = new Set()

  for (const rowItem of visibleRows.value) {
    const r = rowItem.origRow
    for (const colItem of visibleCols.value) {
      const c = colItem.col
      if (useMerges && cache?.mergeCovered.has(`${r},${c}`)) continue

      const merge = useMerges ? cache?.mergeTopLeft.get(`${r},${c}`) : null
      let cellWidth = colItem.width
      let cellHeight = ROW_HEIGHT
      if (merge) {
        renderedMergeAnchors.add(`${merge.startRow},${merge.startCol}`)
        cellWidth = (offsets[merge.endCol + 1] ?? (colItem.left + colItem.width)) - colItem.left
        cellHeight = (merge.endRow - merge.startRow + 1) * ROW_HEIGHT
      }
      result.push(buildVisibleCellItem(sheet, cache, r, c, colItem.left, rowItem.top, cellWidth, cellHeight))
    }
  }

  // Render merged cells whose top-left anchor scrolled above/left of overscan bounds
  // while their spanned body still intersects the visible viewport.
  if (useMerges && cache?.merges?.length) {
    const visR1 = visibleRowBounds.value.start + 1
    const visR2 = visibleRowBounds.value.end + 1
    const visC1 = visibleColBounds.value.start
    const visC2 = visibleColBounds.value.end
    for (const merge of cache.merges) {
      const anchorKey = `${merge.startRow},${merge.startCol}`
      if (renderedMergeAnchors.has(anchorKey)) continue
      if (merge.endRow < visR1 || merge.startRow > visR2 || merge.endCol < visC1 || merge.startCol > visC2) {
        continue
      }
      renderedMergeAnchors.add(anchorKey)
      const left = offsets[merge.startCol] ?? 0
      const width = (offsets[merge.endCol + 1] ?? (left + DEFAULT_COL_WIDTH)) - left
      const top = (merge.startRow - 1) * ROW_HEIGHT
      const height = (merge.endRow - merge.startRow + 1) * ROW_HEIGHT
      result.push(buildVisibleCellItem(sheet, cache, merge.startRow, merge.startCol, left, top, width, height))
    }
  }
  return result
})

const activeAddress = computed(() => formatCellAddress(activeCell.value.row, activeCell.value.col))

const activeSelectionLabel = computed(() => {
  const { startRow, startCol, endRow, endCol } = selectionRange.value
  return formatRangeAddress(startRow, startCol, endRow, endCol) || activeAddress.value
})

const activeFormulaPreview = computed(() => {
  const sheet = activeSheet.value
  const { row, col } = activeCell.value
  const raw = getCellRawInput(sheet, row, col)
  if (!isFormulaInput(raw)) return ''
  return getCellDisplay(sheet, row, col)
})

const hasMultiCellSelection = computed(() => {
  const { startRow, startCol, endRow, endCol } = selectionRange.value
  return startRow !== endRow || startCol !== endCol
})

const sheetDimensionsLabel = computed(() => {
  const rows = currentCache.value?.totalRows || 0
  const cols = currentCache.value?.totalCols || 0
  return String(props.ui.officeSheetDims || '')
    .replace('{rows}', String(rows))
    .replace('{cols}', String(cols))
})

function isCellInSelection(row, col) {
  const { startRow, startCol, endRow, endCol } = selectionRange.value
  if (!viewRowIndices.value) {
    return row >= startRow && row <= endRow && col >= startCol && col <= endCol
  }
  if (col < startCol || col > endCol) return false
  const dRow = origRowToDisplayIdx(row)
  if (dRow < 0) return false
  const { r1, r2 } = selectionEndpoints.value
  const d1 = origRowToDisplayIdx(r1)
  const d2 = origRowToDisplayIdx(r2)
  if (d1 < 0 || d2 < 0) return row === activeCell.value.row
  return dRow >= Math.min(d1, d2) && dRow <= Math.max(d1, d2)
}

function isCellCited(sheet, row, col) {
  const target = citedTarget.value
  if (!target || target.sheet !== sheet) return false
  if (target.kind === 'row') return row === target.startRow
  if (target.kind === 'cell' || target.kind === 'range') {
    return row >= target.startRow && row <= target.endRow && col >= target.startCol && col <= target.endCol
  }
  return false
}

function syncFormulaBarFromActiveCell() {
  if (formulaBarFocused.value) return
  formulaBarDraft.value = getCellRawInput(activeSheet.value, activeCell.value.row, activeCell.value.col)
}

watch([activeSheet, activeCell], syncFormulaBarFromActiveCell, { immediate: true })

async function getFormulaEvaluator() {
  if (!formulaEvaluator) {
    formulaEvaluator = await createFormulaEvaluator({
      activeSheet: activeSheet.value,
      getCell: (sheet, r, c) => getRawCellEntry(sheet, r, c),
      getSheetBounds: (sheet) => {
        const cache = getSheetCache(sheet)
        return {
          rows: Math.max(1, cache?.totalRows || 200),
          cols: Math.max(1, cache?.totalCols || 60),
        }
      },
      ensureLoaded: async (deps) => {
        for (const dep of deps) {
          const targetSheet = dep.sheet || activeSheet.value
          if (!targetSheet || (sheetNames.value.length && !sheetNames.value.includes(targetSheet))) {
            continue
          }
          try {
            if (dep.from && dep.to) {
              const cache = getSheetCache(targetSheet)
              const maxR = Math.max(1, (cache?.totalRows || 0) + 10, 200)
              const maxC = Math.max(1, (cache?.totalCols || 0) + 4, 60)
              const r1 = Math.max(1, Math.min(Number(dep.from.row) || 1, maxR))
              const c1 = Math.max(1, Math.min(Number(dep.from.col) || 1, maxC))
              const r2 = Math.max(r1, Math.min(Number(dep.to.row) || r1, maxR))
              const c2 = Math.max(c1, Math.min(Number(dep.to.col) || c1, maxC))
              await ensureRangeLoaded(targetSheet, r1, c1, r2, c2)
            } else if (dep.row != null && dep.col != null) {
              const r = Number(dep.row)
              const c = Number(dep.col)
              if (r >= 1 && r <= 1_048_576 && c >= 1 && c <= 16_384) {
                await ensureCellWindowLoaded(targetSheet, r, c)
              }
            }
          } catch {
            // Ignore unreachable cross-sheet/external dependencies during live preview.
          }
        }
      },
    })
  }
  return formulaEvaluator
}

async function fetchWindow(sheetName, rowStart, colStart, { force = false } = {}) {
  const gen = cacheGeneration
  const targetSheet = sheetName || activeSheet.value || ''
  const rPage = Math.floor((Math.max(1, rowStart) - 1) / WINDOW_ROWS) * WINDOW_ROWS + 1
  const cPage = Math.floor((Math.max(1, colStart) - 1) / WINDOW_COLS) * WINDOW_COLS + 1
  const pageKey = `${rPage},${cPage}`
  const flightKey = `${gen}:${targetSheet}:${pageKey}`

  const existingCache = sheetCaches.value.get(targetSheet)
  if (!force && existingCache?.loadedPages.has(pageKey)) return existingCache
  if (!force && inFlightWindows.has(flightKey)) return inFlightWindows.get(flightKey)

  const reqPromise = (async () => {
    loadingWindow.value = true
    try {
      const payload = await invoke('read_xlsx_sheet_window', {
        documentId: props.documentId,
        sheetName: targetSheet || null,
        rowStart: rPage,
        rowCount: WINDOW_ROWS,
        colStart: cPage,
        colCount: WINDOW_COLS,
      })

      if (gen !== cacheGeneration) {
        return getSheetCache(payload?.activeSheet || targetSheet)
      }

      const resolvedName = payload.activeSheet || targetSheet
      if (Array.isArray(payload.sheetNames)) {
        sheetNames.value = payload.sheetNames
      }
      if (
        resolvedName
        && (!activeSheet.value || (Array.isArray(payload.sheetNames) && !payload.sheetNames.includes(activeSheet.value)))
      ) {
        activeSheet.value = resolvedName
      }
      if (payload.modified != null) lastModified.value = payload.modified
      if (payload.fileSize != null) fileSize.value = payload.fileSize

      let targetCache = sheetCaches.value.get(resolvedName)
      if (!targetCache) {
        targetCache = makeEmptySheetCache()
        sheetCaches.value.set(resolvedName, targetCache)
      }
      targetCache.totalRows = Number(payload.totalRows || 0)
      targetCache.totalCols = Number(payload.totalCols || 0)

      if (Array.isArray(payload.columnWidths)) {
        for (const item of payload.columnWidths) {
          if (item?.col) targetCache.colWidths.set(Number(item.col), excelWidthToPx(item.width))
        }
      }

      if (Array.isArray(payload.merges)) {
        const mergeKeys = new Set(targetCache.merges.map((m) => `${m.startRow},${m.startCol},${m.endRow},${m.endCol}`))
        for (const m of payload.merges) {
          const mk = `${m.startRow},${m.startCol},${m.endRow},${m.endCol}`
          if (!mergeKeys.has(mk)) {
            targetCache.merges.push(m)
            mergeKeys.add(mk)
          }
        }
        rebuildMergeMaps(targetCache)
      }

      const uncachedFormulaCells = []
      const windowFormulaCells = []
      if (Array.isArray(payload.cells)) {
        for (const cell of payload.cells) {
          targetCache.cells.set(`${cell.row},${cell.col}`, cell)
          if (cell.formula) {
            windowFormulaCells.push(cell)
            if (!cell.displayValue) uncachedFormulaCells.push(cell)
          }
        }
      }

      targetCache.loadedPages.add(pageKey)
      triggerCacheReactivity()

      if (uncachedFormulaCells.length) {
        void evaluateUncachedCells(resolvedName, uncachedFormulaCells, gen)
      }
      if (pendingEdits.value.size > 0 && windowFormulaCells.length) {
        void reevaluateDependentPendingFormulas(gen)
      }
      return targetCache
    } finally {
      if (inFlightWindows.get(flightKey) === reqPromise) {
        inFlightWindows.delete(flightKey)
      }
      if (gen === cacheGeneration) {
        loadingWindow.value = false
      }
    }
  })()

  inFlightWindows.set(flightKey, reqPromise)
  return reqPromise
}

function shouldOverrideFormulaDisplay(cell, res) {
  if (res.ok) return true
  if (!cell.displayValue) return true
  return res.error !== '#NAME?' && res.error !== '#ERROR!'
}

async function evaluateUncachedCells(sheet, cells, gen = cacheGeneration) {
  try {
    const evaluator = await getFormulaEvaluator()
    if (gen !== cacheGeneration) return
    const nextMap = new Map(evaluatedDiskFormulas.value)
    for (const cell of cells) {
      try {
        const res = await evaluator.evaluate(cell.formula, { row: cell.row, col: cell.col, sheet })
        if (gen !== cacheGeneration) return
        if (shouldOverrideFormulaDisplay(cell, res)) {
          nextMap.set(`${sheet}!${cell.row},${cell.col}`, res.displayValue)
        }
      } catch {
        // Skip failing formula cell.
      }
    }
    if (gen === cacheGeneration) {
      evaluatedDiskFormulas.value = nextMap
    }
  } catch {
    // Formula preview errors are non-fatal for table display.
  }
}

async function ensureCellWindowLoaded(sheet, row, col) {
  const rStart = Math.max(1, row)
  const cStart = Math.max(1, col)
  await fetchWindow(sheet, rStart, cStart)
}

async function ensureRangeLoaded(sheet, startRow, startCol, endRow, endCol) {
  const tiles = computeWindowTiles(
    startRow,
    startCol,
    endRow,
    endCol,
    WINDOW_ROWS,
    WINDOW_COLS,
  )
  await Promise.all(tiles.map((tile) => fetchWindow(sheet, tile.rowStart, tile.colStart)))
}

async function ensureVisibleWindowsLoaded() {
  const sheet = activeSheet.value
  if (!sheet) return
  const c1 = visibleColBounds.value.start
  const c2 = visibleColBounds.value.end
  if (!viewRowIndices.value) {
    const r1 = Math.max(1, visibleRows.value[0]?.origRow || 1)
    const r2 = Math.max(r1, visibleRows.value[visibleRows.value.length - 1]?.origRow || r1)
    await ensureRangeLoaded(sheet, r1, c1, r2, c2)
    return
  }
  const rowPages = new Set(
    visibleRows.value.map((item) => Math.floor((Math.max(1, item.origRow) - 1) / WINDOW_ROWS) * WINDOW_ROWS + 1),
  )
  if (!rowPages.size) rowPages.add(1)
  const colTiles = computeWindowTiles(1, c1, 1, c2, WINDOW_ROWS, WINDOW_COLS)
  await Promise.all(
    [...rowPages].flatMap((rStart) => colTiles.map((ct) => fetchWindow(sheet, rStart, ct.colStart))),
  )
}

async function refreshBackupAvailability() {
  try {
    const list = await invoke('list_office_backups', { documentId: props.documentId })
    hasUndoBackup.value = Array.isArray(list) && list.length > 0
  } catch {
    hasUndoBackup.value = false
  }
}

async function loadInitial({ preserveSheet = false } = {}) {
  const gen = ++cacheGeneration
  inFlightWindows.clear()
  loading.value = true
  loadError.value = ''
  formulaEvaluator = null
  if (!preserveSheet) {
    activeSheet.value = ''
    sheetNames.value = []
    citedTarget.value = null
    sortState.value = { col: 0, dir: '' }
    filterState.value = { col: 0, query: '' }
    filterInputDraft.value = ''
  }
  sheetCaches.value = new Map()
  evaluatedDiskFormulas.value = new Map()
  liveFormulaOverrides.value = new Map()

  try {
    await fetchWindow(preserveSheet ? activeSheet.value : '', 1, 1, { force: true })
    if (gen !== cacheGeneration) return
    await refreshBackupAvailability()
    if (gen !== cacheGeneration) return
    syncFormulaBarFromActiveCell()
    if (props.citation?.documentId === props.documentId && props.citation?.quote) {
      await applyCitation(props.citation)
    }
  } catch (err) {
    if (gen === cacheGeneration) {
      loadError.value = err?.message || String(err)
      emit('error', loadError.value)
    }
  } finally {
    if (gen === cacheGeneration) {
      loading.value = false
    }
  }
}

async function selectSheet(name) {
  if (!name || name === activeSheet.value) return
  await commitInlineEdit()
  await commitFormulaBar()
  activeSheet.value = name
  sortState.value = { col: 0, dir: '' }
  filterState.value = { col: 0, query: '' }
  filterInputDraft.value = ''
  activeCell.value = { row: 1, col: 1 }
  selectionRange.value = { startRow: 1, startCol: 1, endRow: 1, endCol: 1 }
  if (viewportRef.value) {
    viewportRef.value.scrollTop = 0
    viewportRef.value.scrollLeft = 0
  }
  scrollTop.value = 0
  scrollLeft.value = 0
  await fetchWindow(name, 1, 1)
  syncFormulaBarFromActiveCell()
}

function onViewportScroll() {
  if (scrollRafId) return
  scrollRafId = window.requestAnimationFrame(() => {
    scrollRafId = 0
    const el = viewportRef.value
    if (!el) return
    scrollTop.value = el.scrollTop
    scrollLeft.value = el.scrollLeft
    void ensureVisibleWindowsLoaded()
  })
}

function selectCell(row, col, { extend = false } = {}) {
  const r = Math.max(1, Math.min(row, displayRowCount.value))
  const c = Math.max(1, Math.min(col, displayColCount.value))
  if (extend) {
    selectionEndpoints.value = { r1: activeCell.value.row, c1: activeCell.value.col, r2: r, c2: c }
    selectionRange.value = {
      startRow: Math.min(activeCell.value.row, r),
      startCol: Math.min(activeCell.value.col, c),
      endRow: Math.max(activeCell.value.row, r),
      endCol: Math.max(activeCell.value.col, c),
    }
  } else {
    activeCell.value = { row: r, col: c }
    selectionEndpoints.value = { r1: r, c1: c, r2: r, c2: c }
    selectionRange.value = { startRow: r, startCol: c, endRow: r, endCol: c }
  }
}

function onCellMouseDown(cell, event) {
  if (formulaBarEditTarget.value) {
    void commitFormulaBar({ keepFocus: false })
  }
  if (editingCell.value && (editingCell.value.row !== cell.row || editingCell.value.col !== cell.col)) {
    void commitInlineEdit()
  }
  if (event.shiftKey) {
    selectCell(cell.row, cell.col, { extend: true })
    return
  }
  selectCell(cell.row, cell.col)
  draggingSelection.value = true
}

function onCellMouseEnter(cell) {
  if (!draggingSelection.value) return
  selectCell(cell.row, cell.col, { extend: true })
}

function onWindowMouseUp() {
  draggingSelection.value = false
}

function startInlineEdit(row, col, initialValue = null) {
  const sheet = activeSheet.value
  const current = initialValue !== null ? initialValue : getCellRawInput(sheet, row, col)
  editingCell.value = { sheet, row, col, draft: String(current ?? '') }
  formulaBarDraft.value = editingCell.value.draft
  void nextTick(() => {
    const inputEl = Array.isArray(inlineInputRef.value) ? inlineInputRef.value[0] : inlineInputRef.value
    inputEl?.focus?.()
    if (initialValue === null) inputEl?.select?.()
  })
}

async function applyCellMutation(sheet, row, col, nextValue, { recordUndo = true } = {}) {
  const address = formatCellAddress(row, col)
  if (!address) return
  const key = `${sheet}!${address}`
  const prevValue = getCellRawInput(sheet, row, col)
  const normalizedNext = String(nextValue ?? '')
  if (prevValue === normalizedNext) return

  if (recordUndo) {
    undoStack.value.push({ sheet, row, col, address, prevValue, nextValue: normalizedNext })
    redoStack.value = []
  }

  const base = getSheetCache(sheet)?.cells.get(`${row},${col}`)
  const baseRaw = base?.formula || base?.rawValue || ''

  const nextPending = new Map(pendingEdits.value)
  if (normalizedNext === baseRaw) {
    nextPending.delete(key)
    pendingEdits.value = nextPending
  } else {
    let displayValue = normalizedNext
    let cachedValue
    const isFormula = isFormulaInput(normalizedNext)
    if (isFormula) {
      try {
        const evaluator = await getFormulaEvaluator()
        const res = await evaluator.evaluate(normalizedNext, { row, col, sheet })
        displayValue = res.displayValue
        cachedValue = res.cachedValue
      } catch {
        displayValue = normalizedNext
        cachedValue = undefined
      }
    }
    nextPending.set(key, {
      sheet,
      cell: address,
      row,
      col,
      value: normalizedNext,
      formula: isFormula ? normalizedNext : '',
      cachedValue,
      displayValue,
    })
    pendingEdits.value = nextPending
  }

  await reevaluateDependentPendingFormulas()
  syncFormulaBarFromActiveCell()
}

async function reevaluateDependentPendingFormulas(gen = cacheGeneration) {
  if (gen !== cacheGeneration) return
  const entries = [...pendingEdits.value.entries()].filter(([, entry]) => isFormulaInput(entry.value))
  const hasAnyPending = pendingEdits.value.size > 0
  if (!hasAnyPending) {
    if (liveFormulaOverrides.value.size > 0) {
      liveFormulaOverrides.value = new Map()
    }
    if (evaluatedDiskFormulas.value.size === 0) return
  }

  let evaluator = null
  try {
    evaluator = await getFormulaEvaluator()
  } catch {
    return
  }
  if (gen !== cacheGeneration) return

  if (entries.length) {
    const nextPending = new Map(pendingEdits.value)
    for (const [key, entry] of entries) {
      try {
        const res = await evaluator.evaluate(entry.value, { row: entry.row, col: entry.col, sheet: entry.sheet })
        if (gen !== cacheGeneration) return
        nextPending.set(key, { ...entry, displayValue: res.displayValue, cachedValue: res.cachedValue })
      } catch {
        // Keep existing display value if dependent preview fails.
      }
    }
    if (gen === cacheGeneration) {
      pendingEdits.value = nextPending
    }
  }

  const nextLive = new Map()
  const nextUncached = new Map(evaluatedDiskFormulas.value)
  for (const [sheetName, cache] of sheetCaches.value.entries()) {
    const formulaCells = [...cache.cells.values()].filter((c) => c.formula)
    for (const cell of formulaCells) {
      try {
        const res = await evaluator.evaluate(cell.formula, { row: cell.row, col: cell.col, sheet: sheetName })
        if (gen !== cacheGeneration) return
        if (!shouldOverrideFormulaDisplay(cell, res)) continue
        const key = `${sheetName}!${cell.row},${cell.col}`
        if (hasAnyPending) {
          nextLive.set(key, res.displayValue)
        }
        if (!cell.displayValue) {
          nextUncached.set(key, res.displayValue)
        }
      } catch {
        // Skip failing formula preview.
      }
    }
  }
  if (gen === cacheGeneration) {
    liveFormulaOverrides.value = nextLive
    evaluatedDiskFormulas.value = nextUncached
  }
}

function enqueueCommit(promise) {
  const next = activeCommitPromise.catch(() => {}).then(() => promise)
  activeCommitPromise = next
  return next
}

function commitInlineEdit() {
  if (!editingCell.value) return activeCommitPromise
  const { sheet, row, col, draft } = editingCell.value
  editingCell.value = null
  return enqueueCommit(applyCellMutation(sheet, row, col, draft))
}

function cancelInlineEdit() {
  editingCell.value = null
  syncFormulaBarFromActiveCell()
}

function onFormulaBarFocus() {
  formulaBarFocused.value = true
  formulaBarEditTarget.value = activeSheet.value
    ? { sheet: activeSheet.value, row: activeCell.value.row, col: activeCell.value.col }
    : null
}

function cancelFormulaBar() {
  formulaBarCancelling = true
  formulaBarFocused.value = false
  formulaBarEditTarget.value = null
  syncFormulaBarFromActiveCell()
  window.requestAnimationFrame(() => {
    formulaBarCancelling = false
  })
}

function onFormulaBarBlur() {
  formulaBarFocused.value = false
  if (formulaBarCancelling || !formulaBarEditTarget.value) {
    formulaBarEditTarget.value = null
    return activeCommitPromise
  }
  return commitFormulaBar({ keepFocus: false })
}

function commitFormulaBar({ keepFocus = false } = {}) {
  const target = formulaBarEditTarget.value || (
    activeSheet.value
      ? { sheet: activeSheet.value, row: activeCell.value.row, col: activeCell.value.col }
      : null
  )
  if (keepFocus && target?.sheet) {
    formulaBarEditTarget.value = target
  } else {
    formulaBarFocused.value = false
    formulaBarEditTarget.value = null
  }
  if (!target?.sheet) return activeCommitPromise
  const draft = formulaBarDraft.value
  return enqueueCommit(applyCellMutation(target.sheet, target.row, target.col, draft))
}

async function commitInlineAndMoveDown(row, col) {
  await commitInlineEdit()
  const curIdx = origRowToDisplayIdx(row)
  const nextIdx = Math.min(effectiveRowCount.value - 1, (curIdx >= 0 ? curIdx : 0) + 1)
  selectCell(displayIdxToOrigRow(nextIdx), col)
}

async function commitInlineAndMoveRight(row, col) {
  await commitInlineEdit()
  selectCell(row, Math.min(displayColCount.value, col + 1))
}

function undoLocal() {
  return enqueueCommit(async () => {
    if (!undoStack.value.length) return
    const action = undoStack.value.pop()
    redoStack.value.push(action)
    await applyCellMutation(action.sheet, action.row, action.col, action.prevValue, { recordUndo: false })
  })
}

function redoLocal() {
  return enqueueCommit(async () => {
    if (!redoStack.value.length) return
    const action = redoStack.value.pop()
    undoStack.value.push(action)
    await applyCellMutation(action.sheet, action.row, action.col, action.nextValue, { recordUndo: false })
  })
}

async function toggleColumnSort(col) {
  await preloadForViewTransform(col)
  if (sortState.value.col !== col) {
    sortState.value = { col, dir: 'asc' }
  } else if (sortState.value.dir === 'asc') {
    sortState.value = { col, dir: 'desc' }
  } else {
    sortState.value = { col: 0, dir: '' }
  }
}

async function applyColumnFilter() {
  const query = filterInputDraft.value.trim()
  if (!query) {
    filterState.value = { col: 0, query: '' }
    return
  }
  const col = activeCell.value.col || 1
  await preloadForViewTransform(col)
  filterState.value = { col, query }
}

function clearViewSortAndFilter() {
  sortState.value = { col: 0, dir: '' }
  filterState.value = { col: 0, query: '' }
  filterInputDraft.value = ''
}

async function preloadForViewTransform(targetCol = 0) {
  const cache = currentCache.value
  if (!cache) return
  const maxR = Math.min(cache.totalRows || 0, MAX_VIEW_FILTER_ROWS)
  const maxC = Math.min(
    cache.totalCols || 0,
    Math.max(WINDOW_COLS, targetCol || 0, sortState.value.col || 0, filterState.value.col || 0, activeCell.value.col || 0),
  )
  if (maxR > 0 && maxC > 0) {
    await ensureRangeLoaded(activeSheet.value, 1, 1, maxR, maxC)
  }
}

async function askSelection() {
  const sheet = activeSheet.value
  if (!sheet) return
  const { startRow, startCol, endRow, endCol } = selectionRange.value
  let selectedRowIndices = null
  if (viewRowIndices.value) {
    const { r1, r2 } = selectionEndpoints.value
    const d1 = origRowToDisplayIdx(r1)
    const d2 = origRowToDisplayIdx(r2)
    if (d1 >= 0 && d2 >= 0) {
      selectedRowIndices = viewRowIndices.value.slice(Math.min(d1, d2), Math.max(d1, d2) + 1)
    } else if (viewRowIndices.value.includes(activeCell.value.row)) {
      selectedRowIndices = [activeCell.value.row]
    }
  }
  if (selectedRowIndices?.length) {
    const rowPages = new Set(
      selectedRowIndices.map((origR) => Math.floor((Math.max(1, origR) - 1) / WINDOW_ROWS) * WINDOW_ROWS + 1),
    )
    const colTiles = computeWindowTiles(1, startCol, 1, endCol, WINDOW_ROWS, WINDOW_COLS)
    await Promise.all(
      [...rowPages].flatMap((rStart) => colTiles.map((ct) => fetchWindow(sheet, rStart, ct.colStart))),
    )
  } else {
    await ensureRangeLoaded(sheet, startRow, startCol, endRow, endCol)
  }
  const formatted = formatSelectionAsMarkdown({
    sheetName: sheet,
    startRow,
    startCol,
    endRow,
    endCol,
    rowIndices: selectedRowIndices,
    getCellDisplay: (r, c) => getCellDisplay(sheet, r, c),
  })
  emit('ask-selection', {
    documentId: props.documentId,
    text: formatted.text,
    locationLabel: formatted.locationLabel,
    sourceType: formatted.sourceType,
    page: 0,
    blockId: '',
    bboxList: [],
    source: 'office-viewer',
  })
}

async function scrollToCell(row, col, { center = true } = {}) {
  const el = viewportRef.value
  if (!el) return
  const displayIdx = Math.max(0, origRowToDisplayIdx(row))
  const { offsets, widths } = colWidthsPx.value
  const cellTop = displayIdx * ROW_HEIGHT
  const cellLeft = offsets[col] ?? 0
  const cellW = widths[col] ?? DEFAULT_COL_WIDTH

  const targetTop = center
    ? Math.max(0, cellTop - (el.clientHeight || 400) / 2 + ROW_HEIGHT / 2)
    : cellTop
  const targetLeft = center
    ? Math.max(0, cellLeft - (el.clientWidth || 600) / 2 + cellW / 2)
    : cellLeft

  el.scrollTop = targetTop
  el.scrollLeft = targetLeft
  scrollTop.value = el.scrollTop
  scrollLeft.value = el.scrollLeft
  await ensureVisibleWindowsLoaded()
}

async function ensureCellVisible(row, col) {
  const el = viewportRef.value
  if (!el) return
  const displayIdx = Math.max(0, origRowToDisplayIdx(row))
  const { offsets, widths } = colWidthsPx.value
  const cellTop = displayIdx * ROW_HEIGHT
  const cellBottom = cellTop + ROW_HEIGHT
  const cellLeft = offsets[col] ?? 0
  const cellRight = cellLeft + (widths[col] ?? DEFAULT_COL_WIDTH)

  const viewTop = el.scrollTop
  const viewBottom = viewTop + Math.max(ROW_HEIGHT, (el.clientHeight || 400) - ROW_HEIGHT)
  const viewLeft = el.scrollLeft
  const viewRight = viewLeft + Math.max(DEFAULT_COL_WIDTH, (el.clientWidth || 600) - ROW_HEAD_WIDTH)

  let changed = false
  if (cellTop < viewTop) {
    el.scrollTop = cellTop
    changed = true
  } else if (cellBottom > viewBottom) {
    el.scrollTop = cellBottom - Math.max(ROW_HEIGHT, (el.clientHeight || 400) - ROW_HEIGHT)
    changed = true
  }
  if (cellLeft < viewLeft) {
    el.scrollLeft = cellLeft
    changed = true
  } else if (cellRight > viewRight) {
    el.scrollLeft = cellRight - Math.max(DEFAULT_COL_WIDTH, (el.clientWidth || 600) - ROW_HEAD_WIDTH)
    changed = true
  }
  if (changed) {
    scrollTop.value = el.scrollTop
    scrollLeft.value = el.scrollLeft
    await ensureVisibleWindowsLoaded()
  }
}

function onGridKeydown(event) {
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's') {
    event.preventDefault()
    void flushSave()
    return
  }
  if (editingCell.value) return
  if (document.activeElement?.tagName === 'INPUT') return

  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'z') {
    event.preventDefault()
    if (event.shiftKey) void redoLocal()
    else void undoLocal()
    return
  }
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'y') {
    event.preventDefault()
    void redoLocal()
    return
  }

  const { row, col } = activeCell.value
  if (event.key === 'ArrowUp') {
    event.preventDefault()
    const curIdx = origRowToDisplayIdx(row)
    const nextRow = displayIdxToOrigRow(curIdx >= 0 ? Math.max(0, curIdx - 1) : 0)
    selectCell(nextRow, col)
    void ensureCellVisible(nextRow, col)
  } else if (event.key === 'ArrowDown') {
    event.preventDefault()
    const curIdx = origRowToDisplayIdx(row)
    const nextRow = displayIdxToOrigRow(
      curIdx >= 0 ? Math.min(effectiveRowCount.value - 1, curIdx + 1) : 0,
    )
    selectCell(nextRow, col)
    void ensureCellVisible(nextRow, col)
  } else if (event.key === 'ArrowLeft') {
    event.preventDefault()
    const nextCol = Math.max(1, col - 1)
    selectCell(row, nextCol)
    void ensureCellVisible(row, nextCol)
  } else if (event.key === 'ArrowRight' || event.key === 'Tab') {
    event.preventDefault()
    const nextCol = Math.min(displayColCount.value, col + 1)
    selectCell(row, nextCol)
    void ensureCellVisible(row, nextCol)
  } else if (event.key === 'Enter' || event.key === 'F2') {
    event.preventDefault()
    startInlineEdit(row, col)
  } else if (event.key === 'Backspace' || event.key === 'Delete') {
    event.preventDefault()
    const sheet = activeSheet.value
    void enqueueCommit(applyCellMutation(sheet, row, col, ''))
  } else if (event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey) {
    event.preventDefault()
    startInlineEdit(row, col, event.key)
  }
}

function isDirty() {
  return dirty.value
}

function canUndoWrite() {
  return hasUndoBackup.value
}

function discardChanges() {
  editingCell.value = null
  formulaBarFocused.value = false
  formulaBarEditTarget.value = null
  pendingEdits.value = new Map()
  liveFormulaOverrides.value = new Map()
  undoStack.value = []
  redoStack.value = []
  syncFormulaBarFromActiveCell()
}

async function flushSave() {
  try {
    await commitInlineEdit()
    if (formulaBarEditTarget.value || hasUncommittedFormulaBarEdit.value) {
      await commitFormulaBar()
    }
    await activeCommitPromise
  } catch (err) {
    const message = err?.message || String(err)
    loadError.value = message
    emit('error', message)
    return false
  }
  if (saving.value) return false
  if (!dirty.value) return true
  saving.value = true
  loadError.value = ''
  try {
    const ops = [...pendingEdits.value.values()].map((entry) => ({
      op: 'set_cell',
      sheet: entry.sheet,
      cell: entry.cell,
      value: entry.value,
      ...(entry.cachedValue !== undefined ? { cachedValue: String(entry.cachedValue) } : {}),
    }))
    const res = await invoke('apply_xlsx_patches', {
      documentId: props.documentId,
      ops,
      expectedModified: lastModified.value,
    })
    lastModified.value = res?.modified ?? lastModified.value
    fileSize.value = res?.fileSize ?? fileSize.value
    discardChanges()
    await reloadFromDisk({ keepScroll: true })
    emit('saved', res)
    return true
  } catch (err) {
    const message = err?.message || String(err)
    loadError.value = message
    emit('error', message)
    return false
  } finally {
    saving.value = false
  }
}

async function undoLastWrite() {
  if (saving.value) return false
  saving.value = true
  loadError.value = ''
  try {
    const res = await invoke('restore_office_backup', {
      documentId: props.documentId,
      backupId: null,
    })
    lastModified.value = res?.modified ?? lastModified.value
    fileSize.value = res?.fileSize ?? fileSize.value
    discardChanges()
    await reloadFromDisk({ keepScroll: true })
    emit('saved', res)
    return true
  } catch (err) {
    const message = err?.message || String(err)
    loadError.value = message
    emit('error', message)
    return false
  } finally {
    saving.value = false
  }
}

async function reloadFromDisk({ keepScroll = true } = {}) {
  const gen = ++cacheGeneration
  inFlightWindows.clear()
  const prevTop = viewportRef.value?.scrollTop || 0
  const prevLeft = viewportRef.value?.scrollLeft || 0
  const prevSheet = activeSheet.value

  discardChanges()
  sheetCaches.value = new Map()
  evaluatedDiskFormulas.value = new Map()
  liveFormulaOverrides.value = new Map()
  try {
    try {
      await fetchWindow(prevSheet, 1, 1, { force: true })
    } catch (err) {
      if (prevSheet) {
        // Active sheet may have been renamed or removed externally; fall back cleanly.
        activeSheet.value = ''
        await fetchWindow('', 1, 1, { force: true })
      } else {
        throw err
      }
    }
    if (gen !== cacheGeneration) return false
    await refreshBackupAvailability()
    if (gen !== cacheGeneration) return false
    if (keepScroll && viewportRef.value) {
      await nextTick()
      if (gen !== cacheGeneration) return false
      viewportRef.value.scrollTop = prevTop
      viewportRef.value.scrollLeft = prevLeft
      scrollTop.value = prevTop
      scrollLeft.value = prevLeft
      await ensureVisibleWindowsLoaded()
    }
    return true
  } catch (err) {
    if (gen === cacheGeneration) {
      const message = err?.message || String(err)
      loadError.value = message
      emit('error', message)
    }
    return false
  }
}

async function applyCitation(citation) {
  if (!citation || citation.documentId !== props.documentId) {
    citedTarget.value = null
    return
  }
  const parsed = parseSheetCitation(citation, activeSheet.value)
  if (!parsed) {
    citedTarget.value = null
    return
  }
  const wanted = parsed.sheet.trim().toLowerCase()
  let targetSheet = sheetNames.value.find((name) => name.trim().toLowerCase() === wanted) || ''
  if (!targetSheet && sheetNames.value.length === 1) {
    targetSheet = sheetNames.value[0]
  }
  if (!targetSheet) return

  if (targetSheet !== activeSheet.value) {
    activeSheet.value = targetSheet
    await fetchWindow(targetSheet, parsed.startRow || 1, parsed.startCol || 1)
  }
  if (viewSortOrFilterActive.value) {
    clearViewSortAndFilter()
  }

  citedTarget.value = {
    sheet: targetSheet,
    kind: parsed.kind,
    startRow: parsed.startRow || 1,
    endRow: parsed.endRow || parsed.startRow || 1,
    startCol: parsed.startCol || 1,
    endCol: parsed.endCol || parsed.startCol || 1,
  }

  const targetRow = parsed.startRow || 1
  const targetCol = parsed.startCol || 1
  await ensureCellWindowLoaded(targetSheet, targetRow, targetCol)
  await nextTick()
  await scrollToCell(targetRow, targetCol, { center: true })
}

defineExpose({
  isDirty,
  flushSave,
  discardChanges,
  reloadFromDisk,
  applyCitation,
  canUndoWrite,
  undoLastWrite,
})

watch(() => props.documentId, () => {
  cacheGeneration += 1
  inFlightWindows.clear()
  discardChanges()
  void loadInitial({ preserveSheet: false })
})

watch(() => props.citation, (next) => {
  void applyCitation(next)
})

onMounted(() => {
  void loadInitial({ preserveSheet: false })
  window.addEventListener('mouseup', onWindowMouseUp)
  if (typeof ResizeObserver !== 'undefined' && viewportRef.value) {
    resizeObserver = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect
      if (!rect) return
      viewportWidth.value = rect.width
      viewportHeight.value = rect.height
    })
    resizeObserver.observe(viewportRef.value)
  }
})

onBeforeUnmount(() => {
  window.removeEventListener('mouseup', onWindowMouseUp)
  if (scrollRafId) window.cancelAnimationFrame(scrollRafId)
  resizeObserver?.disconnect?.()
})
</script>

<template>
  <div
    class="sheet-editor"
    tabindex="0"
    v-bind="testAttrs('office-sheet-editor')"
    @keydown="onGridKeydown"
  >
    <!-- Formula bar & view/selection tools -->
    <div class="sheet-top-bar">
      <span class="sheet-address-box" v-bind="testAttrs('sheet-active-address')">
        {{ activeSelectionLabel }}
      </span>
      <span class="sheet-fx-badge" aria-hidden="true">fx</span>
      <input
        v-model="formulaBarDraft"
        type="text"
        class="sheet-formula-input"
        :placeholder="ui.officeFormulaPlaceholder"
        v-bind="testAttrs('sheet-formula-input')"
        @focus="onFormulaBarFocus"
        @blur="onFormulaBarBlur"
        @keydown.enter.prevent="commitFormulaBar({ keepFocus: true })"
        @keydown.esc.prevent="cancelFormulaBar"
      />
      <span v-if="activeFormulaPreview" class="sheet-eval-chip" v-bind="testAttrs('sheet-formula-preview')">
        = {{ activeFormulaPreview }}
      </span>

      <div class="sheet-top-actions">
        <button
          type="button"
          class="sheet-mini-btn"
          :disabled="!undoStack.length"
          v-bind="testAttrs('sheet-undo-local-btn')"
          @click="undoLocal"
        >{{ ui.officeSheetUndoLocal }}</button>
        <button
          type="button"
          class="sheet-mini-btn"
          :disabled="!redoStack.length"
          v-bind="testAttrs('sheet-redo-local-btn')"
          @click="redoLocal"
        >{{ ui.officeSheetRedoLocal }}</button>

        <input
          v-model="filterInputDraft"
          type="text"
          class="sheet-filter-input"
          :placeholder="ui.officeSheetFilterPlaceholder"
          v-bind="testAttrs('sheet-filter-input')"
          @keydown.enter.prevent="applyColumnFilter"
        />
        <button
          v-if="viewSortOrFilterActive"
          type="button"
          class="sheet-mini-btn active"
          :title="ui.officeSheetViewModified"
          v-bind="testAttrs('sheet-clear-view-btn')"
          @click="clearViewSortAndFilter"
        >{{ ui.officeSheetFilterClear }}</button>

        <button
          type="button"
          class="sheet-mini-btn primary"
          :class="{ highlight: hasMultiCellSelection }"
          v-bind="testAttrs('sheet-ask-selection-btn')"
          @click="askSelection"
        >{{ ui.officeAskSelection }}</button>
      </div>
    </div>

    <div v-if="viewSortOrFilterActive" class="sheet-view-banner">
      {{ ui.officeSheetViewModified }}
    </div>
    <p v-if="loadError" class="sheet-error" v-bind="testAttrs('sheet-error')">{{ loadError }}</p>
    <p v-if="loading" class="sheet-status">{{ ui.loading }}</p>

    <!-- Virtualized 2D viewport -->
    <div
      v-show="!loading"
      ref="viewportRef"
      class="sheet-viewport"
      v-bind="testAttrs('sheet-viewport')"
      @scroll="onViewportScroll"
    >
      <div
        class="sheet-canvas"
        :style="{ width: `${ROW_HEAD_WIDTH + totalGridWidth}px`, height: `${ROW_HEIGHT + totalGridHeight}px` }"
      >
        <!-- Sticky top-left corner -->
        <div
          class="sheet-corner"
          :style="{ width: `${ROW_HEAD_WIDTH}px`, height: `${ROW_HEIGHT}px` }"
        ></div>

        <!-- Sticky column headers -->
        <div
          class="sheet-colhead-layer"
          :style="{ width: `${totalGridWidth}px`, height: `${ROW_HEIGHT}px` }"
        >
          <div
            v-for="colItem in visibleCols"
            :key="`ch-${colItem.col}`"
            class="sheet-colhead"
            :class="{
              active: activeCell.col === colItem.col,
              sorted: sortState.col === colItem.col && sortState.dir,
            }"
            :style="{ left: `${colItem.left}px`, width: `${colItem.width}px`, height: `${ROW_HEIGHT}px` }"
            @click="selectCell(activeCell.row, colItem.col)"
          >
            <span>{{ colItem.letter }}</span>
            <button
              type="button"
              class="sheet-col-sort-btn"
              :title="sortState.col === colItem.col && sortState.dir === 'asc' ? ui.officeSheetSortDesc : ui.officeSheetSortAsc"
              v-bind="testAttrs(`sheet-col-sort-${colItem.letter}`)"
              @click.stop="toggleColumnSort(colItem.col)"
            >{{ sortState.col === colItem.col && sortState.dir ? (sortState.dir === 'asc' ? '▲' : '▼') : '⇅' }}</button>
          </div>
        </div>

        <!-- Sticky row headers -->
        <div
          class="sheet-rowhead-layer"
          :style="{ top: `${ROW_HEIGHT}px`, width: `${ROW_HEAD_WIDTH}px`, height: `${totalGridHeight}px` }"
        >
          <div
            v-for="rowItem in visibleRows"
            :key="`rh-${rowItem.displayIdx}`"
            class="sheet-rowhead"
            :class="{
              active: activeCell.row === rowItem.origRow,
              cited: citedTarget?.sheet === activeSheet && citedTarget?.kind === 'row' && citedTarget?.startRow === rowItem.origRow,
            }"
            :style="{ top: `${rowItem.top}px`, width: `${ROW_HEAD_WIDTH}px`, height: `${ROW_HEIGHT}px` }"
            @click="selectCell(rowItem.origRow, activeCell.col)"
          >{{ rowItem.origRow }}</div>
        </div>

        <!-- Visible cells layer -->
        <div
          class="sheet-cells-layer"
          :style="{ left: `${ROW_HEAD_WIDTH}px`, top: `${ROW_HEIGHT}px`, width: `${totalGridWidth}px`, height: `${totalGridHeight}px` }"
        >
          <div
            v-for="cell in visibleCells"
            :key="cell.key"
            class="sheet-cell"
            :class="{
              bold: cell.bold,
              italic: cell.italic,
              formula: cell.hasFormula,
              dirty: cell.isDirtyCell,
              active: cell.isActive,
              selected: cell.isSelected,
              'is-cited': cell.isCited,
            }"
            :style="{
              left: `${cell.left}px`,
              top: `${cell.top}px`,
              width: `${cell.width}px`,
              height: `${cell.height}px`,
              textAlign: cell.align || 'left',
            }"
            :data-cell-address="cell.address"
            v-bind="testAttrs('sheet-cell', { address: cell.address })"
            @mousedown="onCellMouseDown(cell, $event)"
            @mouseenter="onCellMouseEnter(cell)"
            @dblclick.stop="startInlineEdit(cell.row, cell.col)"
          >
            <input
              v-if="editingCell && editingCell.row === cell.row && editingCell.col === cell.col"
              ref="inlineInputRef"
              v-model="editingCell.draft"
              type="text"
              class="sheet-inline-input"
              v-bind="testAttrs('sheet-inline-input')"
              @mousedown.stop
              @blur="commitInlineEdit"
              @keydown.enter.prevent="commitInlineAndMoveDown(cell.row, cell.col)"
              @keydown.tab.prevent="commitInlineAndMoveRight(cell.row, cell.col)"
              @keydown.esc.prevent="cancelInlineEdit"
            />
            <span v-else class="sheet-cell-text">{{ cell.display }}</span>
          </div>
        </div>
      </div>
    </div>

    <!-- Bottom sheet tabs + metadata -->
    <footer class="sheet-tabs-bar" v-bind="testAttrs('sheet-tabs-bar')">
      <div class="sheet-tabs-list">
        <button
          v-for="name in sheetNames"
          :key="name"
          type="button"
          class="sheet-tab"
          :class="{ active: name === activeSheet }"
          v-bind="testAttrs('sheet-tab', { name })"
          @click="selectSheet(name)"
        >{{ name }}</button>
      </div>
      <div class="sheet-tabs-meta">
        <span v-if="loadingWindow">{{ ui.officeSheetLoadingWindow }}</span>
        <span>{{ sheetDimensionsLabel }}</span>
      </div>
    </footer>
  </div>
</template>

<style scoped>
.sheet-editor {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background: var(--bg-base, var(--bg-panel));
  outline: none;
}

.sheet-top-bar {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px;
  border-bottom: 1px solid var(--line-soft);
  background: rgba(255, 255, 255, 0.02);
  flex-wrap: wrap;
}

.sheet-address-box {
  min-width: 68px;
  padding: 3px 8px;
  border-radius: 6px;
  border: 1px solid var(--line-soft);
  background: var(--bg-panel);
  color: var(--text-primary);
  font-family: 'SF Mono', Menlo, Monaco, monospace;
  font-size: 12px;
  text-align: center;
}

.sheet-fx-badge {
  font-family: 'SF Mono', Menlo, Monaco, monospace;
  font-size: 12px;
  font-style: italic;
  color: var(--accent);
}

.sheet-formula-input {
  flex: 1 1 200px;
  min-width: 140px;
  height: 28px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--line-soft);
  background: var(--bg-panel);
  color: var(--text-primary);
  font-family: 'SF Mono', Menlo, Monaco, monospace;
  font-size: 12px;
  outline: none;
}

.sheet-formula-input:focus {
  border-color: var(--accent);
}

.sheet-eval-chip {
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--accent-soft);
  color: var(--accent);
  font-size: 11.5px;
  font-family: 'SF Mono', Menlo, Monaco, monospace;
}

.sheet-top-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.sheet-filter-input {
  width: 130px;
  height: 28px;
  padding: 0 8px;
  border-radius: 6px;
  border: 1px solid var(--line-soft);
  background: var(--bg-panel);
  color: var(--text-primary);
  font-size: 12px;
  outline: none;
}

.sheet-mini-btn {
  height: 28px;
  padding: 0 9px;
  border-radius: 6px;
  border: 1px solid var(--line-soft);
  background: rgba(255, 255, 255, 0.04);
  color: var(--text-secondary);
  font-size: 11.5px;
  cursor: pointer;
  white-space: nowrap;
}

.sheet-mini-btn:hover:not(:disabled) {
  background: rgba(255, 255, 255, 0.1);
  color: var(--text-primary);
}

.sheet-mini-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

.sheet-mini-btn.active,
.sheet-mini-btn.primary.highlight {
  border-color: rgba(106, 169, 255, 0.55);
  background: rgba(106, 169, 255, 0.2);
  color: var(--text-primary);
}

.sheet-view-banner {
  padding: 4px 12px;
  border-bottom: 1px solid rgba(106, 169, 255, 0.25);
  background: rgba(106, 169, 255, 0.08);
  color: var(--accent);
  font-size: 11.5px;
}

.sheet-status,
.sheet-error {
  margin: 0;
  padding: 8px 14px;
  font-size: 12.5px;
  color: var(--text-muted);
}

.sheet-error {
  color: #fca5a5;
  background: rgba(248, 113, 113, 0.08);
  border-bottom: 1px solid rgba(248, 113, 113, 0.25);
}

.sheet-viewport {
  flex: 1;
  min-height: 0;
  overflow: auto;
  position: relative;
  user-select: none;
}

.sheet-canvas {
  position: relative;
}

.sheet-corner {
  position: sticky;
  top: 0;
  left: 0;
  z-index: 4;
  background: var(--bg-panel);
  border-right: 1px solid var(--line-soft);
  border-bottom: 1px solid var(--line-soft);
}

.sheet-colhead-layer {
  position: sticky;
  top: 0;
  z-index: 3;
  margin-left: 56px;
  margin-top: -28px;
}

.sheet-colhead {
  position: absolute;
  top: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 6px;
  background: var(--bg-panel);
  border-right: 1px solid var(--line-soft);
  border-bottom: 1px solid var(--line-soft);
  color: var(--text-muted);
  font-size: 11px;
  font-weight: 600;
}

.sheet-colhead.active,
.sheet-colhead.sorted {
  color: var(--text-primary);
  background: rgba(106, 169, 255, 0.1);
}

.sheet-col-sort-btn {
  border: none;
  background: transparent;
  color: inherit;
  cursor: pointer;
  font-size: 10px;
  padding: 2px 4px;
  opacity: 0.7;
}

.sheet-col-sort-btn:hover {
  opacity: 1;
}

.sheet-rowhead-layer {
  position: sticky;
  left: 0;
  z-index: 2;
}

.sheet-rowhead {
  position: absolute;
  left: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--bg-panel);
  border-right: 1px solid var(--line-soft);
  border-bottom: 1px solid var(--line-soft);
  color: var(--text-muted);
  font-size: 11px;
  font-weight: 600;
}

.sheet-rowhead.active {
  color: var(--text-primary);
  background: rgba(106, 169, 255, 0.1);
}

.sheet-rowhead.cited {
  color: #fde68a;
  background: rgba(240, 181, 74, 0.22);
}

.sheet-cells-layer {
  position: absolute;
}

.sheet-cell {
  position: absolute;
  display: flex;
  align-items: center;
  padding: 0 7px;
  border-right: 1px solid var(--line-soft);
  border-bottom: 1px solid var(--line-soft);
  background: var(--bg-app);
  color: var(--text-primary);
  font-size: 12.5px;
  overflow: hidden;
  cursor: cell;
}

.sheet-cell.bold {
  font-weight: 700;
}

.sheet-cell.italic {
  font-style: italic;
}

.sheet-cell.formula {
  color: #bfdbfe;
}

.sheet-cell.dirty {
  background: rgba(251, 191, 36, 0.1);
}

.sheet-cell.selected {
  background: rgba(106, 169, 255, 0.12);
}

.sheet-cell.active {
  box-shadow: inset 0 0 0 2px var(--accent);
  z-index: 1;
}

.sheet-cell.is-cited {
  background: rgba(240, 181, 74, 0.18);
  box-shadow: inset 0 0 0 1.5px rgba(240, 181, 74, 0.55);
  animation: office-sheet-cite-pulse 1.1s ease-out 1;
}

.sheet-cell-text {
  width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sheet-inline-input {
  width: 100%;
  height: 100%;
  border: none;
  outline: none;
  background: var(--bg-panel);
  color: var(--text-primary);
  font-family: 'SF Mono', Menlo, Monaco, monospace;
  font-size: 12px;
  padding: 0;
}

.sheet-tabs-bar {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 6px 12px;
  border-top: 1px solid var(--line-soft);
  background: var(--bg-panel);
}

.sheet-tabs-list {
  display: flex;
  align-items: center;
  gap: 4px;
  overflow-x: auto;
  min-width: 0;
}

.sheet-tab {
  padding: 4px 10px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
  white-space: nowrap;
}

.sheet-tab:hover {
  background: rgba(255, 255, 255, 0.06);
  color: var(--text-primary);
}

.sheet-tab.active {
  border-color: rgba(106, 169, 255, 0.45);
  background: rgba(106, 169, 255, 0.16);
  color: var(--text-primary);
  font-weight: 600;
}

.sheet-tabs-meta {
  display: flex;
  align-items: center;
  gap: 10px;
  flex: 0 0 auto;
  color: var(--text-muted);
  font-size: 11.5px;
}

@keyframes office-sheet-cite-pulse {
  0% {
    background: rgba(240, 181, 74, 0.55);
  }
}

@media (prefers-reduced-motion: reduce) {
  .sheet-cell.is-cited {
    animation: none;
  }
}
</style>

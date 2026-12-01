export const MAX_XLSX_ROW = 1_048_576
export const MAX_XLSX_COL = 16_384 // XFD

/**
 * Convert a 1-based column index (1 -> "A", 26 -> "Z", 27 -> "AA", 16384 -> "XFD")
 * to Excel column letters. Returns "" for invalid indices.
 */
export function columnIndexToLetters(colIndex) {
  if (!Number.isInteger(colIndex) || colIndex < 1 || colIndex > MAX_XLSX_COL) return ''
  let n = colIndex
  let out = ''
  while (n > 0) {
    const rem = (n - 1) % 26
    out = String.fromCharCode(65 + rem) + out
    n = Math.floor((n - 1) / 26)
  }
  return out
}

/**
 * Convert Excel column letters ("A".."XFD", case-insensitive) to a 1-based
 * column index. Returns 0 if invalid or out of Excel bounds.
 */
export function lettersToColumnIndex(letters) {
  const clean = String(letters || '').trim().toUpperCase()
  if (!/^[A-Z]{1,3}$/.test(clean)) return 0
  let n = 0
  for (let i = 0; i < clean.length; i += 1) {
    n = n * 26 + (clean.charCodeAt(i) - 64)
  }
  return n >= 1 && n <= MAX_XLSX_COL ? n : 0
}

/**
 * Parse an A1 cell address (e.g. "B7", "$B$7") into 1-based coordinates.
 * Returns null if invalid or outside Excel bounds.
 */
export function parseCellAddress(ref) {
  const match = /^\s*\$?([A-Za-z]{1,3})\$?([1-9]\d{0,6})\s*$/.exec(String(ref || ''))
  if (!match) return null
  const col = lettersToColumnIndex(match[1])
  const row = Number.parseInt(match[2], 10)
  if (!col || !Number.isInteger(row) || row < 1 || row > MAX_XLSX_ROW) return null
  const colLetters = columnIndexToLetters(col)
  return {
    row,
    col,
    colLetters,
    address: `${colLetters}${row}`,
  }
}

/**
 * Format 1-based (row, col) coordinates into an A1 cell address ("B7").
 */
export function formatCellAddress(row, col) {
  if (!Number.isInteger(row) || row < 1 || row > MAX_XLSX_ROW) return ''
  const letters = columnIndexToLetters(col)
  return letters ? `${letters}${row}` : ''
}

/**
 * Parse a cell or range reference ("A1:C5", "$B$2:$D$10", or "B7") into
 * normalized 1-based inclusive bounds. Returns null if invalid.
 */
export function parseRangeAddress(rangeText) {
  const raw = String(rangeText || '').trim()
  if (!raw) return null
  const colonIdx = raw.indexOf(':')
  if (colonIdx === -1) {
    const cell = parseCellAddress(raw)
    if (!cell) return null
    return {
      startRow: cell.row,
      startCol: cell.col,
      endRow: cell.row,
      endCol: cell.col,
      address: cell.address,
    }
  }
  const left = parseCellAddress(raw.slice(0, colonIdx))
  const right = parseCellAddress(raw.slice(colonIdx + 1))
  if (!left || !right) return null
  const startRow = Math.min(left.row, right.row)
  const endRow = Math.max(left.row, right.row)
  const startCol = Math.min(left.col, right.col)
  const endCol = Math.max(left.col, right.col)
  return {
    startRow,
    startCol,
    endRow,
    endCol,
    address: formatRangeAddress(startRow, startCol, endRow, endCol),
  }
}

/**
 * Format normalized bounds into "B7" (single cell) or "A1:C5" (range).
 */
export function formatRangeAddress(startRow, startCol, endRow, endCol) {
  const r1 = Math.min(startRow, endRow)
  const r2 = Math.max(startRow, endRow)
  const c1 = Math.min(startCol, endCol)
  const c2 = Math.max(startCol, endCol)
  const a = formatCellAddress(r1, c1)
  const b = formatCellAddress(r2, c2)
  if (!a || !b) return ''
  return r1 === r2 && c1 === c2 ? a : `${a}:${b}`
}

/**
 * Unwrap Excel single-quoted sheet names ("'Q1 ''25'"" -> "Q1 '25").
 */
export function stripSheetQuotes(name) {
  const trimmed = String(name || '').trim()
  if (trimmed.length >= 2 && trimmed.startsWith("'") && trimmed.endsWith("'")) {
    return trimmed.slice(1, -1).replace(/''/g, "'")
  }
  return trimmed
}

/**
 * Format a sheet-qualified location such as "Sheet1!B2:D10" or "'Q1 Sales'!B7".
 */
export function formatSheetLocation(sheetName, startRow, startCol, endRow = startRow, endCol = startCol) {
  const rangeAddr = formatRangeAddress(startRow, startCol, endRow, endCol)
  if (!rangeAddr) return ''
  const cleanSheet = String(sheetName || '').trim()
  if (!cleanSheet) return rangeAddr
  const needsQuotes = /[\s'!:\[\]?*/\\]/.test(cleanSheet)
  const prefix = needsQuotes ? `'${cleanSheet.replace(/'/g, "''")}'` : cleanSheet
  return `${prefix}!${rangeAddr}`
}

function normalizeSheetToken(quoted, unquoted) {
  return stripSheetQuotes(quoted ?? unquoted ?? '')
}

const PREFIX_RANGE_RE =
  /^\[?\s*(?:('(?:[^']|'')+')|([^\s!\[\]\n]+(?:![^\s!\[\]\n]+)*))!(\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6}:\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6})(?=$|[\s.,;:)\]·])/
const PREFIX_SPACE_RANGE_RE =
  /^\[?\s*([^!\[\]\n]+(?:![^!\[\]\n]+)*)!(\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6}:\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6})(?=\s*$|\s+·\s)/
const PREFIX_CELL_RE =
  /^\[?\s*(?:('(?:[^']|'')+')|([^\s!\[\]\n]+(?:![^\s!\[\]\n]+)*))!(\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6})(?=$|[\s.,;:)\]·])/
const PREFIX_SPACE_CELL_RE =
  /^\[?\s*([^!\[\]\n]+(?:![^!\[\]\n]+)*)!(\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6})(?=\s*$|\s+·\s)/
const PREFIX_ROW_RE =
  /^\[?\s*(?:('(?:[^']|'')+')|([^!\[\]\n]+(?:![^!\[\]\n]+)*))!([1-9]\d{0,6})(?=\s*$|\s+·\s|[\])])/

const EMBEDDED_RANGE_RE =
  /(?:^|[\s\[(])(?:('(?:[^']|'')+')|([^\s!\[\]()]+))!(\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6}:\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6})(?=$|[\s.,;:)\]·])/
const EMBEDDED_CELL_RE =
  /(?:^|[\s\[(])(?:('(?:[^']|'')+')|([^\s!\[\]()]+))!(\$?[A-Za-z]{1,3}\$?[1-9]\d{0,6})(?=$|[\s.,;:)\]·])/
const MARKDOWN_SHEET_RE = /^###\s+Sheet:\s+(.+?)\s*\(\d+\s+rows\b/m

function parseCitationString(rawText, fallbackSheetName = '') {
  const text = String(rawText || '').trim()
  if (!text) return null

  const pRange = PREFIX_RANGE_RE.exec(text) || PREFIX_SPACE_RANGE_RE.exec(text)
  if (pRange) {
    const quoted = pRange.length === 4 ? pRange[1] : undefined
    const unquoted = pRange.length === 4 ? pRange[2] : pRange[1]
    const addr = pRange[pRange.length - 1]
    const sheet = normalizeSheetToken(quoted, unquoted)
    const range = parseRangeAddress(addr)
    if (sheet && range) {
      return {
        kind: range.startRow === range.endRow && range.startCol === range.endCol ? 'cell' : 'range',
        sheet,
        row: range.startRow,
        col: range.startCol,
        ...range,
      }
    }
  }

  const pCell = PREFIX_CELL_RE.exec(text) || PREFIX_SPACE_CELL_RE.exec(text)
  if (pCell) {
    const quoted = pCell.length === 4 ? pCell[1] : undefined
    const unquoted = pCell.length === 4 ? pCell[2] : pCell[1]
    const addr = pCell[pCell.length - 1]
    const sheet = normalizeSheetToken(quoted, unquoted)
    const cell = parseCellAddress(addr)
    if (sheet && cell) {
      return {
        kind: 'cell',
        sheet,
        row: cell.row,
        col: cell.col,
        startRow: cell.row,
        startCol: cell.col,
        endRow: cell.row,
        endCol: cell.col,
        address: cell.address,
      }
    }
  }

  const pRow = PREFIX_ROW_RE.exec(text)
  if (pRow) {
    const sheet = normalizeSheetToken(pRow[1], pRow[2])
    const row = Number.parseInt(pRow[3], 10)
    if (sheet && Number.isInteger(row) && row >= 1 && row <= MAX_XLSX_ROW) {
      return {
        kind: 'row',
        sheet,
        row,
        col: null,
        startRow: row,
        startCol: null,
        endRow: row,
        endCol: null,
        address: String(row),
      }
    }
  }

  const eRange = EMBEDDED_RANGE_RE.exec(text)
  if (eRange) {
    const sheet = normalizeSheetToken(eRange[1], eRange[2])
    const range = parseRangeAddress(eRange[3])
    if (sheet && range) {
      return {
        kind: 'range',
        sheet,
        row: range.startRow,
        col: range.startCol,
        ...range,
      }
    }
  }

  const eCell = EMBEDDED_CELL_RE.exec(text)
  if (eCell) {
    const sheet = normalizeSheetToken(eCell[1], eCell[2])
    const cell = parseCellAddress(eCell[3])
    if (sheet && cell) {
      return {
        kind: 'cell',
        sheet,
        row: cell.row,
        col: cell.col,
        startRow: cell.row,
        startCol: cell.col,
        endRow: cell.row,
        endCol: cell.col,
        address: cell.address,
      }
    }
  }

  const mdSheet = MARKDOWN_SHEET_RE.exec(text)
  if (mdSheet) {
    const sheet = mdSheet[1].trim()
    if (sheet) {
      return {
        kind: 'sheet',
        sheet,
        row: 1,
        col: null,
        startRow: 1,
        startCol: null,
        endRow: null,
        endCol: null,
        address: '',
      }
    }
  }

  if (fallbackSheetName) {
    const bareRange = parseRangeAddress(text)
    if (bareRange) {
      return {
        kind: bareRange.startRow === bareRange.endRow && bareRange.startCol === bareRange.endCol ? 'cell' : 'range',
        sheet: fallbackSheetName,
        row: bareRange.startRow,
        col: bareRange.startCol,
        ...bareRange,
      }
    }
  }

  return null
}

/**
 * Parse spreadsheet citations ("Sheet!row · ...", "Sheet!B7", "Sheet!A1:C5",
 * "'My Sheet'!$A$1:$C$5", or a citation object) into normalized highlight bounds.
 */
export function parseSheetCitation(input, fallbackSheetName = '') {
  if (input && typeof input === 'object') {
    const candidates = [input.locationLabel, input.quote, input.sectionTitle]
    for (const candidate of candidates) {
      if (!candidate) continue
      const parsed = parseCitationString(candidate, fallbackSheetName)
      if (parsed) return parsed
    }
    return null
  }
  return parseCitationString(input, fallbackSheetName)
}

function escapeMarkdownCell(value) {
  return String(value ?? '')
    .replace(/\r?\n/g, ' ')
    .replace(/\|/g, '\\|')
    .trim()
}

/**
 * Format a selected rectangular sheet region into an A1-addressed Markdown
 * table and `Sheet!A1:C5` location label for Ask AI.
 */
export function formatSelectionAsMarkdown({
  sheetName,
  startRow,
  startCol,
  endRow,
  endCol,
  rowIndices = null,
  getCellDisplay,
}) {
  const c1 = Math.max(1, Math.min(startCol, endCol))
  const c2 = Math.max(1, Math.max(startCol, endCol))
  const explicitRows = Array.isArray(rowIndices) && rowIndices.length > 0
    ? rowIndices.filter((r) => Number.isInteger(r) && r >= 1)
    : null
  const r1 = explicitRows ? Math.min(...explicitRows) : Math.max(1, Math.min(startRow, endRow))
  const r2 = explicitRows ? Math.max(...explicitRows) : Math.max(1, Math.max(startRow, endRow))
  const rowsToEmit = explicitRows || Array.from({ length: r2 - r1 + 1 }, (_, i) => r1 + i)

  const colHeaders = []
  for (let c = c1; c <= c2; c += 1) {
    colHeaders.push(columnIndexToLetters(c))
  }

  const lines = [
    `| # | ${colHeaders.join(' | ')} |`,
    `|---|${colHeaders.map(() => '---').join('|')}|`,
  ]

  for (const r of rowsToEmit) {
    const rowCells = []
    for (let c = c1; c <= c2; c += 1) {
      const raw = typeof getCellDisplay === 'function' ? getCellDisplay(r, c) : ''
      rowCells.push(escapeMarkdownCell(raw))
    }
    lines.push(`| ${r} | ${rowCells.join(' | ')} |`)
  }

  const locationLabel = formatSheetLocation(sheetName, r1, c1, r2, c2)
  const markdown = lines.join('\n')
  return {
    locationLabel,
    markdown,
    text: locationLabel ? `${locationLabel}\n\n${markdown}` : markdown,
    sourceType: 'sheet-range',
  }
}

/**
 * Compute aligned (rowStart, colStart) page tile starts covering an inclusive
 * 1-based cell range.
 */
export function computeWindowTiles(
  startRow,
  startCol,
  endRow,
  endCol,
  rowPageSize = 200,
  colPageSize = 60,
) {
  const r1 = Math.max(1, Math.min(startRow, endRow))
  const r2 = Math.max(1, Math.max(startRow, endRow))
  const c1 = Math.max(1, Math.min(startCol, endCol))
  const c2 = Math.max(1, Math.max(startCol, endCol))

  const rFirst = Math.floor((r1 - 1) / rowPageSize) * rowPageSize + 1
  const rLast = Math.floor((r2 - 1) / rowPageSize) * rowPageSize + 1
  const cFirst = Math.floor((c1 - 1) / colPageSize) * colPageSize + 1
  const cLast = Math.floor((c2 - 1) / colPageSize) * colPageSize + 1

  const tiles = []
  for (let rowStart = rFirst; rowStart <= rLast; rowStart += rowPageSize) {
    for (let colStart = cFirst; colStart <= cLast; colStart += colPageSize) {
      tiles.push({ rowStart, colStart, key: `${rowStart},${colStart}` })
    }
  }
  return tiles
}

/**
 * Compute visual row ordering (1-based worksheet row numbers) for view-only
 * sorting and filtering without modifying underlying sheet data.
 */
export function computeViewRowOrder({
  totalRows,
  sortCol = 0,
  sortDir = '',
  filterCol = 0,
  filterQuery = '',
  getCellDisplay,
  maxRows = 5000,
}) {
  const hasSort = Boolean(sortDir && sortCol > 0)
  const needle = String(filterQuery || '').trim().toLowerCase()
  const hasFilter = Boolean(needle && filterCol > 0)
  if (!hasSort && !hasFilter || totalRows <= 0) return null

  const capped = Math.min(totalRows, maxRows)
  const hasHeader = capped > 1
  const dataStart = hasHeader ? 2 : 1
  let rows = []
  for (let r = dataStart; r <= capped; r += 1) {
    rows.push(r)
  }

  if (hasFilter) {
    rows = rows.filter((r) => String(getCellDisplay(r, filterCol) ?? '').toLowerCase().includes(needle))
  }

  if (hasSort) {
    const dirMult = sortDir === 'asc' ? 1 : -1
    rows = [...rows].sort((ra, rb) => {
      const va = String(getCellDisplay(ra, sortCol) ?? '').trim()
      const vb = String(getCellDisplay(rb, sortCol) ?? '').trim()
      if (!va && !vb) return 0
      if (!va) return 1
      if (!vb) return -1
      const na = Number(va)
      const nb = Number(vb)
      if (Number.isFinite(na) && Number.isFinite(nb) && va !== '' && vb !== '') {
        return (na - nb) * dirMult
      }
      return va.localeCompare(vb, undefined, { numeric: true, sensitivity: 'base' }) * dirMult
    })
  }

  return hasHeader ? [1, ...rows] : rows
}

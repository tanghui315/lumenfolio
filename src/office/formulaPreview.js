const EXCEL_ERROR_CODES = new Set([
  '#NULL!',
  '#DIV/0!',
  '#VALUE!',
  '#REF!',
  '#NAME?',
  '#N/A',
  '#NUM!',
  '#ERROR!',
])

const MAX_DEFAULT_UNBOUNDED = 1000

let parserModulePromise = null

/**
 * Lazily import `fast-formula-parser` on demand so formula evaluation never
 * bloats the initial app bundle.
 */
export async function loadFormulaParser() {
  if (!parserModulePromise) {
    parserModulePromise = import('fast-formula-parser').then((mod) => {
      const FormulaParser = mod?.default?.default || mod?.default || mod
      return {
        FormulaParser,
        FormulaError: FormulaParser.FormulaError,
        DepParser: FormulaParser.DepParser,
      }
    })
  }
  return parserModulePromise
}

export function isFormulaInput(value) {
  return typeof value === 'string' && value.trimStart().startsWith('=')
}

export function stripLeadingEquals(formulaText) {
  const trimmed = String(formulaText ?? '').trim()
  return trimmed.startsWith('=') ? trimmed.slice(1).trim() : trimmed
}

function toExcelErrorCode(err, FormulaError) {
  if (err && typeof err === 'object') {
    const code = err.error || err.name || ''
    if (code === '#ERROR!' && err.details) {
      const innerCode = toExcelErrorCode(err.details, FormulaError)
      if (EXCEL_ERROR_CODES.has(innerCode) && innerCode !== '#ERROR!') {
        return innerCode
      }
    }
    if (FormulaError && err instanceof FormulaError) {
      return err.error || err.name || '#VALUE!'
    }
    if (EXCEL_ERROR_CODES.has(code)) return code
    const msg = String(err.message || '')
    if (msg.includes('not implemented')) return '#NAME?'
    for (const known of EXCEL_ERROR_CODES) {
      if (msg.includes(known)) return known
    }
  }
  if (typeof err === 'string') {
    const upper = err.trim().toUpperCase()
    if (EXCEL_ERROR_CODES.has(upper)) return upper
  }
  return '#VALUE!'
}

function coerceCellScalar(raw, FormulaError) {
  if (raw === null || raw === undefined) return null
  if (FormulaError && raw instanceof FormulaError) return raw
  if (typeof raw === 'number') {
    if (Number.isNaN(raw)) return FormulaError?.VALUE || '#VALUE!'
    if (!Number.isFinite(raw)) return FormulaError?.NUM || '#NUM!'
    return Object.is(raw, -0) ? 0 : raw
  }
  if (typeof raw === 'boolean') return raw
  if (typeof raw === 'string') {
    const trimmed = raw.trim()
    if (!trimmed) return null
    const upper = trimmed.toUpperCase()
    if (EXCEL_ERROR_CODES.has(upper)) {
      return FormulaError ? new FormulaError(upper) : upper
    }
    if (upper === 'TRUE') return true
    if (upper === 'FALSE') return false
    if (/^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/.test(trimmed)) {
      const num = Number(trimmed)
      if (Number.isFinite(num)) return Object.is(num, -0) ? 0 : num
    }
    return raw
  }
  return String(raw)
}

function formatEvaluatedScalar(value) {
  if (value === null || value === undefined) return ''
  if (typeof value === 'boolean') return value ? 'TRUE' : 'FALSE'
  if (typeof value === 'number') {
    if (Object.is(value, -0)) return '0'
    return String(value)
  }
  return String(value)
}

/**
 * Extract cell and range references from a formula expression via DepParser,
 * so callers can preload missing sheet windows before evaluating.
 */
export async function extractFormulaDependencies(formulaText, position = { row: 1, col: 1, sheet: 'Sheet1' }) {
  const expr = stripLeadingEquals(formulaText)
  if (!expr) return []
  const { DepParser } = await loadFormulaParser()
  const depParser = new DepParser()
  try {
    return depParser.parse(expr, position, true) || []
  } catch {
    return []
  }
}

/**
 * Create a reusable formula evaluator backed by cell/range getters and cycle
 * protection.
 *
 * `getCell(sheet, row, col)` may return:
 * - scalar (`number | string | boolean | null | undefined`)
 * - formula string starting with `=`
 * - cell object `{ formula, rawValue, value, displayValue }`
 */
export async function createFormulaEvaluator(options = {}) {
  const {
    activeSheet = 'Sheet1',
    getCell,
    getRange,
    getSheetBounds,
    ensureLoaded,
    maxDepth = 32,
  } = options

  const { FormulaParser, FormulaError, DepParser } = await loadFormulaParser()
  const depParser = new DepParser()

  function readCellObject(sheet, row, col) {
    if (typeof getCell !== 'function') return null
    return getCell(sheet, row, col)
  }

  function resolveCellValue(sheet, row, col, visiting, depth) {
    if (row < 1 || col < 1 || row > FormulaParser.MAX_ROW || col > FormulaParser.MAX_COLUMN) {
      return FormulaError.REF
    }
    const targetSheet = sheet || activeSheet
    const key = `${targetSheet}!${row},${col}`
    if (visiting.has(key) || depth > maxDepth) {
      return FormulaError.REF
    }

    const entry = readCellObject(targetSheet, row, col)
    if (entry === null || entry === undefined) return null

    if (typeof entry === 'object' && !(entry instanceof FormulaError)) {
      const formula = typeof entry.formula === 'string' && entry.formula.trim()
        ? entry.formula
        : (typeof entry.rawValue === 'string' && isFormulaInput(entry.rawValue)
          ? entry.rawValue
          : (typeof entry.value === 'string' && isFormulaInput(entry.value) ? entry.value : ''))
      if (formula) {
        const nextVisiting = new Set(visiting)
        nextVisiting.add(key)
        const evaluated = evaluateInternal(formula, { row, col, sheet: targetSheet }, nextVisiting, depth + 1)
        return evaluated.ok ? evaluated.rawResult : new FormulaError(evaluated.error)
      }
      const raw = entry.rawValue !== undefined ? entry.rawValue : (entry.value !== undefined ? entry.value : entry.displayValue)
      return coerceCellScalar(raw, FormulaError)
    }

    if (typeof entry === 'string' && isFormulaInput(entry)) {
      const nextVisiting = new Set(visiting)
      nextVisiting.add(key)
      const evaluated = evaluateInternal(entry, { row, col, sheet: targetSheet }, nextVisiting, depth + 1)
      return evaluated.ok ? evaluated.rawResult : new FormulaError(evaluated.error)
    }

    return coerceCellScalar(entry, FormulaError)
  }

  function resolveRangeMatrix(sheet, from, to, visiting, depth) {
    const targetSheet = sheet || activeSheet
    if (typeof getRange === 'function') {
      const custom = getRange(targetSheet, from, to)
      if (Array.isArray(custom)) {
        return custom.map((r) => (Array.isArray(r) ? r.map((v) => coerceCellScalar(v, FormulaError)) : []))
      }
    }

    const bounds = typeof getSheetBounds === 'function' ? getSheetBounds(targetSheet) : null
    const maxRowBound = Math.max(1, Number(bounds?.rows) || MAX_DEFAULT_UNBOUNDED)
    const maxColBound = Math.max(1, Number(bounds?.cols) || MAX_DEFAULT_UNBOUNDED)

    const r1 = Math.max(1, from?.row ?? 1)
    const r2 = Math.min(to?.row ?? maxRowBound, from?.row == null || to?.row === FormulaParser.MAX_ROW ? maxRowBound : to.row)
    const c1 = Math.max(1, from?.col ?? 1)
    const c2 = Math.min(to?.col ?? maxColBound, from?.col == null || to?.col === FormulaParser.MAX_COLUMN ? maxColBound : to.col)

    const matrix = []
    for (let r = r1; r <= r2; r += 1) {
      const rowArr = []
      for (let c = c1; c <= c2; c += 1) {
        rowArr.push(resolveCellValue(targetSheet, r, c, visiting, depth))
      }
      matrix.push(rowArr)
    }
    return matrix
  }

  function evaluateInternal(formulaText, position = { row: 1, col: 1, sheet: activeSheet }, visiting = new Set(), depth = 0) {
    const expr = stripLeadingEquals(formulaText)
    if (!expr) {
      return {
        ok: true,
        rawResult: '',
        displayValue: '',
        cachedValue: undefined,
        error: null,
      }
    }

    const pos = {
      row: Math.max(1, Number(position?.row) || 1),
      col: Math.max(1, Number(position?.col) || 1),
      sheet: position?.sheet || activeSheet,
    }

    const parser = new FormulaParser({
      onCell: (ref) => resolveCellValue(ref.sheet || pos.sheet, ref.row, ref.col, visiting, depth),
      onRange: (ref) => resolveRangeMatrix(ref.sheet || pos.sheet, ref.from, ref.to, visiting, depth),
      onVariable: () => null,
    })

    try {
      const rawResult = parser.parse(expr, pos, false)
      if (rawResult instanceof FormulaError) {
        const code = toExcelErrorCode(rawResult, FormulaError)
        return {
          ok: false,
          rawResult,
          displayValue: code,
          cachedValue: undefined,
          error: code,
        }
      }
      if (typeof rawResult === 'number' && !Number.isFinite(rawResult)) {
        const code = Number.isNaN(rawResult) ? '#VALUE!' : '#NUM!'
        return {
          ok: false,
          rawResult,
          displayValue: code,
          cachedValue: undefined,
          error: code,
        }
      }
      const displayValue = formatEvaluatedScalar(rawResult)
      return {
        ok: true,
        rawResult,
        displayValue,
        cachedValue: displayValue === '' ? undefined : displayValue,
        error: null,
      }
    } catch (err) {
      const code = toExcelErrorCode(err, FormulaError)
      return {
        ok: false,
        rawResult: err,
        displayValue: code,
        cachedValue: undefined,
        error: code,
      }
    }
  }

  function evaluateSync(formulaText, position) {
    const hasExplicitCell = Boolean(
      position && Number.isInteger(position.row) && Number.isInteger(position.col),
    )
    const pos = {
      row: Math.max(1, Number(position?.row) || 1),
      col: Math.max(1, Number(position?.col) || 1),
      sheet: position?.sheet || activeSheet,
    }
    const visiting = hasExplicitCell ? new Set([`${pos.sheet}!${pos.row},${pos.col}`]) : new Set()
    return evaluateInternal(formulaText, pos, visiting, 0)
  }

  async function evaluate(formulaText, position) {
    const pos = {
      row: Math.max(1, Number(position?.row) || 1),
      col: Math.max(1, Number(position?.col) || 1),
      sheet: position?.sheet || activeSheet,
    }
    if (typeof ensureLoaded === 'function') {
      const expr = stripLeadingEquals(formulaText)
      if (expr) {
        let deps = []
        try {
          deps = depParser.parse(expr, pos, true) || []
        } catch {
          deps = []
        }
        if (deps.length) {
          await ensureLoaded(deps, pos.sheet)
        }
      }
    }
    return evaluateSync(formulaText, position)
  }

  return {
    evaluate,
    evaluateSync,
  }
}

/**
 * One-shot async helper for evaluating a single formula with optional getters.
 */
export async function evaluateFormula(formulaText, options = {}) {
  const evaluator = await createFormulaEvaluator(options)
  return evaluator.evaluate(formulaText, options.position)
}

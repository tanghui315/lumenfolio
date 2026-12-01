import test from 'node:test'
import assert from 'node:assert/strict'
import {
  columnIndexToLetters,
  lettersToColumnIndex,
  parseCellAddress,
  formatCellAddress,
  parseRangeAddress,
  formatRangeAddress,
  formatSheetLocation,
  parseSheetCitation,
  formatSelectionAsMarkdown,
  computeWindowTiles,
  computeViewRowOrder,
} from './sheetHelpers.js'

test('columnIndexToLetters and lettersToColumnIndex round-trip Excel bounds', () => {
  assert.equal(columnIndexToLetters(1), 'A')
  assert.equal(columnIndexToLetters(26), 'Z')
  assert.equal(columnIndexToLetters(27), 'AA')
  assert.equal(columnIndexToLetters(702), 'ZZ')
  assert.equal(columnIndexToLetters(703), 'AAA')
  assert.equal(columnIndexToLetters(16384), 'XFD')
  assert.equal(columnIndexToLetters(0), '')
  assert.equal(columnIndexToLetters(16385), '')

  assert.equal(lettersToColumnIndex('a'), 1)
  assert.equal(lettersToColumnIndex('AA'), 27)
  assert.equal(lettersToColumnIndex('XFD'), 16384)
  assert.equal(lettersToColumnIndex('XFE'), 0)
  assert.equal(lettersToColumnIndex(''), 0)
})

test('parseCellAddress and parseRangeAddress normalize coordinates and enforce bounds', () => {
  assert.deepEqual(parseCellAddress('$b$7'), {
    row: 7,
    col: 2,
    colLetters: 'B',
    address: 'B7',
  })
  assert.equal(parseCellAddress('XFE1'), null)
  assert.equal(parseCellAddress('A1048577'), null)
  assert.equal(parseCellAddress('A0'), null)

  assert.equal(formatCellAddress(7, 2), 'B7')
  assert.deepEqual(parseRangeAddress('C5:A1'), {
    startRow: 1,
    startCol: 1,
    endRow: 5,
    endCol: 3,
    address: 'A1:C5',
  })
  assert.equal(formatRangeAddress(4, 4, 4, 4), 'D4')
})

test('parseSheetCitation handles Sheet!row, Sheet!B7, Sheet!A1:C5, and quoted names', () => {
  assert.deepEqual(parseSheetCitation('Revenue!12 · Region: West | Revenue: 3140'), {
    kind: 'row',
    sheet: 'Revenue',
    row: 12,
    col: null,
    startRow: 12,
    startCol: null,
    endRow: 12,
    endCol: null,
    address: '12',
  })

  assert.deepEqual(parseSheetCitation('Sheet1!B7'), {
    kind: 'cell',
    sheet: 'Sheet1',
    row: 7,
    col: 2,
    startRow: 7,
    startCol: 2,
    endRow: 7,
    endCol: 2,
    address: 'B7',
  })

  assert.deepEqual(parseSheetCitation("'Q1 ''25 Revenue'!$A$1:$C$5"), {
    kind: 'range',
    sheet: "Q1 '25 Revenue",
    row: 1,
    col: 1,
    startRow: 1,
    startCol: 1,
    endRow: 5,
    endCol: 3,
    address: 'A1:C5',
  })

  // Sheet names containing '!' still parse cleanly
  assert.deepEqual(parseSheetCitation('Budget!2025!9 · Total: 500'), {
    kind: 'row',
    sheet: 'Budget!2025',
    row: 9,
    col: null,
    startRow: 9,
    startCol: null,
    endRow: 9,
    endCol: null,
    address: '9',
  })

  // Embedded cell citation inside quote text
  const embedded = parseSheetCitation({ quote: 'Calculated in Summary!D14 as 4200' })
  assert.equal(embedded?.kind, 'cell')
  assert.equal(embedded?.sheet, 'Summary')
  assert.equal(embedded?.address, 'D14')
})

test('formatSelectionAsMarkdown builds A1-indexed Markdown table and locationLabel', () => {
  const grid = {
    '2,2': 'Region',
    '2,3': 'Q1 | Net',
    '3,2': 'West',
    '3,3': '3140',
  }
  const result = formatSelectionAsMarkdown({
    sheetName: 'Q1 Sales',
    startRow: 2,
    startCol: 2,
    endRow: 3,
    endCol: 3,
    getCellDisplay: (r, c) => grid[`${r},${c}`] || '',
  })

  assert.equal(result.locationLabel, "'Q1 Sales'!B2:C3")
  assert.equal(result.sourceType, 'sheet-range')
  assert.equal(
    result.markdown,
    [
      '| # | B | C |',
      '|---|---|---|',
      '| 2 | Region | Q1 \\| Net |',
      '| 3 | West | 3140 |',
    ].join('\n'),
  )
  assert.equal(formatSheetLocation('Sheet1', 2, 2, 10, 4), 'Sheet1!B2:D10')
})

test('computeWindowTiles aligns viewport bounds to paged sheet windows', () => {
  const tiles = computeWindowTiles(195, 55, 220, 65, 200, 60)
  assert.deepEqual(
    tiles.map((t) => [t.rowStart, t.colStart]),
    [
      [1, 1],
      [1, 61],
      [201, 1],
      [201, 61],
    ],
  )
})

test('computeViewRowOrder sorts numerically and filters while pinning row 1 header', () => {
  const data = {
    '1,1': 'Name',
    '1,2': 'Score',
    '2,1': 'Alice',
    '2,2': '20',
    '3,1': 'Bob',
    '3,2': '100',
    '4,1': 'Alice B',
    '4,2': '5',
  }
  const getCellDisplay = (r, c) => data[`${r},${c}`] || ''

  assert.deepEqual(
    computeViewRowOrder({ totalRows: 4, sortCol: 2, sortDir: 'desc', getCellDisplay }),
    [1, 3, 2, 4],
  )

  assert.deepEqual(
    computeViewRowOrder({
      totalRows: 4,
      filterCol: 1,
      filterQuery: 'alice',
      sortCol: 2,
      sortDir: 'asc',
      getCellDisplay,
    }),
    [1, 4, 2],
  )

  assert.equal(computeViewRowOrder({ totalRows: 4, getCellDisplay }), null)
})

test('formatSelectionAsMarkdown supports explicit rowIndices for filtered/sorted views', () => {
  const grid = {
    '1,1': 'Name',
    '1,2': 'Score',
    '2,1': 'Alice',
    '2,2': '20',
    '3,1': 'Bob',
    '3,2': '100',
    '4,1': 'Cara',
    '4,2': '50',
  }
  const result = formatSelectionAsMarkdown({
    sheetName: 'Sheet1',
    startRow: 2,
    startCol: 1,
    endRow: 4,
    endCol: 2,
    rowIndices: [4, 2],
    getCellDisplay: (r, c) => grid[`${r},${c}`] || '',
  })
  assert.equal(
    result.markdown,
    [
      '| # | A | B |',
      '|---|---|---|',
      '| 4 | Cara | 50 |',
      '| 2 | Alice | 20 |',
    ].join('\n'),
  )
})

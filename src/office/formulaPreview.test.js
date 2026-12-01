import test from 'node:test'
import assert from 'node:assert/strict'
import {
  createFormulaEvaluator,
  evaluateFormula,
  extractFormulaDependencies,
} from './formulaPreview.js'

test('evaluateFormula handles arithmetic, SUM, AVERAGE, IF, and cross-sheet refs', async () => {
  const sheets = {
    Sales: {
      '1,1': 10, // A1
      '2,1': 20, // A2
      '3,1': 30, // A3
      '4,1': '=SUM(A1:A3)', // A4 -> 60
      '1,2': 0, // B1
    },
    Rates: {
      '1,1': '0.15', // A1
    },
  }
  const getCell = (sheet, row, col) => sheets[sheet]?.[`${row},${col}`] ?? null

  const sumRes = await evaluateFormula('=SUM(A1:A3)', {
    activeSheet: 'Sales',
    getCell,
    position: { row: 4, col: 1, sheet: 'Sales' },
  })
  assert.equal(sumRes.ok, true)
  assert.equal(sumRes.displayValue, '60')
  assert.equal(sumRes.cachedValue, '60')

  const avgRes = await evaluateFormula('=AVERAGE(A1:A3)', {
    activeSheet: 'Sales',
    getCell,
  })
  assert.equal(avgRes.ok, true)
  assert.equal(avgRes.displayValue, '20')

  const ifRes = await evaluateFormula('=IF(A4>50, A4 * Rates!A1, 0)', {
    activeSheet: 'Sales',
    getCell,
    position: { row: 5, col: 1, sheet: 'Sales' },
  })
  assert.equal(ifRes.ok, true)
  assert.equal(ifRes.displayValue, '9')
  assert.equal(ifRes.cachedValue, '9')
})

test('evaluateFormula surfaces Excel errors (#DIV/0!, #NAME?, #REF!) and handles circular refs', async () => {
  const sheets = {
    Sheet1: {
      '1,1': 100,
      '2,1': 0,
      '3,1': '=D3',
      '3,4': '=A3',
    },
  }
  const getCell = (sheet, row, col) => sheets[sheet]?.[`${row},${col}`] ?? null

  const div0 = await evaluateFormula('=A1/A2', { activeSheet: 'Sheet1', getCell })
  assert.equal(div0.ok, false)
  assert.equal(div0.error, '#DIV/0!')
  assert.equal(div0.displayValue, '#DIV/0!')
  assert.equal(div0.cachedValue, undefined)

  const nameErr = await evaluateFormula('=NOT_A_REAL_FUNC(1, 2)', { activeSheet: 'Sheet1', getCell })
  assert.equal(nameErr.ok, false)
  assert.equal(nameErr.error, '#NAME?')
  assert.equal(nameErr.displayValue, '#NAME?')
  assert.equal(nameErr.cachedValue, undefined)

  const refLiteral = await evaluateFormula('=#REF! + 1', { activeSheet: 'Sheet1', getCell })
  assert.equal(refLiteral.ok, false)
  assert.equal(refLiteral.error, '#REF!')
  assert.equal(refLiteral.displayValue, '#REF!')

  const circular = await evaluateFormula('=A3', {
    activeSheet: 'Sheet1',
    getCell,
    position: { row: 3, col: 4, sheet: 'Sheet1' },
  })
  assert.equal(circular.ok, false)
  assert.equal(circular.error, '#REF!')
})

test('createFormulaEvaluator supports on-demand dependency preloading', async () => {
  const loadedWindows = []
  const remoteCells = {
    'Sheet2!50,2': 25,
    'Sheet2!51,2': 75,
  }
  const cache = {}

  const evaluator = await createFormulaEvaluator({
    activeSheet: 'Sheet1',
    getCell: (sheet, row, col) => cache[`${sheet}!${row},${col}`] ?? null,
    ensureLoaded: async (deps) => {
      loadedWindows.push(deps)
      for (const dep of deps) {
        if (dep.from && dep.to) {
          for (let r = dep.from.row; r <= dep.to.row; r += 1) {
            for (let c = dep.from.col; c <= dep.to.col; c += 1) {
              const key = `${dep.sheet}!${r},${c}`
              if (remoteCells[key] !== undefined) cache[key] = remoteCells[key]
            }
          }
        } else if (dep.row != null && dep.col != null) {
          const key = `${dep.sheet}!${dep.row},${dep.col}`
          if (remoteCells[key] !== undefined) cache[key] = remoteCells[key]
        }
      }
    },
  })

  const deps = await extractFormulaDependencies('=SUM(Sheet2!B50:B51)', {
    row: 1,
    col: 1,
    sheet: 'Sheet1',
  })
  assert.equal(deps.length, 1)

  const result = await evaluator.evaluate('=SUM(Sheet2!B50:B51)', {
    row: 1,
    col: 1,
    sheet: 'Sheet1',
  })
  assert.equal(loadedWindows.length, 1)
  assert.equal(result.ok, true)
  assert.equal(result.displayValue, '100')
})

test('evaluateFormula evaluates cell entries carrying formulas in value or rawValue', async () => {
  const sheets = {
    Sheet1: {
      '1,1': { value: 12 },
      '2,1': { rawValue: '=A1*2' },
      '3,1': { value: '=SUM(A1:A2)' },
    },
  }
  const res = await evaluateFormula('=A3+4', {
    activeSheet: 'Sheet1',
    getCell: (sheet, row, col) => sheets[sheet]?.[`${row},${col}`] ?? null,
    position: { row: 4, col: 1, sheet: 'Sheet1' },
  })
  assert.equal(res.ok, true)
  assert.equal(res.displayValue, '40')
})

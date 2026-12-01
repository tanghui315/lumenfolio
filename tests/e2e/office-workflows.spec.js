import { expect, test } from '@playwright/test'

test.describe('Office native editing, agent proposals, and deliverables', () => {
  test('Office toolbar actions, watch sync, and external-change conflict handling', async ({ page }) => {
    await page.goto('/?scenario=office')

    const xlsxRow = page.locator('[data-row-key="doc-doc-xlsx-1"]')
    await expect(xlsxRow).toBeVisible()
    await xlsxRow.click()

    await expect(page.getByTestId('office-toolbar')).toBeVisible()
    await expect(page.getByTestId('office-type-badge')).toHaveText('Excel')
    await expect(page.getByTestId('office-index-status')).toHaveText('indexed')

    // Active file-backed doc is registered with file_watch.
    await expect.poll(async () => page.evaluate(() => (
      window.__E2E_TAURI_MOCK__.getCalls('set_watched_document').at(-1)?.args?.documentId || null
    ))).toBe('doc-xlsx-1')

    // Toolbar buttons invoke expected backend commands.
    await page.getByTestId('office-open-system-btn').click()
    await page.getByTestId('office-reveal-btn').click()
    await page.getByTestId('office-reindex-btn').click()

    await expect.poll(async () => page.evaluate(() => ({
      openSystem: window.__E2E_TAURI_MOCK__.getCalls('open_document_in_default_app').length,
      reveal: window.__E2E_TAURI_MOCK__.getCalls('reveal_document_in_file_manager').length,
      reindex: window.__E2E_TAURI_MOCK__.getCalls('enqueue_document_reindex').length,
    }))).toEqual({ openSystem: 1, reveal: 1, reindex: 1 })

    // Clean external file change reloads without showing conflict banner.
    const readsBefore = await page.evaluate(() => (
      window.__E2E_TAURI_MOCK__.getCalls('read_xlsx_sheet_window').length
    ))
    await page.evaluate(() => {
      window.__E2E_TAURI_MOCK__.emit('lumenfolio://office-file-changed', {
        documentId: 'doc-xlsx-1',
        kind: 'modified',
        modified: 1700000888,
        fileSize: 6144,
      })
    })
    await expect.poll(async () => page.evaluate(() => (
      window.__E2E_TAURI_MOCK__.getCalls('read_xlsx_sheet_window').length
    ))).toBeGreaterThan(readsBefore)
    await expect(page.getByTestId('office-external-banner')).toHaveCount(0)

    // Dirty external file change surfaces non-blocking conflict banner and preserves edits.
    await page.locator('[data-testid="sheet-cell"][data-address="B2"]').click()
    await page.getByTestId('sheet-formula-input').fill('3999')
    await page.getByTestId('sheet-formula-input').press('Enter')
    await expect(page.getByTestId('office-dirty-badge')).toBeVisible()

    await page.evaluate(() => {
      window.__E2E_TAURI_MOCK__.emit('lumenfolio://office-file-changed', {
        documentId: 'doc-xlsx-1',
        kind: 'modified',
        modified: 1700000999,
        fileSize: 6400,
      })
    })
    await expect(page.getByTestId('office-external-banner')).toBeVisible()
    await page.getByTestId('office-dismiss-external-btn').click()
    await expect(page.getByTestId('office-external-banner')).toHaveCount(0)
    await expect(page.locator('[data-testid="sheet-cell"][data-address="B2"]')).toContainText('3999')
  })

  test('PPTX citation click jumps to target slide and Word text selection avoids broken page label', async ({ page }) => {
    await page.goto('/?scenario=office')

    // Open Budget.xlsx first so ChatPane is visible in split mode, then ask for a PPTX citation.
    await page.locator('[data-row-key="doc-doc-xlsx-1"]').click()
    await expect(page.getByTestId('office-sheet-editor')).toBeVisible()

    await page.evaluate(() => {
      window.__E2E_TAURI_MOCK__.setNextAskScenario('pptx-citation')
    })
    const composer = page.locator('.chat-composer textarea')
    const submitBtn = page.locator('.chat-composer button.submit-btn')
    await expect(submitBtn).toBeEnabled()
    await composer.fill('What is the Q4 revenue target in Q4Deck?')
    await submitBtn.click()

    const evidenceChip = page.locator('.evidence-chip').first()
    await expect(evidenceChip).toBeVisible()
    await evidenceChip.click()

    // Should switch to Q4Deck.pptx, mount slide index 1 (page 2), and highlight it.
    await expect(page.getByTestId('office-type-badge')).toHaveText('PowerPoint')
    await expect(page.getByTestId('office-pptx-host')).toBeVisible()
    await expect(page.locator('.office-pptx-host [data-slide-index="1"]')).toBeVisible()
    await expect(page.locator('.office-pptx-host .office-cite-hit')).toBeVisible()

    // Switch to Report.docx, select text, and click Ask AI.
    await page.locator('[data-row-key="doc-doc-docx-1"]').click()
    await expect(page.getByTestId('office-docx-host')).toBeVisible()
    await expect(page.locator('.office-docx-host p').first()).toBeVisible()

    await page.evaluate(() => {
      const host = document.querySelector('.office-docx-host')
      const paragraph = host?.querySelector('p')
      if (!host || !paragraph) throw new Error('Missing docx paragraph')
      const range = document.createRange()
      range.selectNodeContents(paragraph)
      const sel = window.getSelection()
      sel.removeAllRanges()
      sel.addRange(range)
      host.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }))
    })

    await expect(page.getByTestId('office-selection-bar')).toBeVisible()
    await page.getByTestId('office-selection-ask').click()

    const pendingLabel = page.getByTestId('chat-pending-selection-label')
    await expect(pendingLabel).toBeVisible()
    await expect(pendingLabel).toContainText('Word selection')
    await expect(pendingLabel).not.toContainText('第页')
    await expect(pendingLabel).not.toContainText(/Page\s+·/)
  })

  test('Sheet virtual scroll past 500 rows, live formula preview, dirty guard modal, and undo write', async ({ page }) => {
    await page.goto('/?scenario=office')

    await page.locator('[data-row-key="doc-doc-xlsx-1"]').click()
    await expect(page.getByTestId('office-sheet-editor')).toBeVisible()

    // Scroll past old 500-row cap to row 750.
    const viewport = page.getByTestId('sheet-viewport')
    await viewport.evaluate((el) => {
      el.scrollTop = 740 * 28
      el.dispatchEvent(new Event('scroll', { bubbles: true }))
    })
    await expect(page.locator('[data-testid="sheet-cell"][data-address="A750"]')).toContainText('Row 750')
    await expect(page.locator('[data-testid="sheet-cell"][data-address="B750"]')).toContainText('999')

    // Scroll back to top and edit B2, checking live formula evaluation in B4 (=SUM(B2:B3)).
    await viewport.evaluate((el) => {
      el.scrollTop = 0
      el.dispatchEvent(new Event('scroll', { bubbles: true }))
    })
    await expect(page.locator('[data-testid="sheet-cell"][data-address="B2"]')).toContainText('3140')
    await page.locator('[data-testid="sheet-cell"][data-address="B2"]').click()
    await page.getByTestId('sheet-formula-input').fill('4000')
    await page.getByTestId('sheet-formula-input').press('Enter')

    await expect(page.locator('[data-testid="sheet-cell"][data-address="B4"]')).toContainText('6860')
    await expect(page.getByTestId('office-dirty-badge')).toBeVisible()

    // Attempt to switch away -> dirty modal intercepts BEFORE selectedDocId changes.
    await page.locator('[data-row-key="doc-doc-pptx-1"]').click()
    await expect(page.getByTestId('office-dirty-modal')).toBeVisible()
    await expect(page.getByTestId('office-type-badge')).toHaveText('Excel')

    // Cancel keeps user on Budget.xlsx with dirty edit intact.
    await page.getByTestId('office-dirty-cancel').click()
    await expect(page.getByTestId('office-dirty-modal')).toHaveCount(0)
    await expect(page.getByTestId('office-type-badge')).toHaveText('Excel')
    await expect(page.getByTestId('office-dirty-badge')).toBeVisible()

    // Retry switch -> Save & continue persists via apply_xlsx_patches and switches to Q4Deck.pptx.
    await page.locator('[data-row-key="doc-doc-pptx-1"]').click()
    await expect(page.getByTestId('office-dirty-modal')).toBeVisible()
    await page.getByTestId('office-dirty-save').click()
    await expect(page.getByTestId('office-dirty-modal')).toHaveCount(0)
    await expect(page.getByTestId('office-type-badge')).toHaveText('PowerPoint')

    // Switch back to Budget.xlsx -> verify persisted edit & Undo last write restores 3140.
    await page.locator('[data-row-key="doc-doc-xlsx-1"]').click()
    await expect(page.locator('[data-testid="sheet-cell"][data-address="B2"]')).toContainText('4000')
    await expect(page.getByTestId('office-undo-write-btn')).toBeVisible()
    await page.getByTestId('office-undo-write-btn').click()
    await expect(page.locator('[data-testid="sheet-cell"][data-address="B2"]')).toContainText('3140')
  })

  test('Agent edit proposal card applies patch, persists state across reload, and supports undo', async ({ page }) => {
    await page.goto('/?scenario=office')

    await page.locator('[data-row-key="doc-doc-xlsx-1"]').click()
    await expect(page.getByTestId('office-sheet-editor')).toBeVisible()

    await page.evaluate(() => {
      window.__E2E_TAURI_MOCK__.setNextAskScenario('sheet-edit-proposal')
    })
    const composer = page.locator('.chat-composer textarea')
    const submitBtn = page.locator('.chat-composer button.submit-btn')
    await expect(submitBtn).toBeEnabled()
    await composer.fill('Update West revenue to 3500')
    await submitBtn.click()

    const card = page.getByTestId('office-proposal-card')
    await expect(card).toBeVisible()
    await expect(card).toContainText('3140')
    await expect(card).toContainText('3500')

    await page.getByTestId('office-proposal-apply').click()
    await expect(page.getByTestId('office-proposal-status-applied')).toBeVisible()
    await expect(page.locator('[data-testid="sheet-cell"][data-address="B2"]')).toContainText('3500')

    // Reload browser page: persisted SQLite proposal state locks the card as Applied.
    await page.reload()
    await expect(page.locator('[data-row-key="doc-doc-xlsx-1"]')).toBeVisible()
    await page.locator('[data-row-key="doc-doc-xlsx-1"]').click()
    await expect(page.getByTestId('office-proposal-status-applied')).toBeVisible()
    await expect(page.getByTestId('office-proposal-apply')).toHaveCount(0)

    // Undo from proposal card restores 3140.
    await page.getByTestId('office-proposal-undo').click()
    await expect(page.getByTestId('office-proposal-status-undone')).toBeVisible()
    await expect(page.locator('[data-testid="sheet-cell"][data-address="B2"]')).toContainText('3140')
  })

  test('Deliverable generation (.xlsx & .pptx), persistence across reload, note export to .docx, and Settings dir', async ({ page }) => {
    await page.goto('/?scenario=office')

    // Centered home chat (library-wide deliverable generation).
    const composer = page.locator('.chat-composer textarea')
    const submitBtn = page.locator('.chat-composer button.submit-btn')
    await expect(composer).toBeVisible()
    await expect(submitBtn).toBeEnabled()

    await page.evaluate(() => {
      window.__E2E_TAURI_MOCK__.setNextAskScenario('deliverable-xlsx')
    })
    await composer.fill('Create an Excel summary of Q4 revenue')
    await submitBtn.click()

    await expect(page.getByTestId('office-proposal-card')).toBeVisible()
    await page.getByTestId('office-deliverable-generate').click()

    // Newly generated Excel deliverable enters workspace and opens immediately.
    await expect(page.getByTestId('office-type-badge')).toHaveText('Excel')
    await expect(page.getByTestId('office-sheet-editor')).toBeVisible()
    await expect(page.locator('[data-testid="sheet-cell"][data-address="A1"]')).toContainText('Region')

    // Reload keeps deliverable card locked as Generated + Open Document.
    await page.reload()
    await expect(page.getByTestId('office-deliverable-status-done')).toBeVisible()
    await expect(page.getByTestId('office-deliverable-generate')).toHaveCount(0)
    await page.getByTestId('office-deliverable-open').click()
    await expect(page.getByTestId('office-sheet-editor')).toBeVisible()

    // Generate PPTX deliverable using lazy-loaded pptxBuilder.js -> save_generated_office_file.
    await expect(submitBtn).toBeEnabled()
    await page.evaluate(() => {
      window.__E2E_TAURI_MOCK__.setNextAskScenario('deliverable-pptx')
    })
    await composer.fill('Build a PowerPoint briefing deck')
    await submitBtn.click()

    const pptxCard = page.getByTestId('office-proposal-card').last()
    await expect(pptxCard).toBeVisible()
    await pptxCard.getByTestId('office-deliverable-generate').click()

    await expect(page.getByTestId('office-type-badge')).toHaveText('PowerPoint')
    await expect(page.getByTestId('office-pptx-host')).toBeVisible()
    const savedCalls = await page.evaluate(() => (
      window.__E2E_TAURI_MOCK__.getCalls('save_generated_office_file')
    ))
    expect(savedCalls.length).toBe(1)
    expect(savedCalls[0].args.format).toBe('pptx')
    expect(savedCalls[0].args.bytes.slice(0, 4)).toEqual([0x50, 0x4b, 0x03, 0x04])

    // Note export to .docx.
    await page.locator('[data-row-key="doc-doc-note-1"]').click()
    await expect(page.getByTestId('note-export-docx')).toBeVisible()
    await page.getByTestId('note-export-docx').click()
    await expect.poll(async () => page.evaluate(() => (
      window.__E2E_TAURI_MOCK__.getCalls('export_note_to_docx').length
    ))).toBe(1)

    // Settings -> General -> Deliverables directory selector.
    await page.getByRole('button', { name: 'Settings' }).click()
    await page.getByRole('button', { name: /General/i }).click()
    const dirInput = page.getByTestId('settings-deliverables-dir-input')
    await expect(dirInput).toHaveValue('/tmp/lumenfolio-e2e/Deliverables')
    await page.getByTestId('settings-deliverables-dir-browse').click()
    await expect(dirInput).toHaveValue('/tmp/lumenfolio-e2e/CustomDeliverables')
  })
})

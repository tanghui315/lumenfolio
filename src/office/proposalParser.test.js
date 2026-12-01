import test from 'node:test'
import assert from 'node:assert/strict'
import { extractOfficeProposals } from './proposalParser.js'

test('extractOfficeProposals returns all valid tool_result proposals and ignores tool_call / error / unvalidated events', () => {
  const message = {
    id: 'a-100',
    turnId: 'agent-a-100',
    activityEvents: [
      // Ignored: running tool_call (not tool_result)
      {
        type: 'tool_call',
        status: 'running',
        tool: {
          name: 'propose_sheet_edit',
          args: {
            documentId: 'doc-1',
            resolvedOps: [{ op: 'set_cell', sheet: 'Sheet1', cell: 'B2', value: '99' }],
          },
        },
      },
      // Ignored: errored tool_result
      {
        type: 'tool_result',
        status: 'error',
        tool: {
          name: 'propose_docx_edit',
          args: {
            documentId: 'doc-2',
            patches: [{ paragraphIndex: 1, oldText: 'a', newText: 'b' }],
          },
        },
        result: { count: 0, error: 'Paragraph contains hyperlink' },
      },
      // Ignored: completed tool_result whose result.error is set
      {
        type: 'tool_result',
        status: 'completed',
        tool: {
          name: 'propose_office_deliverable',
          args: { format: 'pptx', deliverableSpec: { slides: [] } },
        },
        result: { count: 0, error: 'Validation failed' },
      },
      // Ignored: missing server-validated deliverableSpec (raw unvalidated spec)
      {
        type: 'tool_result',
        status: 'completed',
        tool: {
          name: 'propose_office_deliverable',
          args: { format: 'xlsx', spec: { sheets: [] } },
        },
      },
      // Accepted #1 (index 4): sheet edit
      {
        type: 'tool_result',
        status: 'completed',
        tool: {
          name: 'propose_sheet_edit',
          args: {
            documentId: 'doc-xlsx',
            documentTitle: 'Budget.xlsx',
            summary: 'Update Q4 forecast',
            expectedModified: 1700000000,
            resolvedOps: [
              { op: 'set_cell', sheet: 'Sheet1', cell: 'B7', value: '500', beforeValue: '400', afterValue: '500' },
            ],
          },
        },
      },
      // Accepted #2 (index 5): docx edit
      {
        type: 'tool_result',
        status: 'completed',
        tool: {
          name: 'propose_docx_edit',
          args: {
            documentId: 'doc-docx',
            documentTitle: 'Memo.docx',
            summary: 'Fix typo in conclusion',
            expectedModified: 1700000100,
            patches: [
              { paragraphIndex: 4, role: 'body', oldText: 'teh', newText: 'the', beforeText: 'teh', afterText: 'the' },
            ],
          },
        },
      },
      // Accepted #3 (index 6): deliverable
      {
        type: 'tool_result',
        status: 'completed',
        tool: {
          name: 'propose_office_deliverable',
          args: {
            documentId: '',
            summary: 'Executive deck',
            format: 'pptx',
            suggestedTitle: 'Q4 Review',
            targetCollectionId: 'col-1',
            deliverableSpec: {
              theme: 'ocean',
              slides: [{ layout: 'title', title: 'Q4 Review' }],
            },
          },
        },
      },
    ],
  }

  const proposals = extractOfficeProposals(message)
  assert.equal(proposals.length, 3)

  assert.equal(proposals[0].key, 'agent-a-100:4')
  assert.equal(proposals[0].turnId, 'agent-a-100')
  assert.equal(proposals[0].eventIndex, 4)
  assert.equal(proposals[0].kind, 'sheet_edit')
  assert.equal(proposals[0].resolvedOps.length, 1)

  assert.equal(proposals[1].key, 'agent-a-100:5')
  assert.equal(proposals[1].eventIndex, 5)
  assert.equal(proposals[1].kind, 'docx_edit')
  assert.equal(proposals[1].patches.length, 1)

  assert.equal(proposals[2].key, 'agent-a-100:6')
  assert.equal(proposals[2].eventIndex, 6)
  assert.equal(proposals[2].kind, 'deliverable')
  assert.equal(proposals[2].format, 'pptx')
  assert.equal(proposals[2].suggestedTitle, 'Q4 Review')
  assert.equal(proposals[2].targetCollectionId, 'col-1')
})

test('extractOfficeProposals falls back to retrievalTrace.events when activityEvents is empty', () => {
  const proposals = extractOfficeProposals({
    id: 'm1',
    activityEvents: [],
    retrievalTrace: {
      events: [
        {
          type: 'tool_result',
          status: 'completed',
          tool: {
            name: 'propose_office_deliverable',
            args: {
              format: 'docx',
              suggestedTitle: 'Brief',
              deliverableSpec: { sections: [{ heading: 'Intro', paragraphs: ['Hi'] }] },
            },
          },
        },
      ],
    },
  })
  assert.equal(proposals.length, 1)
  assert.equal(proposals[0].key, 'm1:0')
  assert.equal(proposals[0].turnId, '')
  assert.equal(proposals[0].format, 'docx')
})

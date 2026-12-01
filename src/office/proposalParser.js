export const OFFICE_PROPOSAL_TOOLS = new Set([
  'propose_sheet_edit',
  'propose_docx_edit',
  'propose_office_deliverable',
])

const VALID_DELIVERABLE_FORMATS = new Set(['xlsx', 'docx', 'pptx'])

function normalizeProposalFromEvent(event, eventIndex, message) {
  if (!event || typeof event !== 'object') return null
  if (event.type !== 'tool_result') return null
  if (event.status === 'error') return null
  if (event.result?.error) return null

  const toolName = String(event.tool?.name || '')
  if (!OFFICE_PROPOSAL_TOOLS.has(toolName)) return null

  const args = event.tool?.args
  if (!args || typeof args !== 'object') return null

  const turnId = String(message?.turnId || message?.activityEventId || '').trim()
  const messageKey = turnId || String(message?.id || 'msg')
  const key = `${messageKey}:${eventIndex}`

  if (toolName === 'propose_sheet_edit') {
    if (!Array.isArray(args.resolvedOps) || args.resolvedOps.length === 0) return null
    return {
      key,
      turnId,
      eventIndex,
      toolName,
      kind: 'sheet_edit',
      documentId: String(args.documentId || ''),
      documentTitle: String(args.documentTitle || ''),
      summary: String(args.summary || ''),
      expectedModified: args.expectedModified ?? null,
      ops: Array.isArray(args.ops) ? args.ops : args.resolvedOps,
      resolvedOps: args.resolvedOps,
      patches: [],
      format: 'xlsx',
      suggestedTitle: '',
      targetCollectionId: null,
      deliverableSpec: null,
    }
  }

  if (toolName === 'propose_docx_edit') {
    const patches = Array.isArray(args.patches)
      ? args.patches
      : (Array.isArray(args.resolvedPatches) ? args.resolvedPatches : null)
    if (!patches || patches.length === 0) return null
    const hasServerValidation = patches.every(
      (patch) => patch && typeof patch === 'object' && (patch.paragraphIndex != null || patch.beforeText != null || patch.oldText != null),
    )
    if (!hasServerValidation) return null
    return {
      key,
      turnId,
      eventIndex,
      toolName,
      kind: 'docx_edit',
      documentId: String(args.documentId || ''),
      documentTitle: String(args.documentTitle || ''),
      summary: String(args.summary || ''),
      expectedModified: args.expectedModified ?? null,
      ops: [],
      resolvedOps: [],
      patches,
      format: 'docx',
      suggestedTitle: '',
      targetCollectionId: null,
      deliverableSpec: null,
    }
  }

  if (toolName === 'propose_office_deliverable') {
    const format = String(args.format || '').trim().toLowerCase()
    if (!VALID_DELIVERABLE_FORMATS.has(format)) return null
    const deliverableSpec = args.deliverableSpec && typeof args.deliverableSpec === 'object'
      ? args.deliverableSpec
      : (args.validated === true && args.spec && typeof args.spec === 'object' ? args.spec : null)
    if (!deliverableSpec) return null
    return {
      key,
      turnId,
      eventIndex,
      toolName,
      kind: 'deliverable',
      documentId: String(args.documentId || ''),
      documentTitle: String(args.documentTitle || ''),
      summary: String(args.summary || ''),
      expectedModified: null,
      ops: [],
      resolvedOps: [],
      patches: [],
      format,
      suggestedTitle: String(args.suggestedTitle || deliverableSpec.title || ''),
      targetCollectionId: args.targetCollectionId ? String(args.targetCollectionId) : null,
      deliverableSpec,
    }
  }

  return null
}

/**
 * Extract ALL server-validated Office proposals from a message's
 * `activityEvents` or `retrievalTrace.events`.
 *
 * Strictly ignores streaming `tool_call` events, `status === 'error'` /
 * `result.error` failures, and unvalidated arguments, while preserving every
 * valid proposal across multi-proposal turns.
 */
export function extractOfficeProposals(message) {
  const events = message?.activityEvents?.length
    ? message.activityEvents
    : (message?.retrievalTrace?.events || [])
  if (!Array.isArray(events) || events.length === 0) return []

  const proposals = []
  for (let index = 0; index < events.length; index += 1) {
    const proposal = normalizeProposalFromEvent(events[index], index, message)
    if (proposal) proposals.push(proposal)
  }
  return proposals
}

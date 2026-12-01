const PDF_BASE64 = 'JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA2MTIgNzkyXSAvQ29udGVudHMgNCAwIFIgL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgNSAwIFIgPj4gPj4gPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA2NiA+PgpzdHJlYW0KQlQgL0YxIDE4IFRmIDcyIDcwMCBUZCAoR29hbCBIaW50IEdlbmVyYXRpb24pIFRqIDAgLTMyIFRkIChOZXVyYWwgU2tpbW1lcikgVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjYyIDAwMDAwIG4gCjAwMDAwMDAzNzggMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0NDgKJSVFT0YK'
const STORAGE_KEY = 'lf_e2e_office_mock_state_v1'

export const SERIALIZE_TO_IPC_FN = '__TAURI_TO_IPC_KEY__'

export class Resource {
  constructor(rid) {
    this.rid = rid
  }
  async close() {}
}

export class PluginListener {
  constructor(plugin, event, channelId) {
    this.plugin = plugin
    this.event = event
    this.channelId = channelId
  }
  async unregister() {}
}

export class Channel {
  constructor(onmessage = () => {}) {
    this.id = nextCallbackId()
    this.onmessage = onmessage
  }
  toJSON() {
    return `__CHANNEL__:${this.id}`
  }
}

export function isTauri() {
  return false
}

export function convertFileSrc(filePath) {
  return String(filePath || '')
}

export async function checkPermissions() {
  return {}
}

export async function requestPermissions() {
  return {}
}

export async function addPluginListener(plugin, event, cb) {
  return new PluginListener(plugin, event, transformCallback(cb))
}

let callbackCounter = 1
const callbackRegistry = new Map()
const eventListeners = new Map()
const recordedCalls = []

function nextCallbackId() {
  callbackCounter += 1
  return callbackCounter
}

export function transformCallback(callback, once = false) {
  const id = nextCallbackId()
  callbackRegistry.set(id, { callback, once })
  return id
}

function dispatchMockEvent(eventName, payload) {
  const entries = eventListeners.get(eventName)
  if (!entries || !entries.size) return
  for (const [eventId, handlerId] of Array.from(entries.entries())) {
    const entry = callbackRegistry.get(handlerId)
    if (!entry?.callback) continue
    if (entry.once) {
      callbackRegistry.delete(handlerId)
      entries.delete(eventId)
    }
    try {
      entry.callback({ event: eventName, id: eventId, payload })
    } catch (err) {
      console.warn('Mock event listener error', eventName, err)
    }
  }
}

function base64ToBytes(value) {
  const binary = atob(value)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index)
  }
  return bytes
}

function bytesToBase64(bytes) {
  let binary = ''
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i])
  }
  return btoa(binary)
}

const CRC_TABLE = (() => {
  const table = new Uint32Array(256)
  for (let n = 0; n < 256; n += 1) {
    let c = n
    for (let k = 0; k < 8; k += 1) {
      c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1)
    }
    table[n] = c >>> 0
  }
  return table
})()

function crc32(bytes) {
  let c = 0xffffffff
  for (let i = 0; i < bytes.length; i += 1) {
    c = CRC_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8)
  }
  return (c ^ 0xffffffff) >>> 0
}

function buildStoreZip(files) {
  const encoder = new TextEncoder()
  const parts = []
  const central = []
  let offset = 0

  for (const [name, rawContent] of files) {
    const nameBytes = encoder.encode(name)
    const data = rawContent instanceof Uint8Array ? rawContent : encoder.encode(String(rawContent))
    const crc = crc32(data)

    const local = new Uint8Array(30 + nameBytes.length)
    const lv = new DataView(local.buffer)
    lv.setUint32(0, 0x04034b50, true)
    lv.setUint16(4, 20, true)
    lv.setUint16(6, 0x0800, true)
    lv.setUint16(8, 0, true)
    lv.setUint16(10, 0, true)
    lv.setUint16(12, 0, true)
    lv.setUint32(14, crc, true)
    lv.setUint32(18, data.length, true)
    lv.setUint32(22, data.length, true)
    lv.setUint16(26, nameBytes.length, true)
    lv.setUint16(28, 0, true)
    local.set(nameBytes, 30)

    const cd = new Uint8Array(46 + nameBytes.length)
    const cv = new DataView(cd.buffer)
    cv.setUint32(0, 0x02014b50, true)
    cv.setUint16(4, 20, true)
    cv.setUint16(6, 20, true)
    cv.setUint16(8, 0x0800, true)
    cv.setUint16(10, 0, true)
    cv.setUint16(12, 0, true)
    cv.setUint16(14, 0, true)
    cv.setUint32(16, crc, true)
    cv.setUint32(20, data.length, true)
    cv.setUint32(24, data.length, true)
    cv.setUint16(28, nameBytes.length, true)
    cv.setUint16(30, 0, true)
    cv.setUint16(32, 0, true)
    cv.setUint16(34, 0, true)
    cv.setUint16(36, 0, true)
    cv.setUint32(38, 0, true)
    cv.setUint32(42, offset, true)
    cd.set(nameBytes, 46)

    parts.push(local, data)
    central.push(cd)
    offset += local.length + data.length
  }

  const centralSize = central.reduce((sum, item) => sum + item.length, 0)
  const eocd = new Uint8Array(22)
  const ev = new DataView(eocd.buffer)
  ev.setUint32(0, 0x06054b50, true)
  ev.setUint16(4, 0, true)
  ev.setUint16(6, 0, true)
  ev.setUint16(8, files.length, true)
  ev.setUint16(10, files.length, true)
  ev.setUint32(12, centralSize, true)
  ev.setUint32(16, offset, true)
  ev.setUint16(20, 0, true)

  const total = offset + centralSize + eocd.length
  const out = new Uint8Array(total)
  let pos = 0
  for (const chunk of parts) {
    out.set(chunk, pos)
    pos += chunk.length
  }
  for (const chunk of central) {
    out.set(chunk, pos)
    pos += chunk.length
  }
  out.set(eocd, pos)
  return out
}

function escapeXml(value) {
  return String(value || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
}

function buildMockDocxBytes(paragraphs) {
  const bodyXml = paragraphs
    .map((text) => `<w:p><w:r><w:t>${escapeXml(text)}</w:t></w:r></w:p>`)
    .join('')
  return buildStoreZip([
    ['[Content_Types].xml', '<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>'],
    ['_rels/.rels', '<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>'],
    ['word/document.xml', `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>${bodyXml}</w:body></w:document>`],
  ])
}

function buildMockPptxBytes(slides) {
  const slideOverrides = slides
    .map((_, idx) => `<Override PartName="/ppt/slides/slide${idx + 1}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>`)
    .join('')
  const sldIds = slides
    .map((_, idx) => `<p:sldId id="${256 + idx}" r:id="rId${idx + 1}"/>`)
    .join('')
  const slideRels = slides
    .map((_, idx) => `<Relationship Id="rId${idx + 1}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide${idx + 1}.xml"/>`)
    .join('')
  const files = [
    ['[Content_Types].xml', `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>${slideOverrides}</Types>`],
    ['_rels/.rels', '<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>'],
    ['ppt/presentation.xml', `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:sldIdLst>${sldIds}</p:sldIdLst><p:sldSz cx="9144000" cy="5143500"/></p:presentation>`],
    ['ppt/_rels/presentation.xml.rels', `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">${slideRels}</Relationships>`],
  ]
  slides.forEach((text, idx) => {
    files.push([
      `ppt/slides/slide${idx + 1}.xml`,
      `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="457200"/><a:ext cx="8229600" cy="1143000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="2400"/><a:t>${escapeXml(text)}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>`,
    ])
  })
  return buildStoreZip(files)
}

function colLettersToIndex(letters) {
  let n = 0
  for (const ch of String(letters || '').toUpperCase()) {
    n = n * 26 + (ch.charCodeAt(0) - 64)
  }
  return n
}

function indexToColLetters(index) {
  let n = index
  let out = ''
  while (n > 0) {
    out = String.fromCharCode(65 + ((n - 1) % 26)) + out
    n = Math.floor((n - 1) / 26)
  }
  return out
}

function parseA1(addr) {
  const match = /^([A-Z]+)(\d+)$/i.exec(String(addr || '').trim())
  if (!match) return null
  return { col: colLettersToIndex(match[1]), row: Number(match[2]), address: `${match[1].toUpperCase()}${match[2]}` }
}

function isOfficeScenario() {
  if (typeof window === 'undefined') return false
  const params = new URLSearchParams(window.location.search)
  return params.get('scenario') === 'office'
}

function createInitialOfficeState() {
  const initialSummaryCells = {
    A1: { row: 1, col: 1, address: 'A1', rawValue: 'Region', formula: null, displayValue: 'Region', dataType: 'string', bold: true, italic: false, align: '', numFmt: '' },
    B1: { row: 1, col: 2, address: 'B1', rawValue: 'Revenue', formula: null, displayValue: 'Revenue', dataType: 'string', bold: true, italic: false, align: '', numFmt: '' },
    C1: { row: 1, col: 3, address: 'C1', rawValue: 'Target', formula: null, displayValue: 'Target', dataType: 'string', bold: true, italic: false, align: '', numFmt: '' },
    A2: { row: 2, col: 1, address: 'A2', rawValue: 'West', formula: null, displayValue: 'West', dataType: 'string', bold: false, italic: false, align: '', numFmt: '' },
    B2: { row: 2, col: 2, address: 'B2', rawValue: '3140', formula: null, displayValue: '3140', dataType: 'number', bold: false, italic: false, align: 'right', numFmt: '' },
    C2: { row: 2, col: 3, address: 'C2', rawValue: '4000', formula: null, displayValue: '4000', dataType: 'number', bold: false, italic: false, align: 'right', numFmt: '' },
    A3: { row: 3, col: 1, address: 'A3', rawValue: 'East', formula: null, displayValue: 'East', dataType: 'string', bold: false, italic: false, align: '', numFmt: '' },
    B3: { row: 3, col: 2, address: 'B3', rawValue: '2860', formula: null, displayValue: '2860', dataType: 'number', bold: false, italic: false, align: 'right', numFmt: '' },
    C3: { row: 3, col: 3, address: 'C3', rawValue: '3000', formula: null, displayValue: '3000', dataType: 'number', bold: false, italic: false, align: 'right', numFmt: '' },
    A4: { row: 4, col: 1, address: 'A4', rawValue: 'Total', formula: null, displayValue: 'Total', dataType: 'string', bold: true, italic: false, align: '', numFmt: '' },
    B4: { row: 4, col: 2, address: 'B4', rawValue: '=SUM(B2:B3)', formula: '=SUM(B2:B3)', displayValue: '6000', dataType: 'formula', bold: true, italic: false, align: 'right', numFmt: '' },
    C4: { row: 4, col: 3, address: 'C4', rawValue: '=SUM(C2:C3)', formula: '=SUM(C2:C3)', displayValue: '7000', dataType: 'formula', bold: true, italic: false, align: 'right', numFmt: '' },
    A750: { row: 750, col: 1, address: 'A750', rawValue: 'Row 750', formula: null, displayValue: 'Row 750', dataType: 'string', bold: false, italic: false, align: '', numFmt: '' },
    B750: { row: 750, col: 2, address: 'B750', rawValue: '999', formula: null, displayValue: '999', dataType: 'number', bold: false, italic: false, align: 'right', numFmt: '' },
  }
  const initialDetailsCells = {
    A1: { row: 1, col: 1, address: 'A1', rawValue: 'Account', formula: null, displayValue: 'Account', dataType: 'string', bold: true, italic: false, align: '', numFmt: '' },
    B1: { row: 1, col: 2, address: 'B1', rawValue: 'Status', formula: null, displayValue: 'Status', dataType: 'string', bold: true, italic: false, align: '', numFmt: '' },
    A2: { row: 2, col: 1, address: 'A2', rawValue: 'Enterprise', formula: null, displayValue: 'Enterprise', dataType: 'string', bold: false, italic: false, align: '', numFmt: '' },
    B2: { row: 2, col: 2, address: 'B2', rawValue: 'Active', formula: null, displayValue: 'Active', dataType: 'string', bold: false, italic: false, align: '', numFmt: '' },
  }
  const pptxBytes = buildMockPptxBytes([
    'Slide 1 Executive Overview',
    'Slide 2 Q4 Revenue Target 4200',
    'Slide 3 Appendix Risk Notes',
  ])
  return {
    nextAskScenario: 'default',
    watchedDocumentId: null,
    deliverablesDir: '/tmp/lumenfolio-e2e/Deliverables',
    docCounter: 1,
    roots: [
      { id: 'root-office', path: '/tmp/lumenfolio-e2e/office' },
      { id: 'root-knowledge-base', path: 'lumenfolio://knowledge' },
    ],
    collections: [
      { id: 'col-q4', parentId: null, name: 'Q4 Reports', position: 0 },
    ],
    docs: [
      {
        id: 'doc-xlsx-1',
        workspace_root_id: 'root-office',
        title: 'Budget.xlsx',
        short_title: 'Budget.xlsx',
        path: '/tmp/lumenfolio-e2e/office/Budget.xlsx',
        content_type: 'xlsx',
        collection_id: 'col-q4',
        position: 0,
        size: 4096,
        modified: 1700000100,
        page_count: 0,
        current_page: 1,
        index_status: 'indexed',
        index_version: 1,
        current_index_version: 1,
        tree_ready: true,
        visual_index_status: 'pending',
        visual_index_version: 0,
        visual_index_error: '',
      },
      {
        id: 'doc-pptx-1',
        workspace_root_id: 'root-office',
        title: 'Q4Deck.pptx',
        short_title: 'Q4Deck.pptx',
        path: '/tmp/lumenfolio-e2e/office/Q4Deck.pptx',
        content_type: 'pptx',
        collection_id: 'col-q4',
        position: 1,
        size: 8192,
        modified: 1700000200,
        page_count: 3,
        current_page: 1,
        index_status: 'indexed',
        index_version: 1,
        current_index_version: 1,
        tree_ready: true,
        visual_index_status: 'pending',
        visual_index_version: 0,
        visual_index_error: '',
      },
      {
        id: 'doc-docx-1',
        workspace_root_id: 'root-office',
        title: 'Report.docx',
        short_title: 'Report.docx',
        path: '/tmp/lumenfolio-e2e/office/Report.docx',
        content_type: 'docx',
        collection_id: null,
        position: 0,
        size: 5120,
        modified: 1700000300,
        page_count: 0,
        current_page: 1,
        index_status: 'indexed',
        index_version: 1,
        current_index_version: 1,
        tree_ready: true,
        visual_index_status: 'pending',
        visual_index_version: 0,
        visual_index_error: '',
      },
      {
        id: 'doc-note-1',
        workspace_root_id: 'root-knowledge-base',
        title: 'Meeting Notes',
        short_title: 'Meeting Notes',
        path: 'note:doc-note-1',
        content_type: 'note',
        collection_id: null,
        position: 1,
        size: 256,
        modified: 1700000400,
        page_count: 0,
        current_page: 1,
        index_status: 'indexed',
        index_version: 1,
        current_index_version: 1,
        tree_ready: true,
        visual_index_status: 'pending',
        visual_index_version: 0,
        visual_index_error: '',
      },
    ],
    sheetsByDoc: {
      'doc-xlsx-1': {
        sheetOrder: ['Summary', 'Details'],
        sheets: {
          Summary: { totalRows: 1200, totalCols: 10, cells: initialSummaryCells, merges: [], columnWidths: [] },
          Details: { totalRows: 50, totalCols: 6, cells: initialDetailsCells, merges: [], columnWidths: [] },
        },
      },
    },
    docxParagraphsByDoc: {
      'doc-docx-1': [
        'Quarterly Review Summary for Lumenfolio Workspace.',
        'Revenue grew by 24 percent across enterprise knowledge teams.',
      ],
    },
    binaryBase64ByDoc: {
      'doc-pptx-1': bytesToBase64(pptxBytes),
    },
    notesByDoc: {
      'doc-note-1': {
        documentId: 'doc-note-1',
        title: 'Meeting Notes',
        bodyMd: '# Meeting Notes\n\n- Action item: review [[Budget.xlsx|Budget]]\n- Q4 target is 4200.',
        contentType: 'note',
        sourceUrl: '',
      },
    },
    backupsByDoc: {},
    sessions: [
      {
        id: 'session-e2e-1',
        title: 'Office E2E Session',
        focusDocumentId: '',
        focusDocumentTitle: '',
        referencedDocumentIds: [],
        turnCount: 0,
        createdAt: 1700000000,
        updatedAt: 1700000000,
      },
    ],
    turnsBySession: {},
    proposalStates: {},
  }
}

let cachedState = null

function loadMockState() {
  if (cachedState) return cachedState
  if (typeof window !== 'undefined' && isOfficeScenario()) {
    try {
      const raw = window.localStorage.getItem(STORAGE_KEY)
      if (raw) {
        cachedState = JSON.parse(raw)
        return cachedState
      }
    } catch {
      // Fall back to fresh initial state.
    }
    cachedState = createInitialOfficeState()
    saveMockState()
    return cachedState
  }
  cachedState = {
    nextAskScenario: 'default',
    watchedDocumentId: null,
    deliverablesDir: '/tmp/lumenfolio-e2e/Deliverables',
    docCounter: 1,
    roots: [],
    collections: [],
    docs: [],
    sheetsByDoc: {},
    docxParagraphsByDoc: {},
    binaryBase64ByDoc: {},
    notesByDoc: {},
    backupsByDoc: {},
    sessions: [],
    turnsBySession: {},
    proposalStates: {},
  }
  return cachedState
}

function saveMockState() {
  if (typeof window === 'undefined' || !cachedState || !isOfficeScenario()) return
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(cachedState))
  } catch {
    // Ignore storage quota errors in headless mode.
  }
}

function resetMockState() {
  cachedState = isOfficeScenario() ? createInitialOfficeState() : null
  if (typeof window !== 'undefined') {
    window.localStorage.removeItem(STORAGE_KEY)
  }
  if (cachedState) saveMockState()
}

function findDoc(state, docId) {
  return state.docs.find((d) => d.id === docId) || null
}

function applyXlsxPatchOpsToWorkbook(workbook, ops) {
  let appliedCount = 0
  for (const op of ops || []) {
    if (op.op === 'set_cell') {
      const sheet = workbook.sheets[op.sheet]
      if (!sheet) throw new Error(`Unknown sheet '${op.sheet}'`)
      const parsed = parseA1(op.cell)
      if (!parsed) throw new Error(`Invalid cell address '${op.cell}'`)
      const raw = String(op.value ?? '')
      if (!raw) {
        delete sheet.cells[parsed.address]
      } else {
        const isFormula = raw.startsWith('=')
        const prev = sheet.cells[parsed.address] || {}
        sheet.cells[parsed.address] = {
          row: parsed.row,
          col: parsed.col,
          address: parsed.address,
          rawValue: raw,
          formula: isFormula ? raw : null,
          displayValue: isFormula ? String(op.cachedValue ?? raw) : raw,
          dataType: isFormula ? 'formula' : (/^-?\d+(\.\d+)?$/.test(raw) ? 'number' : 'string'),
          bold: Boolean(prev.bold),
          italic: Boolean(prev.italic),
          align: prev.align || '',
          numFmt: prev.numFmt || '',
        }
      }
      sheet.totalRows = Math.max(sheet.totalRows, parsed.row)
      sheet.totalCols = Math.max(sheet.totalCols, parsed.col)
      appliedCount += 1
    } else if (op.op === 'add_sheet') {
      if (!op.name || workbook.sheets[op.name]) throw new Error(`Invalid sheet '${op.name}'`)
      workbook.sheetOrder.push(op.name)
      workbook.sheets[op.name] = { totalRows: 100, totalCols: 20, cells: {}, merges: [], columnWidths: [] }
      appliedCount += 1
    } else if (op.op === 'rename_sheet') {
      if (!workbook.sheets[op.from] || workbook.sheets[op.to]) {
        throw new Error(`Cannot rename '${op.from}' to '${op.to}'`)
      }
      workbook.sheets[op.to] = workbook.sheets[op.from]
      delete workbook.sheets[op.from]
      workbook.sheetOrder = workbook.sheetOrder.map((name) => (name === op.from ? op.to : name))
      appliedCount += 1
    } else if (op.op === 'insert_rows') {
      const sheet = workbook.sheets[op.sheet]
      if (!sheet) throw new Error(`Unknown sheet '${op.sheet}'`)
      const beforeRow = Number(op.beforeRow || 1)
      const count = Number(op.count || 1)
      const nextCells = {}
      for (const cell of Object.values(sheet.cells)) {
        const nextRow = cell.row >= beforeRow ? cell.row + count : cell.row
        const nextAddr = `${indexToColLetters(cell.col)}${nextRow}`
        nextCells[nextAddr] = { ...cell, row: nextRow, address: nextAddr }
      }
      sheet.cells = nextCells
      sheet.totalRows += count
      appliedCount += 1
    }
  }
  return appliedCount
}

function buildScenarioAskOutcome(scenarioName, input, state) {
  const turnId = input?.activityEventId || `agent-e2e-${Date.now()}`
  const docId = input?.documentId || 'doc-xlsx-1'
  if (scenarioName === 'pptx-citation') {
    const citation = {
      id: 'c-pptx-2',
      label: '[1]',
      page: 2,
      blockId: '',
      sectionTitle: 'Slide 2',
      quote: 'Slide 2 Q4 Revenue Target 4200',
      bboxList: [],
      documentId: 'doc-pptx-1',
      source: 'open_pages',
    }
    return {
      answer: 'Slide 2 sets the Q4 revenue target to 4200 [1].',
      citations: [citation],
      events: [
        { type: 'start', step: 'start', status: 'completed', title: 'Starting' },
        { type: 'answer_start', step: 'generate_answer', status: 'completed', title: 'Generating' },
      ],
      evidenceChain: [
        {
          citationId: citation.id,
          label: citation.label,
          page: 2,
          blockId: '',
          sectionTitle: 'Slide 2',
          source: 'open_pages',
          quote: citation.quote,
        },
      ],
      turnId,
    }
  }

  if (scenarioName === 'sheet-edit-proposal') {
    const doc = findDoc(state, docId)
    return {
      answer: 'I prepared a spreadsheet update proposal for Budget.xlsx.',
      citations: [],
      events: [
        {
          type: 'tool_result',
          step: 'propose_sheet_edit',
          status: 'completed',
          tool: {
            name: 'propose_sheet_edit',
            args: {
              documentId: 'doc-xlsx-1',
              documentTitle: doc?.title || 'Budget.xlsx',
              summary: 'Update West Q4 revenue to 3500',
              expectedModified: doc?.modified || 1700000100,
              ops: [{ op: 'set_cell', sheet: 'Summary', cell: 'B2', value: '3500' }],
              resolvedOps: [
                {
                  op: 'set_cell',
                  sheet: 'Summary',
                  cell: 'B2',
                  value: '3500',
                  beforeValue: String(state.sheetsByDoc['doc-xlsx-1']?.sheets?.Summary?.cells?.B2?.rawValue || '3140'),
                  afterValue: '3500',
                },
              ],
            },
          },
          result: { count: 1 },
        },
      ],
      evidenceChain: [],
      turnId,
    }
  }

  if (scenarioName === 'docx-edit-proposal') {
    const doc = findDoc(state, 'doc-docx-1')
    return {
      answer: 'I prepared a Word paragraph edit proposal for Report.docx.',
      citations: [],
      events: [
        {
          type: 'tool_result',
          step: 'propose_docx_edit',
          status: 'completed',
          tool: {
            name: 'propose_docx_edit',
            args: {
              documentId: 'doc-docx-1',
              documentTitle: doc?.title || 'Report.docx',
              summary: 'Update enterprise revenue growth to 28 percent',
              expectedModified: doc?.modified || 1700000300,
              patches: [
                {
                  paragraphIndex: 2,
                  role: 'paragraph',
                  oldText: 'Revenue grew by 24 percent across enterprise knowledge teams.',
                  newText: 'Revenue grew by 28 percent across enterprise knowledge teams.',
                  beforeText: 'Revenue grew by 24 percent across enterprise knowledge teams.',
                  afterText: 'Revenue grew by 28 percent across enterprise knowledge teams.',
                },
              ],
            },
          },
          result: { count: 1 },
        },
      ],
      evidenceChain: [],
      turnId,
    }
  }

  if (scenarioName === 'deliverable-xlsx') {
    return {
      answer: 'Here is a proposed Excel deliverable summarizing Q4 targets.',
      citations: [],
      events: [
        {
          type: 'tool_result',
          step: 'propose_office_deliverable',
          status: 'completed',
          tool: {
            name: 'propose_office_deliverable',
            args: {
              documentId: '',
              documentTitle: '',
              summary: 'Q4 Regional Revenue Deliverable',
              format: 'xlsx',
              suggestedTitle: 'Q4 Regional Summary',
              targetCollectionId: 'col-q4',
              deliverableSpec: {
                sheets: [
                  {
                    name: 'Summary',
                    columns: ['Region', 'Revenue', 'Target'],
                    rows: [
                      ['West', 3140, 4000],
                      ['East', 2860, 3000],
                    ],
                  },
                ],
                sources: ['Budget.xlsx'],
              },
            },
          },
          result: { count: 1 },
        },
      ],
      evidenceChain: [],
      turnId,
    }
  }

  if (scenarioName === 'deliverable-pptx') {
    return {
      answer: 'Here is a proposed PowerPoint deck.',
      citations: [],
      events: [
        {
          type: 'tool_result',
          step: 'propose_office_deliverable',
          status: 'completed',
          tool: {
            name: 'propose_office_deliverable',
            args: {
              documentId: '',
              documentTitle: '',
              summary: 'Q4 Executive Briefing Deck',
              format: 'pptx',
              suggestedTitle: 'Q4 Executive Brief',
              targetCollectionId: 'col-q4',
              deliverableSpec: {
                theme: 'ocean',
                title: 'Q4 Executive Brief',
                subtitle: 'Regional performance summary',
                slides: [
                  { layout: 'title', title: 'Q4 Executive Brief', subtitle: 'Regional performance' },
                  { layout: 'bullets', title: 'Key Highlights', bullets: ['West revenue: 3140', 'East revenue: 2860'], speakerNotes: 'Prepared from Budget.xlsx' },
                ],
              },
            },
          },
          result: { count: 1 },
        },
      ],
      evidenceChain: [],
      turnId,
    }
  }

  return {
    answer: 'Checked the local knowledge base.',
    citations: [],
    events: [{ type: 'start', step: 'start', status: 'completed', title: 'Starting' }],
    evidenceChain: [],
    turnId,
  }
}

if (typeof window !== 'undefined') {
  window.__TAURI_INTERNALS__ = {
    invoke,
    transformCallback,
    unregisterCallback(id) {
      callbackRegistry.delete(id)
    },
    convertFileSrc,
    metadata: {
      currentWindow: { label: 'main' },
      currentWebview: { label: 'main' },
    },
  }
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener(eventName, eventId) {
      const entries = eventListeners.get(String(eventName || ''))
      if (entries) entries.delete(eventId)
    },
  }
  window.__E2E_TAURI_MOCK__ = {
    emit(eventName, payload) {
      dispatchMockEvent(eventName, payload)
    },
    getCalls(command) {
      return command ? recordedCalls.filter((c) => c.command === command) : [...recordedCalls]
    },
    clearCalls() {
      recordedCalls.length = 0
    },
    reset() {
      resetMockState()
      recordedCalls.length = 0
    },
    setNextAskScenario(name) {
      const state = loadMockState()
      state.nextAskScenario = name || 'default'
      saveMockState()
    },
    getState() {
      return loadMockState()
    },
  }
}

export async function invoke(command, args = {}) {
  window.__pdfAnnotationInvokes ||= []
  recordedCalls.push({ command, args })
  const state = loadMockState()

  if (command === 'plugin:event|listen') {
    const eventId = nextCallbackId()
    const eventName = String(args?.event || '')
    if (!eventListeners.has(eventName)) eventListeners.set(eventName, new Map())
    eventListeners.get(eventName).set(eventId, args?.handler)
    return eventId
  }
  if (command === 'plugin:event|unlisten') {
    const entries = eventListeners.get(String(args?.event || ''))
    if (entries) entries.delete(args?.eventId)
    return null
  }
  if (command === 'plugin:event|emit' || command === 'plugin:event|emit_to') {
    dispatchMockEvent(String(args?.event || ''), args?.payload)
    return null
  }
  if (command.startsWith('plugin:window|')) {
    return null
  }

  // Existing PDF / harness commands
  if (command === 'read_pdf_bytes') {
    window.__pdfAnnotationInvokes.push({ command, docId: args.docId })
    return base64ToBytes(PDF_BASE64)
  }
  if (command === 'read_pdf_artifact_bytes') return base64ToBytes(PDF_BASE64)
  if (command === 'save_pdf_document' || command === 'save_pdf_document_as') {
    const input = args.input || {}
    window.__pdfAnnotationInvokes.push({
      command,
      documentId: input.documentId,
      byteLength: input.bytes?.length || 0,
    })
    const delay = Number(window.__pdfAnnotationSaveDelay || 0)
    if (delay > 0) await new Promise((resolve) => window.setTimeout(resolve, delay))
    return { path: `${input.documentId || 'document'}.annotated.pdf`, size: input.bytes?.length || 0 }
  }
  if (command === 'request_pdf_translation_pages') return { jobId: 'e2e', requestedPages: [] }
  if (command === 'update_document_reading_state') return null
  if (command === 'get_turn_recommendations') return { related: [], claims: [], confident: false }

  if (command === 'read_document_bytes') {
    const docId = args?.docId || args?.documentId
    if (state.binaryBase64ByDoc[docId]) {
      return base64ToBytes(state.binaryBase64ByDoc[docId])
    }
    if (state.docxParagraphsByDoc[docId]) {
      return buildMockDocxBytes(state.docxParagraphsByDoc[docId])
    }
    return base64ToBytes(PDF_BASE64)
  }

  // Startup / library commands
  if (command === 'load_last_workspace') {
    return {
      roots: state.roots.map((root) => ({
        root,
        documents: state.docs.filter((doc) => doc.workspace_root_id === root.id),
      })),
    }
  }
  if (command === 'load_collections') return [...state.collections]
  if (command === 'list_chat_sessions') return [...state.sessions]
  if (command === 'create_chat_session') {
    const created = {
      id: `session-e2e-${Date.now()}`,
      title: 'New chat',
      focusDocumentId: args?.input?.focusDocumentId || '',
      focusDocumentTitle: '',
      referencedDocumentIds: [],
      turnCount: 0,
      createdAt: Math.floor(Date.now() / 1000),
      updatedAt: Math.floor(Date.now() / 1000),
    }
    state.sessions.unshift(created)
    saveMockState()
    return created
  }
  if (command === 'update_chat_session_focus') {
    const input = args?.input || {}
    const session = state.sessions.find((s) => s.id === input.sessionId)
    if (session) {
      session.focusDocumentId = input.focusDocumentId || ''
      const doc = findDoc(state, session.focusDocumentId)
      session.focusDocumentTitle = doc ? (doc.short_title || doc.title) : ''
      saveMockState()
    }
    return null
  }
  if (command === 'rename_chat_session' || command === 'delete_chat_session') {
    return null
  }
  if (command === 'load_chat_turns') {
    const sessionId = args?.input?.sessionId || ''
    return [...(state.turnsBySession[sessionId] || [])]
  }
  if (command === 'clear_chat_turns') return null
  if (command === 'generate_session_title') return 'Office E2E'

  if (command === 'list_model_providers') {
    return isOfficeScenario()
      ? [{
          id: 'prov-e2e',
          name: 'E2E Mock Provider',
          providerType: 'openai-compatible',
          baseUrl: 'https://mock.local/v1',
          hasApiKey: true,
          enabled: true,
          isDefault: true,
          defaultModelKey: 'gpt-4o-mini',
          models: [{
            key: 'gpt-4o-mini',
            modelId: 'gpt-4o-mini',
            nickname: 'Mock GPT-4o Mini',
            capabilities: ['tool_use'],
            enabled: true,
            isDefaultChatModel: true,
          }],
        }]
      : []
  }
  if (command === 'get_local_agent_status') return []
  if (command === 'probe_pdf_translation_runtime') return { ok: true, error: '' }
  if (command === 'check_for_update') return { hasUpdate: false }
  if (command === 'load_translation_settings') return { provider: 'google-web', enableFallback: true }
  if (command === 'load_web_search_settings') return { exaHasApiKey: false }
  if (command === 'load_proxy_settings') return { proxyUrl: '' }
  if (command === 'load_vault_settings') return { dir: '' }
  if (command === 'load_backup_settings') return { dir: '', keep: 10, intervalHours: 0, entries: [] }
  if (command === 'load_notes') return []
  if (command === 'get_document_knowledge') return null
  if (command === 'get_related_documents') return { related: [], links: [] }
  if (command === 'enqueue_document_knowledge' || command === 'enqueue_document_visual_index') return null

  if (command === 'enqueue_document_reindex') {
    const doc = findDoc(state, args?.documentId)
    if (doc) {
      doc.index_status = 'indexed'
      doc.index_version = doc.current_index_version
      saveMockState()
      setTimeout(() => {
        dispatchMockEvent('lumenfolio://document-index', {
          documentId: doc.id,
          status: 'indexed',
          progressPercent: 100,
          stage: 'complete',
          stageLabel: 'Complete',
          pageCount: doc.page_count,
          indexVersion: doc.current_index_version,
          treeReady: true,
          visualIndexStatus: 'pending',
          visualIndexVersion: 0,
          visualIndexError: '',
          error: '',
          fileSize: doc.size,
          modified: doc.modified,
        })
      }, 20)
    }
    return { status: 'queued', progressPercent: 5, stage: 'queued', stageLabel: 'Queued' }
  }
  if (command === 'mark_document_stale') return null

  if (command === 'load_note_source') {
    const note = state.notesByDoc[args?.documentId]
    if (!note) throw new Error('Note not found')
    return { ...note }
  }
  if (command === 'load_note_links') return { outbound: [], backlinks: [] }
  if (command === 'update_note_source') {
    const input = args?.input || {}
    if (state.notesByDoc[input.documentId]) {
      state.notesByDoc[input.documentId] = {
        ...state.notesByDoc[input.documentId],
        title: input.title ?? state.notesByDoc[input.documentId].title,
        bodyMd: input.bodyMd ?? state.notesByDoc[input.documentId].bodyMd,
      }
      saveMockState()
    }
    return null
  }

  if (command === 'ask_document_stream') {
    const input = args?.input || {}
    if (isOfficeScenario() && input.activityEventId) {
      const outcome = buildScenarioAskOutcome(state.nextAskScenario, input, state)
      const sessionId = input.sessionId || 'session-e2e-1'
      const turns = state.turnsBySession[sessionId] || []
      const now = Math.floor(Date.now() / 1000)
      turns.push(
        {
          id: `${outcome.turnId}:user`,
          turnId: outcome.turnId,
          role: 'user',
          content: input.question || '',
          citations: [],
          claims: [],
          retrievalTrace: null,
          referencedDocumentIds: input.referenceDocumentIds || [],
          createdAt: now,
        },
        {
          id: `${outcome.turnId}:assistant`,
          turnId: outcome.turnId,
          role: 'assistant',
          content: outcome.answer,
          provider: 'E2E Mock',
          citations: outcome.citations,
          claims: [],
          retrievalTrace: {
            events: outcome.events,
            evidenceChain: outcome.evidenceChain,
            finalizeGate: { status: 'answerable', attempt: 0, maxAttempts: 20 },
          },
          referencedDocumentIds: input.referenceDocumentIds || [],
          createdAt: now,
        },
      )
      state.turnsBySession[sessionId] = turns
      saveMockState()

      setTimeout(() => {
        for (const ev of outcome.events) {
          dispatchMockEvent('lumenfolio://agent-activity', { eventId: input.activityEventId, event: ev })
        }
        dispatchMockEvent('lumenfolio://ask-document-done', {
          eventId: input.activityEventId,
          result: {
            answer: outcome.answer,
            provider: 'E2E Mock',
            claims: [],
            citations: outcome.citations,
            retrievalTrace: {
              events: outcome.events,
              evidenceChain: outcome.evidenceChain,
              finalizeGate: { status: 'answerable', attempt: 0, maxAttempts: 20 },
            },
          },
        })
      }, 20)
    }
    return null
  }
  if (command === 'stop_ask_document') return null

  if (command === 'delete_document') {
    const docId = args?.documentId
    state.docs = state.docs.filter((doc) => doc.id !== docId)
    saveMockState()
    return null
  }

  // New M1-M4 Office commands
  if (command === 'open_document_in_default_app') return null
  if (command === 'reveal_document_in_file_manager' || command === 'open_path_in_file_manager' || command === 'open_external_url') return null

  if (command === 'set_watched_document') {
    state.watchedDocumentId = args?.documentId || null
    saveMockState()
    return null
  }
  if (command === 'unwatch_open_document') {
    if (state.watchedDocumentId === args?.documentId) state.watchedDocumentId = null
    saveMockState()
    return null
  }

  if (command === 'read_xlsx_sheet_window') {
    const doc = findDoc(state, args?.documentId)
    const workbook = state.sheetsByDoc[args?.documentId]
    if (!doc || !workbook) throw new Error(`Spreadsheet '${args?.documentId}' not found`)
    const sheetName = args?.sheetName && workbook.sheets[args.sheetName]
      ? args.sheetName
      : workbook.sheetOrder[0]
    const sheet = workbook.sheets[sheetName]
    const rowStart = Math.max(1, Number(args?.rowStart || 1))
    const rowCount = Math.max(1, Number(args?.rowCount || 200))
    const colStart = Math.max(1, Number(args?.colStart || 1))
    const colCount = Math.max(1, Number(args?.colCount || 60))
    const rowEnd = rowStart + rowCount - 1
    const colEnd = colStart + colCount - 1
    const cells = Object.values(sheet.cells)
      .filter((c) => c.row >= rowStart && c.row <= rowEnd && c.col >= colStart && c.col <= colEnd)
      .sort((a, b) => (a.row - b.row) || (a.col - b.col))
    return {
      documentId: doc.id,
      sheetNames: [...workbook.sheetOrder],
      activeSheet: sheetName,
      totalRows: sheet.totalRows,
      totalCols: sheet.totalCols,
      rowStart,
      rowCount,
      colStart,
      colCount,
      cells,
      merges: sheet.merges || [],
      columnWidths: sheet.columnWidths || [],
      modified: doc.modified,
      fileSize: doc.size,
    }
  }

  if (command === 'preview_xlsx_patches') {
    const doc = findDoc(state, args?.documentId)
    const workbook = state.sheetsByDoc[args?.documentId]
    if (!doc || !workbook) throw new Error('Spreadsheet not found')
    const resolvedOps = (args?.ops || []).map((op) => {
      if (op.op === 'set_cell') {
        const parsed = parseA1(op.cell)
        const beforeValue = workbook.sheets[op.sheet]?.cells?.[parsed?.address]?.rawValue || ''
        return { ...op, beforeValue, afterValue: String(op.value ?? '') }
      }
      return { ...op }
    })
    return { expectedModified: doc.modified, resolvedOps }
  }

  if (command === 'apply_xlsx_patches') {
    const doc = findDoc(state, args?.documentId)
    const workbook = state.sheetsByDoc[args?.documentId]
    if (!doc || !workbook) throw new Error('Spreadsheet not found')
    if (args?.expectedModified != null && Number(args.expectedModified) !== Number(doc.modified)) {
      throw new Error('File modified externally before applying patches')
    }
    const backupId = `bk-${Date.now()}`
    const backups = state.backupsByDoc[doc.id] || []
    backups.unshift({
      backupId,
      documentId: doc.id,
      createdAt: Math.floor(Date.now() / 1000),
      size: doc.size,
      snapshot: JSON.parse(JSON.stringify(workbook)),
    })
    state.backupsByDoc[doc.id] = backups.slice(0, 5)

    const appliedCount = applyXlsxPatchOpsToWorkbook(workbook, args?.ops || [])
    doc.modified += 1
    doc.size += 32
    saveMockState()
    return {
      documentId: doc.id,
      modified: doc.modified,
      fileSize: doc.size,
      backupId,
      backupCount: state.backupsByDoc[doc.id].length,
      appliedCount,
    }
  }

  if (command === 'apply_docx_patches') {
    const doc = findDoc(state, args?.documentId)
    const paragraphs = state.docxParagraphsByDoc[args?.documentId]
    if (!doc || !paragraphs) throw new Error('Word document not found')
    const backupId = `bk-${Date.now()}`
    const backups = state.backupsByDoc[doc.id] || []
    backups.unshift({
      backupId,
      documentId: doc.id,
      createdAt: Math.floor(Date.now() / 1000),
      size: doc.size,
      paragraphs: [...paragraphs],
    })
    state.backupsByDoc[doc.id] = backups.slice(0, 5)
    let appliedCount = 0
    for (const patch of args?.patches || []) {
      const idx = paragraphs.findIndex((p) => p.includes(patch.oldText))
      if (idx === -1) throw new Error(`Target text not found: ${patch.oldText}`)
      paragraphs[idx] = paragraphs[idx].replace(patch.oldText, patch.newText)
      appliedCount += 1
    }
    doc.modified += 1
    doc.size += 24
    saveMockState()
    return {
      documentId: doc.id,
      modified: doc.modified,
      fileSize: doc.size,
      backupId,
      backupCount: state.backupsByDoc[doc.id].length,
      appliedCount,
    }
  }

  if (command === 'list_office_backups') {
    return (state.backupsByDoc[args?.documentId] || []).map(({ backupId, documentId, createdAt, size }) => ({
      backupId,
      documentId,
      createdAt,
      size,
    }))
  }

  if (command === 'restore_office_backup') {
    const doc = findDoc(state, args?.documentId)
    const backups = state.backupsByDoc[args?.documentId] || []
    if (!doc || !backups.length) throw new Error('No backups available')
    const entry = args?.backupId
      ? backups.find((b) => b.backupId === args.backupId)
      : backups[0]
    if (!entry) throw new Error('Backup not found')
    if (entry.snapshot) {
      state.sheetsByDoc[doc.id] = JSON.parse(JSON.stringify(entry.snapshot))
    }
    if (entry.paragraphs) {
      state.docxParagraphsByDoc[doc.id] = [...entry.paragraphs]
    }
    doc.modified += 1
    saveMockState()
    return {
      documentId: doc.id,
      backupId: entry.backupId,
      modified: doc.modified,
      fileSize: doc.size,
    }
  }

  if (command === 'get_deliverables_dir') return state.deliverablesDir
  if (command === 'set_deliverables_dir') {
    state.deliverablesDir = String(args?.dir || '').trim() || '/tmp/lumenfolio-e2e/Deliverables'
    saveMockState()
    return state.deliverablesDir
  }
  if (command === 'choose_deliverables_dir') return '/tmp/lumenfolio-e2e/CustomDeliverables'
  if (command === 'pick_deliverables_save_path') {
    return `${state.deliverablesDir}/${args?.suggestedName || 'Deliverable'}.${args?.format || 'xlsx'}`
  }

  if (command === 'create_xlsx_deliverable') {
    state.docCounter += 1
    const id = `doc-gen-xlsx-${state.docCounter}`
    const title = `${args?.title || 'Deliverable'}.xlsx`
    const sheets = {}
    const sheetOrder = []
    for (const s of args?.spec?.sheets || [{ name: 'Sheet1', columns: ['A'], rows: [['OK']] }]) {
      const sName = s.name || 'Sheet1'
      sheetOrder.push(sName)
      const cells = {}
      const cols = s.columns || []
      cols.forEach((colName, cIdx) => {
        const col = cIdx + 1
        const addr = `${indexToColLetters(col)}1`
        cells[addr] = { row: 1, col, address: addr, rawValue: String(colName), formula: null, displayValue: String(colName), dataType: 'string', bold: true, italic: false, align: '', numFmt: '' }
      })
      ;(s.rows || []).forEach((rowVals, rIdx) => {
        const row = rIdx + 2
        rowVals.forEach((val, cIdx) => {
          const col = cIdx + 1
          const addr = `${indexToColLetters(col)}${row}`
          const raw = val == null ? '' : String(val)
          cells[addr] = { row, col, address: addr, rawValue: raw, formula: raw.startsWith('=') ? raw : null, displayValue: raw, dataType: typeof val === 'number' ? 'number' : 'string', bold: false, italic: false, align: '', numFmt: '' }
        })
      })
      sheets[sName] = { totalRows: Math.max(100, (s.rows?.length || 0) + 10), totalCols: Math.max(10, cols.length), cells, merges: [], columnWidths: [] }
    }
    state.sheetsByDoc[id] = { sheetOrder, sheets }
    const doc = {
      id,
      workspace_root_id: 'root-knowledge-base',
      title,
      short_title: title,
      path: args?.targetPath || `${state.deliverablesDir}/${title}`,
      content_type: 'xlsx',
      collection_id: args?.collectionId ?? null,
      position: state.docs.length,
      size: 2048,
      modified: Math.floor(Date.now() / 1000),
      page_count: 0,
      current_page: 1,
      index_status: 'indexed',
      index_version: 1,
      current_index_version: 1,
      tree_ready: true,
      visual_index_status: 'pending',
      visual_index_version: 0,
      visual_index_error: '',
    }
    state.docs.push(doc)
    saveMockState()
    return doc
  }

  if (command === 'create_docx_deliverable') {
    state.docCounter += 1
    const id = `doc-gen-docx-${state.docCounter}`
    const title = `${args?.title || 'Deliverable'}.docx`
    state.docxParagraphsByDoc[id] = [args?.spec?.title || title, 'Generated deliverable content.']
    const doc = {
      id,
      workspace_root_id: 'root-knowledge-base',
      title,
      short_title: title,
      path: args?.targetPath || `${state.deliverablesDir}/${title}`,
      content_type: 'docx',
      collection_id: args?.collectionId ?? null,
      position: state.docs.length,
      size: 2048,
      modified: Math.floor(Date.now() / 1000),
      page_count: 0,
      current_page: 1,
      index_status: 'indexed',
      index_version: 1,
      current_index_version: 1,
      tree_ready: true,
      visual_index_status: 'pending',
      visual_index_version: 0,
      visual_index_error: '',
    }
    state.docs.push(doc)
    saveMockState()
    return doc
  }

  if (command === 'save_generated_office_file') {
    state.docCounter += 1
    const format = String(args?.format || 'pptx').toLowerCase()
    const id = `doc-gen-${format}-${state.docCounter}`
    const title = `${args?.title || 'Deliverable'}.${format}`
    const bytes = args?.bytes instanceof Uint8Array ? args.bytes : new Uint8Array(args?.bytes || [])
    state.binaryBase64ByDoc[id] = bytesToBase64(bytes)
    const doc = {
      id,
      workspace_root_id: 'root-knowledge-base',
      title,
      short_title: title,
      path: args?.targetPath || `${state.deliverablesDir}/${title}`,
      content_type: format,
      collection_id: args?.collectionId ?? null,
      position: state.docs.length,
      size: bytes.length || 2048,
      modified: Math.floor(Date.now() / 1000),
      page_count: format === 'pptx' ? 2 : 0,
      current_page: 1,
      index_status: 'indexed',
      index_version: 1,
      current_index_version: 1,
      tree_ready: true,
      visual_index_status: 'pending',
      visual_index_version: 0,
      visual_index_error: '',
    }
    state.docs.push(doc)
    saveMockState()
    return doc
  }

  if (command === 'export_note_to_docx') {
    const cleanTitle = String(args?.title || 'Note').replace(/[\\/:*?"<>|]+/g, '-')
    return args?.targetPath || `/tmp/lumenfolio-e2e/${cleanTitle}.docx`
  }

  if (command === 'load_office_proposal_states') {
    const turnIds = new Set(args?.turnIds || [])
    return Object.values(state.proposalStates).filter((rec) => turnIds.has(rec.turnId))
  }

  if (command === 'upsert_office_proposal_state') {
    const input = args?.input || {}
    const key = `${input.turnId}:${input.eventIndex}`
    const rec = {
      turnId: input.turnId,
      eventIndex: input.eventIndex,
      documentId: input.documentId ?? null,
      status: input.status,
      backupId: input.backupId ?? null,
      generatedDocId: input.generatedDocId ?? null,
      updatedAt: Math.floor(Date.now() / 1000),
    }
    state.proposalStates[key] = rec
    saveMockState()
    return rec
  }

  throw new Error(`Unhandled e2e Tauri invoke: ${command}`)
}

let pptxGenPromise = null

export async function loadPptxGen() {
  if (!pptxGenPromise) {
    pptxGenPromise = import('pptxgenjs').then((mod) => mod?.default?.default || mod?.default || mod)
  }
  return pptxGenPromise
}

export const PPTX_THEMES = {
  slate: {
    name: 'slate',
    bg: '181C24',
    cardBg: '222834',
    accent: '6AA9FF',
    titleColor: 'F3F4F6',
    textColor: 'D1D5DB',
    mutedColor: '9CA3AF',
    tableHeaderBg: '2B3344',
    tableHeaderColor: 'F3F4F6',
    tableRowBg: '1E232E',
    tableRowAltBg: '252B38',
    borderColor: '374151',
  },
  ocean: {
    name: 'ocean',
    bg: 'F8FAFC',
    cardBg: 'EFF6FF',
    accent: '1D4ED8',
    titleColor: '0F172A',
    textColor: '334155',
    mutedColor: '64748B',
    tableHeaderBg: '1E3A8A',
    tableHeaderColor: 'FFFFFF',
    tableRowBg: 'FFFFFF',
    tableRowAltBg: 'F1F5F9',
    borderColor: 'CBD5E1',
  },
  warm: {
    name: 'warm',
    bg: 'FDFBF7',
    cardBg: 'F5EFE6',
    accent: 'B45309',
    titleColor: '292524',
    textColor: '44403C',
    mutedColor: '78716C',
    tableHeaderBg: '78350F',
    tableHeaderColor: 'FFFFFF',
    tableRowBg: 'FFFFFF',
    tableRowAltBg: 'F7F3EC',
    borderColor: 'D6D3D1',
  },
}

const THEME_ALIASES = {
  slate: 'slate',
  midnight: 'slate',
  dark: 'slate',
  ocean: 'ocean',
  academic: 'ocean',
  light: 'ocean',
  warm: 'warm',
  executive: 'warm',
}

export function resolvePptxTheme(themeName) {
  const key = THEME_ALIASES[String(themeName || '').trim().toLowerCase()] || 'ocean'
  return PPTX_THEMES[key]
}

function normalizeBullets(items) {
  if (!Array.isArray(items)) return []
  return items
    .map((item) => {
      if (item == null) return null
      if (typeof item === 'object') {
        const text = String(item.text ?? item.label ?? '').trim()
        if (!text) return null
        return {
          text,
          level: Math.max(0, Math.min(2, Number(item.level) || 0)),
        }
      }
      const text = String(item).trim()
      return text ? { text, level: 0 } : null
    })
    .filter(Boolean)
}

function estimateBulletLines(text, charsPerLine = 68) {
  const len = String(text || '').length
  return Math.max(1, Math.ceil(len / charsPerLine))
}

function paginateBullets(items, { maxItems = 7, maxLines = 11, charsPerLine = 68 } = {}) {
  const normalized = normalizeBullets(items)
  if (!normalized.length) return [[]]
  const pages = []
  let current = []
  let linesUsed = 0
  for (const bullet of normalized) {
    const cost = estimateBulletLines(bullet.text, charsPerLine)
    if (current.length > 0 && (current.length >= maxItems || linesUsed + cost > maxLines)) {
      pages.push(current)
      current = []
      linesUsed = 0
    }
    current.push(bullet)
    linesUsed += cost
  }
  if (current.length) pages.push(current)
  return pages
}

function paginateTableRows(columns, rows, maxRowsPerSlide = 9) {
  const safeRows = Array.isArray(rows) ? rows : []
  if (safeRows.length === 0) return [[]]
  const pages = []
  for (let i = 0; i < safeRows.length; i += maxRowsPerSlide) {
    pages.push(safeRows.slice(i, i + maxRowsPerSlide))
  }
  return pages
}

function extractColumn(colValue, fallbackHeading, fallbackBullets) {
  if (Array.isArray(colValue)) {
    return {
      heading: String(fallbackHeading || '').trim(),
      bullets: normalizeBullets(colValue),
    }
  }
  if (colValue && typeof colValue === 'object') {
    return {
      heading: String(colValue.heading ?? colValue.title ?? fallbackHeading ?? '').trim(),
      bullets: normalizeBullets(colValue.bullets ?? colValue.items ?? fallbackBullets),
    }
  }
  return {
    heading: String(fallbackHeading || '').trim(),
    bullets: normalizeBullets(fallbackBullets),
  }
}

function formatSlideTitle(baseTitle, pageIndex, totalPages) {
  const clean = String(baseTitle || '').trim()
  if (totalPages <= 1) return clean
  return clean ? `${clean} (${pageIndex + 1}/${totalPages})` : `(${pageIndex + 1}/${totalPages})`
}

function applySlideChrome(slide, theme, footerText) {
  slide.background = { color: theme.bg }
  if (footerText) {
    slide.addText(String(footerText), {
      x: 0.6,
      y: 5.2,
      w: 8.8,
      h: 0.28,
      fontSize: 9,
      color: theme.mutedColor,
      valign: 'middle',
    })
  }
}

function addSlideHeader(slide, titleText, theme) {
  if (titleText) {
    slide.addText(titleText, {
      x: 0.6,
      y: 0.35,
      w: 8.8,
      h: 0.55,
      fontSize: 22,
      bold: true,
      color: theme.titleColor,
      valign: 'middle',
    })
  }
  slide.addShape('rect', {
    x: 0.6,
    y: 0.96,
    w: 1.4,
    h: 0.04,
    fill: { color: theme.accent },
    line: { color: theme.accent, width: 0 },
  })
}

function addBulletsBox(slide, bullets, box, theme, fontSize = 15) {
  if (!bullets.length) return
  const runs = bullets.map((item) => ({
    text: item.text,
    options: {
      bullet: { indent: 14 },
      indentLevel: item.level || 0,
      breakLine: true,
      paraSpaceAfter: 8,
    },
  }))
  slide.addText(runs, {
    ...box,
    fontSize,
    color: theme.textColor,
    valign: 'top',
  })
}

/**
 * Expand a PptxDeliverableSpec (with auto-pagination on overflowing bullets,
 * two-column lists, and tables) into concrete slide descriptors. Exposed for
 * unit testing without coupling to binary XML output.
 */
export function expandPptxSlides(spec) {
  if (!spec || typeof spec !== 'object') {
    throw new Error('PptxDeliverableSpec must be an object')
  }
  const rawSlides = Array.isArray(spec.slides) ? spec.slides : []
  const slides = rawSlides.length
    ? rawSlides
    : [{
      layout: 'title',
      title: spec.title || 'Presentation',
      subtitle: spec.subtitle || '',
    }]

  const expanded = []
  for (const slideSpec of slides) {
    const layout = String(slideSpec?.layout || 'bullets').toLowerCase()
    const baseTitle = String(slideSpec?.title || spec.title || '').trim()
    const footer = String(
      slideSpec?.sourceFooter
      || (Array.isArray(slideSpec?.sources) ? slideSpec.sources.join(' · ') : '')
      || '',
    ).trim()
    const notes = String(slideSpec?.speakerNotes || '').trim()

    if (layout === 'title') {
      expanded.push({
        layout: 'title',
        title: baseTitle || String(spec.title || ''),
        subtitle: String(slideSpec?.subtitle || spec.subtitle || '').trim(),
        speakerNotes: notes,
        sourceFooter: footer,
      })
      continue
    }

    if (layout === 'quote') {
      expanded.push({
        layout: 'quote',
        title: String(slideSpec?.title || '').trim(),
        quote: String(slideSpec?.quote || slideSpec?.text || '').trim(),
        attribution: String(slideSpec?.attribution || slideSpec?.author || '').trim(),
        speakerNotes: notes,
        sourceFooter: footer,
      })
      continue
    }

    if (layout === 'table') {
      const tableObj = slideSpec?.table && typeof slideSpec.table === 'object' ? slideSpec.table : slideSpec
      const columns = Array.isArray(tableObj?.columns) ? tableObj.columns.map((c) => String(c ?? '')) : []
      const rows = Array.isArray(tableObj?.rows) ? tableObj.rows : []
      const chunks = paginateTableRows(columns, rows, 9)
      chunks.forEach((rowChunk, pageIdx) => {
        expanded.push({
          layout: 'table',
          title: formatSlideTitle(baseTitle, pageIdx, chunks.length),
          columns,
          rows: rowChunk,
          speakerNotes: pageIdx === 0 ? notes : '',
          sourceFooter: footer,
        })
      })
      continue
    }

    if (layout === 'two-column') {
      const left = extractColumn(slideSpec?.leftColumn, slideSpec?.leftTitle, slideSpec?.leftBullets)
      const right = extractColumn(slideSpec?.rightColumn, slideSpec?.rightTitle, slideSpec?.rightBullets)
      const leftPages = paginateBullets(left.bullets, { maxItems: 6, maxLines: 9, charsPerLine: 34 })
      const rightPages = paginateBullets(right.bullets, { maxItems: 6, maxLines: 9, charsPerLine: 34 })
      const pageCount = Math.max(leftPages.length, rightPages.length)
      for (let pageIdx = 0; pageIdx < pageCount; pageIdx += 1) {
        expanded.push({
          layout: 'two-column',
          title: formatSlideTitle(baseTitle, pageIdx, pageCount),
          leftHeading: left.heading,
          leftBullets: leftPages[pageIdx] || [],
          rightHeading: right.heading,
          rightBullets: rightPages[pageIdx] || [],
          speakerNotes: pageIdx === 0 ? notes : '',
          sourceFooter: footer,
        })
      }
      continue
    }

    // Default: 'bullets'
    const bulletPages = paginateBullets(slideSpec?.bullets || [], { maxItems: 7, maxLines: 11, charsPerLine: 68 })
    bulletPages.forEach((bulletChunk, pageIdx) => {
      expanded.push({
        layout: 'bullets',
        title: formatSlideTitle(baseTitle, pageIdx, bulletPages.length),
        bullets: bulletChunk,
        speakerNotes: pageIdx === 0 ? notes : '',
        sourceFooter: footer,
      })
    })
  }
  return expanded
}

/**
 * Lazily import `pptxgenjs`, build a 16:9 presentation from a
 * `PptxDeliverableSpec`, and return raw `.pptx` ZIP bytes (`Uint8Array`).
 */
export async function buildPptxDeliverable(spec) {
  const PptxGenJS = await loadPptxGen()
  const theme = resolvePptxTheme(spec?.theme)
  const slides = expandPptxSlides(spec)

  const pptx = new PptxGenJS()
  pptx.layout = 'LAYOUT_16x9'
  if (spec?.title) pptx.title = String(spec.title)
  if (spec?.subtitle) pptx.subject = String(spec.subtitle)
  if (spec?.author) pptx.author = String(spec.author)

  for (const item of slides) {
    const slide = pptx.addSlide()
    applySlideChrome(slide, theme, item.sourceFooter)

    if (item.layout === 'title') {
      slide.addShape('rect', {
        x: 0.8,
        y: 1.65,
        w: 0.12,
        h: 2.1,
        fill: { color: theme.accent },
        line: { color: theme.accent, width: 0 },
      })
      slide.addText(item.title || '', {
        x: 1.15,
        y: 1.65,
        w: 8.1,
        h: 1.3,
        fontSize: 34,
        bold: true,
        color: theme.titleColor,
        valign: 'middle',
      })
      if (item.subtitle) {
        slide.addText(item.subtitle, {
          x: 1.15,
          y: 3.0,
          w: 8.1,
          h: 0.85,
          fontSize: 16,
          color: theme.mutedColor,
          valign: 'top',
        })
      }
    } else if (item.layout === 'quote') {
      if (item.title) addSlideHeader(slide, item.title, theme)
      slide.addShape('roundRect', {
        x: 0.8,
        y: item.title ? 1.35 : 1.0,
        w: 8.4,
        h: 3.25,
        fill: { color: theme.cardBg },
        line: { color: theme.borderColor, width: 1 },
        rectRadius: 0.12,
      })
      slide.addShape('rect', {
        x: 0.8,
        y: item.title ? 1.35 : 1.0,
        w: 0.1,
        h: 3.25,
        fill: { color: theme.accent },
        line: { color: theme.accent, width: 0 },
      })
      slide.addText(item.quote || '', {
        x: 1.15,
        y: item.title ? 1.55 : 1.25,
        w: 7.8,
        h: 2.15,
        fontSize: 20,
        italic: true,
        color: theme.titleColor,
        valign: 'middle',
      })
      if (item.attribution) {
        slide.addText(`— ${item.attribution}`, {
          x: 1.15,
          y: item.title ? 3.85 : 3.55,
          w: 7.8,
          h: 0.45,
          fontSize: 13,
          color: theme.mutedColor,
          align: 'right',
        })
      }
    } else if (item.layout === 'table') {
      addSlideHeader(slide, item.title, theme)
      const tableRows = []
      if (item.columns.length) {
        tableRows.push(
          item.columns.map((col) => ({
            text: String(col ?? ''),
            options: {
              bold: true,
              color: theme.tableHeaderColor,
              fill: { color: theme.tableHeaderBg },
              fontSize: 12,
              valign: 'middle',
            },
          })),
        )
      }
      item.rows.forEach((row, rowIdx) => {
        const rowCells = Array.isArray(row) ? row : [row]
        const width = item.columns.length || rowCells.length
        const normalized = Array.from({ length: width }, (_, idx) => ({
          text: String(rowCells[idx] ?? ''),
          options: {
            color: theme.textColor,
            fill: { color: rowIdx % 2 === 0 ? theme.tableRowBg : theme.tableRowAltBg },
            fontSize: 11,
            valign: 'middle',
          },
        }))
        tableRows.push(normalized)
      })
      if (tableRows.length) {
        slide.addTable(tableRows, {
          x: 0.6,
          y: 1.22,
          w: 8.8,
          border: { type: 'solid', color: theme.borderColor, pt: 0.75 },
          autoPage: false,
          margin: [4, 6, 4, 6],
        })
      }
    } else if (item.layout === 'two-column') {
      addSlideHeader(slide, item.title, theme)
      const colConfigs = [
        { x: 0.6, heading: item.leftHeading, bullets: item.leftBullets },
        { x: 5.15, heading: item.rightHeading, bullets: item.rightBullets },
      ]
      for (const col of colConfigs) {
        slide.addShape('roundRect', {
          x: col.x,
          y: 1.2,
          w: 4.25,
          h: 3.75,
          fill: { color: theme.cardBg },
          line: { color: theme.borderColor, width: 0.75 },
          rectRadius: 0.08,
        })
        if (col.heading) {
          slide.addText(col.heading, {
            x: col.x + 0.2,
            y: 1.32,
            w: 3.85,
            h: 0.4,
            fontSize: 15,
            bold: true,
            color: theme.accent,
          })
        }
        addBulletsBox(
          slide,
          col.bullets,
          { x: col.x + 0.2, y: col.heading ? 1.78 : 1.38, w: 3.85, h: col.heading ? 3.05 : 3.45 },
          theme,
          13,
        )
      }
    } else {
      addSlideHeader(slide, item.title, theme)
      addBulletsBox(slide, item.bullets, { x: 0.6, y: 1.22, w: 8.8, h: 3.78 }, theme, 15)
    }

    if (item.speakerNotes) {
      slide.addNotes(item.speakerNotes)
    }
  }

  const out = await pptx.write({ outputType: 'uint8array' })
  return out instanceof Uint8Array ? out : new Uint8Array(out)
}

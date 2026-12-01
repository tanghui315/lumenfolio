import test from 'node:test'
import assert from 'node:assert/strict'
import JSZip from 'jszip'
import { buildPptxDeliverable, expandPptxSlides, resolvePptxTheme } from './pptxBuilder.js'

test('resolvePptxTheme supports all 3 themes and aliases', () => {
  assert.equal(resolvePptxTheme('slate').name, 'slate')
  assert.equal(resolvePptxTheme('ocean').name, 'ocean')
  assert.equal(resolvePptxTheme('warm').name, 'warm')
  assert.equal(resolvePptxTheme('academic').name, 'ocean')
  assert.equal(resolvePptxTheme('midnight').name, 'slate')
})

test('expandPptxSlides auto-paginates overflowing bullets, two-column, and tables', () => {
  const manyBullets = Array.from({ length: 16 }, (_, idx) => `Point ${idx + 1}: key empirical finding`)
  const manyRows = Array.from({ length: 20 }, (_, idx) => [`Row ${idx + 1}`, idx * 10])
  const expanded = expandPptxSlides({
    title: 'Quarterly Review',
    slides: [
      { layout: 'bullets', title: 'Highlights', bullets: manyBullets, speakerNotes: 'Intro note', sourceFooter: 'Doc A' },
      {
        layout: 'two-column',
        title: 'Comparison',
        leftColumn: { heading: 'Pros', bullets: manyBullets.slice(0, 8) },
        rightColumn: { heading: 'Cons', bullets: ['Minor latency'] },
      },
      { layout: 'table', title: 'Metrics', table: { columns: ['Metric', 'Value'], rows: manyRows } },
    ],
  })

  const bulletSlides = expanded.filter((s) => s.layout === 'bullets')
  assert.equal(bulletSlides.length, 3)
  assert.equal(bulletSlides[0].title, 'Highlights (1/3)')
  assert.equal(bulletSlides[0].speakerNotes, 'Intro note')
  assert.equal(bulletSlides[1].speakerNotes, '')
  assert.equal(bulletSlides[2].sourceFooter, 'Doc A')

  const twoColSlides = expanded.filter((s) => s.layout === 'two-column')
  assert.equal(twoColSlides.length, 2)
  assert.equal(twoColSlides[0].leftHeading, 'Pros')

  const tableSlides = expanded.filter((s) => s.layout === 'table')
  assert.equal(tableSlides.length, 3) // 9 + 9 + 2 rows
  assert.equal(tableSlides[2].rows.length, 2)
})

test('buildPptxDeliverable outputs a valid PPTX ZIP archive with speaker notes and all 5 layouts', async () => {
  const bytes = await buildPptxDeliverable({
    title: 'AI Knowledge Report',
    subtitle: 'Evidence Summary',
    author: 'Lumenfolio',
    theme: 'slate',
    slides: [
      {
        layout: 'title',
        title: 'AI Knowledge Report',
        subtitle: 'Q4 Findings',
        speakerNotes: 'Opening remarks',
        sourceFooter: 'Internal Corpus',
      },
      {
        layout: 'bullets',
        title: 'Key Takeaways',
        bullets: ['Retrieval improved recall by 24%', 'Zero cloud upload required'],
        speakerNotes: 'Discuss local-first architecture',
        sourceFooter: 'paper.pdf · p3',
      },
      {
        layout: 'two-column',
        title: 'Before vs After',
        leftColumn: { heading: 'Before', bullets: ['Manual lookup'] },
        rightColumn: { heading: 'After', bullets: ['Cited synthesis'] },
        sourceFooter: 'notes.md',
      },
      {
        layout: 'table',
        title: 'Benchmark',
        table: {
          columns: ['Model', 'Score'],
          rows: [['Local-8B', '88.4'], ['Cloud-Pro', '91.2']],
        },
        sourceFooter: 'results.xlsx!Sheet1!A1:B3',
      },
      {
        layout: 'quote',
        title: 'Core Principle',
        quote: 'Evidence must remain inspectable at every step.',
        attribution: 'Research Team',
        speakerNotes: 'Closing thought',
        sourceFooter: 'manifest.docx',
      },
    ],
  })

  assert.ok(bytes instanceof Uint8Array)
  assert.equal(bytes[0], 0x50) // P
  assert.equal(bytes[1], 0x4b) // K
  assert.equal(bytes[2], 0x03)
  assert.equal(bytes[3], 0x04)

  const zip = await JSZip.loadAsync(bytes)
  const slideEntries = Object.keys(zip.files).filter((name) => /^ppt\/slides\/slide\d+\.xml$/.test(name))
  const noteEntries = Object.keys(zip.files).filter((name) => /^ppt\/notesSlides\/notesSlide\d+\.xml$/.test(name))
  assert.equal(slideEntries.length, 5)
  assert.equal(noteEntries.length, 5)

  const slide2Xml = await zip.file('ppt/slides/slide2.xml').async('string')
  assert.match(slide2Xml, /Retrieval improved recall/)
  const note1Xml = await zip.file('ppt/notesSlides/notesSlide1.xml').async('string')
  assert.match(note1Xml, /Opening remarks/)
  const note5Xml = await zip.file('ppt/notesSlides/notesSlide5.xml').async('string')
  assert.match(note5Xml, /Closing thought/)
})

test('expandPptxSlides and buildPptxDeliverable handle quote slides with omitted title', async () => {
  const spec = {
    title: 'Deck Title Should Not Repeat On Quote',
    slides: [
      { layout: 'quote', quote: 'Concise pull quote.', attribution: 'Analyst' },
    ],
  }
  const expanded = expandPptxSlides(spec)
  assert.equal(expanded.length, 1)
  assert.equal(expanded[0].title, '')

  const bytes = await buildPptxDeliverable(spec)
  assert.equal(bytes[0], 0x50)
  assert.equal(bytes[1], 0x4b)
})

import { icon } from '../shared/icons'
import { t } from '../shared/strings'
import { button, element } from '../shared/ui'

const presets = ['moon', 'katana', 'needle', 'hawk', 'mic', 'rashin-hero'] as const
const assets = import.meta.glob<string>([
  './decors/moon.png', './decors/katana.png', './decors/needle.png',
  './decors/hawk.png', './decors/mic.png', './decors/rashin-hero.png',
], { eager: true, import: 'default', query: '?inline' })
const names = ['Moon', 'Katana', 'Needle', 'Hawk', 'Mic', 'Rashin Hero']
const photoKey = 'byte.miniapp.decoration'
const cardKey = 'byte.miniapp.card'
const mimeTypes = ['image/jpeg', 'image/png', 'image/webp']
const metrics = ['statsCpu', 'statsRam', 'statsUptime'] as const
type Choice = (typeof presets)[number] | 'none' | 'photo'
type Metric = (typeof metrics)[number]
type CardSettings = {
  choice: Choice; title: string; x: number; y: number; size: number; mode: 'metrics' | 'text'; text: string
  labels: Partial<Record<Metric, string>>; hidden: Metric[]
}
const defaults: CardSettings = {
  choice: 'moon', title: '', x: .87, y: .06, size: 29, mode: 'metrics', text: '', labels: {}, hidden: [],
}
let settings = { ...defaults }
let photo: string | undefined
let revision = 0

function bound(value: number, min: number, max: number) {
  return Math.min(max, Math.max(min, value))
}

const svg = 'http://www.w3.org/2000/svg'
const filterDefs = document.createElementNS(svg, 'svg')
filterDefs.setAttribute('width', '0')
filterDefs.setAttribute('height', '0')
filterDefs.setAttribute('aria-hidden', 'true')
filterDefs.classList.add('decoration-filters')
const alphaFilter = document.createElementNS(svg, 'filter')
alphaFilter.id = 'decor-alpha'
const transfer = document.createElementNS(svg, 'feComponentTransfer')
const alpha = document.createElementNS(svg, 'feFuncA')
alpha.setAttribute('type', 'linear')
alpha.setAttribute('slope', '5')
transfer.append(alpha)
alphaFilter.append(transfer)
filterDefs.append(alphaFilter)
document.body.append(filterDefs)

try {
  const legacy = JSON.parse(localStorage.getItem(photoKey) ?? 'null')
  if (typeof legacy?.photo === 'string' && /^data:image\/(webp|png);base64,/.test(legacy.photo) && legacy.photo.length < 1_500_000) {
    photo = legacy.photo
  }
  const saved = JSON.parse(localStorage.getItem(cardKey) ?? 'null')
  const choice = saved?.choice ?? legacy?.choice
  if ([...presets, 'none', ...(photo ? ['photo'] : [])].includes(choice)) settings.choice = choice
  for (const [key, min, max] of [['x', 0, 1], ['y', 0, 1], ['size', 14, 58]] as const) {
    if (typeof saved?.[key] === 'number' && Number.isFinite(saved[key])) settings[key] = bound(saved[key], min, max)
  }
  if (typeof saved?.title === 'string') settings.title = saved.title.slice(0, 48)
  if (typeof saved?.text === 'string') settings.text = saved.text.slice(0, 160)
  if (saved?.mode === 'text') settings.mode = 'text'
  if (Array.isArray(saved?.hidden)) settings.hidden = metrics.filter(key => saved.hidden.includes(key))
  if (saved?.labels) settings.labels = Object.fromEntries(metrics.flatMap(key =>
    typeof saved.labels[key] === 'string' ? [[key, saved.labels[key].slice(0, 24)]] : []))
} catch { /* The editor remains usable until the page closes. */ }

function picture(choice: Choice) {
  if (choice === 'none') return undefined
  if (choice === 'photo') return photo
  return assets[`./decors/${choice}.png`]
}

function field(title: string, input: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement) {
  const label = element('label', '', title)
  label.append(input)
  return label
}

function currentTitle() {
  return settings.title.trim() || 'Byte Mini App'
}

function artSurface(card: HTMLElement, editing = false) {
  const art = element('img', 'process-art decoration-position')
  art.alt = ''
  art.draggable = false
  if (editing) {
    art.tabIndex = 0
    art.setAttribute('role', 'group')
    art.setAttribute('aria-label', t('moveDecoration'))
  }
  const heading = card.querySelector('h2')!
  const title = heading.querySelector('button') ?? heading
  const readings = card.querySelector<HTMLElement>('.process-readings')!
  const custom = element('p', 'process-note')
  readings.after(custom)
  card.prepend(art)
  const cells = metrics.map(key => {
    const cell = readings.querySelector(`.${key}`)!.parentElement!
    return { key, cell, label: cell.querySelector('dt span')! }
  })
  function place() {
    card.style.setProperty('--decor-x', String(settings.x))
    card.style.setProperty('--decor-y', String(settings.y))
    card.style.setProperty('--decor-size', String(settings.size))
    card.classList.toggle('decoration-behind-content', settings.x < .56 || settings.y > .18)
  }
  function show() {
    const source = picture(settings.choice)
    card.classList.toggle('has-decoration', Boolean(source))
    art.hidden = !source
    if (source && art.getAttribute('src') !== source) art.src = source
    if (!source) art.removeAttribute('src')
    styleArt(art, settings.choice)
    title.textContent = currentTitle()
    const count = metrics.length - settings.hidden.length
    readings.hidden = settings.mode === 'text' || !count
    readings.style.setProperty('--metric-count', String(count || 1))
    custom.hidden = settings.mode !== 'text' || !settings.text.trim()
    custom.textContent = settings.text
    for (const { key, cell, label } of cells) {
      cell.hidden = settings.hidden.includes(key)
      label.textContent = settings.labels[key]?.trim() || t(key)
    }
    place()
  }
  return { art, show, place }
}

export function addDecoration(card: HTMLElement) {
  const preview = card.cloneNode(true) as HTMLElement
  preview.classList.add('decoration-preview')
  const titleButton = button('', () => openEditor(titleButton), 'decoration-title')
  titleButton.setAttribute('aria-haspopup', 'dialog')
  const heading = card.querySelector('h2')!
  heading.classList.add('decoration-heading')
  heading.replaceChildren(titleButton)
  const live = artSurface(card)
  const sample = artSurface(preview, true)
  const dialog = element('dialog', 'decoration-dialog')
  dialog.setAttribute('aria-label', t('chooseDecoration'))
  const status = element('p', 'hint decoration-status')
  status.setAttribute('role', 'status')
  const grid = element('div', 'decoration-options')
  const movement = element('p', 'hint decoration-movement', t('moveDecoration'))
  const upload = element('input', 'decoration-file')
  upload.type = 'file'
  upload.accept = mimeTypes.join(',')
  upload.setAttribute('aria-label', t('choosePhoto'))
  const photoPicker = element('label', 'decoration-upload')
  photoPicker.append(icon('image'), element('span', '', t('choosePhoto')), upload)
  const remove = button(t('removePhoto'), () => {
    revision++
    photo = undefined
    if (settings.choice === 'photo') settings.choice = 'none'
    savePhoto()
    saveSettings(false)
    upload.focus()
  })
  const close = button(t('closeDecoration'), () => dialog.close(), 'primary')
  const reset = button(t('resetCard'), () => {
    revision++
    settings = { ...defaults }
    syncControls()
    saveSettings()
  })
  const launch = element('button', 'decoration-trigger decoration-position')
  launch.type = 'button'
  launch.setAttribute('aria-label', t('chooseDecoration'))
  launch.setAttribute('aria-haspopup', 'dialog')
  const gear = element('span', 'decoration-gear')
  gear.append(icon('settings'))
  launch.append(gear)
  let opener = launch

  function openEditor(control: HTMLButtonElement) {
    opener = control
    title.value = currentTitle()
    dialog.showModal()
    if (control === titleButton) {
      title.focus()
      title.select()
    }
  }

  launch.addEventListener('click', event => {
    const touch = event instanceof PointerEvent && event.pointerType === 'touch'
    if (touch && !launch.classList.contains('revealed')) {
      launch.classList.add('revealed')
      return
    }
    openEditor(launch)
  })
  dialog.addEventListener('close', () => {
    launch.classList.remove('revealed')
    opener.focus({ preventScroll: true })
  })
  card.addEventListener('focusout', event => {
    if (!(event.relatedTarget instanceof Node) || !card.contains(event.relatedTarget)) launch.classList.remove('revealed')
  })

  const title = element('input')
  title.maxLength = 48
  const size = element('input')
  size.type = 'range'
  size.min = '14'
  size.max = '58'
  const mode = element('select')
  for (const [value, key] of [['metrics', 'keepMetrics'], ['text', 'customCardText']] as const) {
    const option = element('option', '', t(key))
    option.value = value
    mode.append(option)
  }
  const note = element('textarea')
  note.maxLength = 160
  note.rows = 3
  const noteField = field(t('customCardText'), note)
  const labels = element('fieldset', 'decoration-metrics')
  labels.append(element('legend', '', t('cardMetrics')))
  const metricControls = metrics.map(key => {
    const row = element('div', 'decoration-metric')
    const visible = element('input')
    visible.type = 'checkbox'
    const label = element('input')
    label.maxLength = 24
    label.placeholder = t(key)
    label.setAttribute('aria-label', `${t('metricLabel')} · ${t(key)}`)
    row.append(field(t(key), visible), label)
    labels.append(row)
    visible.addEventListener('change', () => {
      settings.hidden = metrics.filter(metric => metric === key ? !visible.checked : settings.hidden.includes(metric))
      saveSettings()
    })
    label.addEventListener('input', () => {
      settings.labels = { ...settings.labels, [key]: label.value }
      saveSettings()
    })
    return { key, visible, label }
  })
  function syncControls() {
    title.value = currentTitle()
    size.value = String(settings.size)
    mode.value = settings.mode
    note.value = settings.text
    for (const { key, visible, label } of metricControls) {
      visible.checked = !settings.hidden.includes(key)
      label.value = settings.labels[key] ?? ''
    }
  }
  title.addEventListener('input', () => { settings.title = title.value; saveSettings() })
  size.addEventListener('input', () => { settings.size = size.valueAsNumber; saveSettings() })
  mode.addEventListener('change', () => { settings.mode = mode.value === 'text' ? 'text' : 'metrics'; saveSettings() })
  note.addEventListener('input', () => { settings.text = note.value; saveSettings() })

  const choices = new Map<Choice, { control: HTMLButtonElement; image: HTMLImageElement }>()
  for (const [choice, name] of [
    ...presets.flatMap((id, index) => picture(id) ? [[id, names[index]] as const] : []),
    ['photo', t('ownPhoto')], ['none', t('noDecoration')],
  ] as const) {
    const control = button('', () => { revision++; settings.choice = choice; saveSettings() }, 'decoration-option')
    const image = element('img')
    image.alt = ''
    styleArt(image, choice)
    control.append(image, element('span', '', name))
    choices.set(choice, { control, image })
    grid.append(control)
  }

  function show() {
    live.show()
    sample.show()
    const source = picture(settings.choice)
    size.disabled = !source
    movement.hidden = !source
    labels.hidden = settings.mode !== 'metrics'
    noteField.hidden = settings.mode !== 'text'
    for (const [choice, { control, image }] of choices) {
      const thumbnail = picture(choice)
      control.setAttribute('aria-pressed', String(source ? settings.choice === choice : choice === 'none'))
      control.hidden = choice === 'photo' && !thumbnail
      image.hidden = !thumbnail
      if (thumbnail && image.getAttribute('src') !== thumbnail) image.src = thumbnail
      if (!thumbnail) image.removeAttribute('src')
    }
    remove.hidden = !photo
  }

  function saveSettings(clearStatus = true) {
    if (clearStatus) status.textContent = ''
    try {
      localStorage.setItem(cardKey, JSON.stringify(settings))
    } catch { status.textContent = t('decorationNotStored') }
    show()
  }

  function savePhoto() {
    status.textContent = ''
    try {
      if (photo) localStorage.setItem(photoKey, JSON.stringify({ choice: 'photo', photo }))
      else localStorage.removeItem(photoKey)
    } catch { status.textContent = t('decorationNotStored') }
  }

  upload.addEventListener('change', async () => {
    const file = upload.files?.[0]
    upload.value = ''
    if (!file) return
    const version = ++revision
    status.textContent = ''
    try {
      const normalized = await normalizePhoto(file)
      if (version !== revision || !card.isConnected) return
      photo = normalized
      settings.choice = 'photo'
      savePhoto()
      saveSettings(false)
    } catch {
      if (version === revision) status.textContent = t('invalidDecorationPhoto')
    }
  })

  let drag: { id: number; x: number; y: number; startX: number; startY: number } | undefined
  sample.art.addEventListener('pointerdown', event => {
    if (!event.isPrimary || event.button !== 0) return
    drag = { id: event.pointerId, x: event.clientX, y: event.clientY, startX: settings.x, startY: settings.y }
    sample.art.setPointerCapture(event.pointerId)
  })
  sample.art.addEventListener('pointermove', event => {
    if (!drag || drag.id !== event.pointerId) return
    const roomX = Math.max(1, preview.clientWidth - sample.art.offsetWidth)
    const roomY = Math.max(1, preview.clientHeight - sample.art.offsetHeight)
    settings.x = bound(drag.startX + (event.clientX - drag.x) / roomX, 0, 1)
    settings.y = bound(drag.startY + (event.clientY - drag.y) / roomY, 0, 1)
    live.place()
    sample.place()
  })
  sample.art.addEventListener('lostpointercapture', event => {
    if (!drag || drag.id !== event.pointerId) return
    drag = undefined
    saveSettings()
  })
  sample.art.addEventListener('keydown', event => {
    const moves: Record<string, [number, number]> = { ArrowLeft: [-.05, 0], ArrowRight: [.05, 0], ArrowUp: [0, -.05], ArrowDown: [0, .05] }
    if (!Object.hasOwn(moves, event.key)) return
    event.preventDefault()
    const [x, y] = moves[event.key]
    settings.x = bound(settings.x + x, 0, 1)
    settings.y = bound(settings.y + y, 0, 1)
    saveSettings()
  })

  const previewBlock = element('div', 'decoration-sample')
  previewBlock.append(element('h3', '', t('cardPreview')), preview, movement)
  const fields = element('div', 'decoration-fields')
  fields.append(field(t('cardTitle'), title), field(t('decorationSize'), size), grid, photoPicker, remove,
    field(t('cardBottomRow'), mode), labels, noteField)
  const layout = element('div', 'decoration-layout')
  layout.append(previewBlock, fields)
  const footer = element('div', 'decoration-actions')
  footer.append(reset, close)
  dialog.append(element('h2', '', t('chooseDecoration')), layout, status, footer)
  card.append(launch, dialog)
  syncControls()
  show()
}

function styleArt(image: HTMLImageElement, choice: Choice) {
  image.classList.toggle('decoration-moon', choice === 'moon')
  image.classList.toggle('decoration-ink', choice !== 'moon' && choice !== 'photo' && choice !== 'none' && choice !== 'rashin-hero')
}

async function normalizePhoto(file: File) {
  if (!mimeTypes.includes(file.type) || file.size > 8 * 1024 * 1024) throw new Error('Unsupported photo')
  const header = new Uint8Array(await file.slice(0, 12).arrayBuffer())
  const startsWith = (bytes: number[], offset = 0) => bytes.every((byte, index) => header[offset + index] === byte)
  const valid = file.type === 'image/jpeg' ? startsWith([0xff, 0xd8, 0xff])
    : file.type === 'image/png' ? startsWith([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
      : startsWith([0x52, 0x49, 0x46, 0x46]) && startsWith([0x57, 0x45, 0x42, 0x50], 8)
  if (!valid) throw new Error('Unsupported photo')
  const bitmap = await createImageBitmap(file)
  try {
    if (bitmap.width > 8192 || bitmap.height > 8192) throw new Error('Photo dimensions exceed limit')
    const canvas = element('canvas')
    const scale = Math.min(1, 512 / Math.max(bitmap.width, bitmap.height))
    canvas.width = Math.max(1, Math.round(bitmap.width * scale))
    canvas.height = Math.max(1, Math.round(bitmap.height * scale))
    const context = canvas.getContext('2d')
    if (!context) throw new Error('Photo conversion unavailable')
    context.drawImage(bitmap, 0, 0, canvas.width, canvas.height)
    return canvas.toDataURL('image/webp', .84)
  } finally { bitmap.close() }
}

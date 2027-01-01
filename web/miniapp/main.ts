import { api, app, button, element, header, languageSelect } from '../shared/ui'
import { icon, type Icon } from '../shared/icons'
import { isLanguage, language, setLanguage, t } from '../shared/strings'
import { addDecoration } from './decoration'

declare const __BYTE_PREVIEW__: boolean

const pages = ['overview', 'modules', 'settings'] as const
type Page = (typeof pages)[number]

type Module = { name: string; version: number; status: 'enabled' | 'disabled' | 'revoked'; permissions: string[] }
type Snapshot = { connected: boolean; prefix: string; language: string; modules: Module[]; errors: string[]; action: string }
type Stats = { cpuPercent: number | null; rssKiB: number | null; uptimeSeconds: number }
declare global {
  interface Window {
    Telegram?: { WebApp?: { initData: string; ready(): void } }
    TelegramWebviewProxy?: { postEvent(type: string, data: string): void }
  }
}

function ready() {
  try {
    if (window.Telegram?.WebApp) window.Telegram.WebApp.ready()
    else if (window.TelegramWebviewProxy) window.TelegramWebviewProxy.postEvent('web_app_ready', '{}')
    else if (window.parent !== window) {
      window.parent.postMessage(JSON.stringify({ eventType: 'web_app_ready', eventData: {} }), 'https://web.telegram.org')
    }
  } catch {
    // Older clients can display the page without a ready notification.
  }
}
let snapshot: Snapshot | undefined
let page: Page = 'overview'
let sessionBearer = ''
let accessError = false
type CommandSettings = Pick<Snapshot, 'prefix' | 'language'>
let desired: CommandSettings | undefined
let saveState: 'idle' | 'saving' | 'saved' | 'failed' = 'idle'
let pendingPage: Page | undefined
let finishTransition: (() => void) | undefined
let stats: Stats | undefined
let statsTimer = 0
let statsBusy = false
let lastStatsRequest = -Infinity
const desktop = matchMedia('(min-width: 700px)')
const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)')
const localeKey = 'byte.miniapp.language'
try {
  const savedLanguage = localStorage.getItem(localeKey)
  if (savedLanguage && isLanguage(savedLanguage)) setLanguage(savedLanguage)
} catch { /* The interface can still change language in this session. */ }

app.className = 'mini-app'
const viewport = element('div', 'workspace-viewport')
const nav = element('nav', 'navigation')
app.append(header(updateLanguage), viewport)
placeNavigation()

app.addEventListener('pointerdown', () => { app.dataset.input = 'pointer' }, { capture: true })
window.addEventListener('keydown', () => { delete app.dataset.input }, { capture: true })
desktop.addEventListener('change', placeNavigation)
reducedMotion.addEventListener('change', () => { if (reducedMotion.matches) finishTransition?.() })
document.addEventListener('visibilitychange', () => {
  if (statsVisible()) refreshStats()
  scheduleStats()
})

function placeNavigation() {
  const focused = nav.contains(document.activeElement) ? document.activeElement as HTMLElement : null
  if (desktop.matches) viewport.before(nav)
  else viewport.after(nav)
  focused?.focus({ preventScroll: true })
}

function updateLanguage() {
  try { localStorage.setItem(localeKey, language) } catch { /* Use the current in-memory selection. */ }
  const fromSettings = document.activeElement?.matches('.interface-language')
  app.querySelector('header')?.replaceWith(header(updateLanguage))
  render()
  if (fromSettings) viewport.querySelector<HTMLElement>('.interface-language')?.focus({ preventScroll: true })
}

function go(view: Page) {
  if (finishTransition) {
    pendingPage = view === page ? undefined : view
    return
  }
  if (view === page) return
  const direction = Math.sign(pages.indexOf(view) - pages.indexOf(page))
  const previous = viewport.firstElementChild as HTMLElement
  page = view
  const next = renderWorkspace()
  viewport.replaceChildren(next)
  refreshNavigation()
  next.querySelector('h1')?.focus({ preventScroll: true })
  scheduleStats()
  if (reducedMotion.matches) return

  previous.inert = true
  viewport.prepend(previous)
  viewport.classList.add('workspace-moving')
  const options = { duration: desktop.matches ? 330 : 400, easing: 'cubic-bezier(.30, 0, .25, 1)' }
  const outgoing = previous.animate({ transform: ['translateX(0)', `translateX(${-direction * 100}%)`] }, options)
  const incoming = next.animate({ transform: [`translateX(${direction * 100}%)`, 'translateX(0)'] }, options)
  const finish = () => {
    if (finishTransition !== finish) return
    finishTransition = undefined
    outgoing.cancel()
    incoming.cancel()
    previous.remove()
    viewport.classList.remove('workspace-moving')
    const queued = pendingPage
    pendingPage = undefined
    if (queued) go(queued)
  }
  finishTransition = finish
  incoming.onfinish = finish
}

const categories: Record<string, Parameters<typeof t>[0]> = {
  helper_unavailable: 'helperUnavailable', helper_delivery: 'helperDelivery',
  module_invocation: 'moduleInvocation', module_workflow: 'moduleWorkflow',
}

function link(name: Icon, title: string, value: string) {
  const item = button('', () => go(name === 'modules' ? 'modules' : 'settings'), 'quick-row')
  const badge = element('span', 'icon-tile')
  badge.append(icon(name))
  item.append(badge, element('span', 'quick-label', title), element('strong', 'quick-value', value), icon('arrow'))
  return item
}

function renderWorkspace() {
  const heading = element('h1', 'page-title', t(page))
  heading.tabIndex = -1
  const head = element('section', 'page-heading')
  head.append(element('p', 'eyebrow', t('web')), heading)
  const workspace = element('div', `workspace workspace-${page}`)
  workspace.append(head)

  if (!snapshot) {
    const panel = element('section', 'panel')
    panel.append(element('p', accessError ? 'error' : 'hint', t(accessError ? 'appAccess' : 'wait')))
    workspace.append(panel)
  } else if (page === 'overview') {
    const outlet = statsCard(snapshot.connected)
    const actions = element('section', 'panel quick-links')
    const active = snapshot.modules.filter(module => module.status === 'enabled').length
    const prefixLink = link('terminal', t('prefix'), snapshot.prefix)
    prefixLink.classList.add('prefix-link')
    actions.append(link('modules', t('activeModules'), String(active)), prefixLink)
    const recent = element('section', 'panel error-list')
    const title = element('h2', 'section-title')
    title.append(icon('alert'), element('span', '', t('recent')))
    recent.append(title)
    for (const message of snapshot.errors) recent.append(element('p', 'hint', t(categories[message] ?? 'error')))
    if (!snapshot.errors.length) recent.append(element('p', 'hint', t('noErrors')))
    workspace.append(outlet, actions, recent)
  } else if (page === 'modules') {
    const panel = element('section', 'panel module-list')
    for (const module of snapshot.modules) {
      const item = element('article', 'module-item')
      const row = element('div', 'module-row')
      const badge = element('span', 'icon-tile')
      badge.append(icon('modules'))
      const detail = element('div', 'module-detail')
      detail.append(element('h2', '', module.name), element('span', 'hint', `v${module.version}`))
      row.append(badge, detail, element('span', `status-pill ${module.status}`, t(module.status)))
      item.append(row)
      const grants = element('div', 'permissions')
      grants.setAttribute('aria-label', t('permissions'))
      for (const permission of module.permissions) grants.append(element('code', 'permission', permission))
      if (!module.permissions.length) grants.append(element('span', 'hint', t('noPermissions')))
      item.append(grants)
      panel.append(item)
    }
    if (!snapshot.modules.length) panel.append(element('p', '', t('emptyModules')))
    workspace.append(panel)
  } else {
    const display = element('section', 'panel')
    const displayTitle = element('h2', 'section-title')
    displayTitle.append(icon('settings'), element('span', '', t('interface')))
    const uiLabel = element('label', '', t('interfaceLanguage'))
    const ui = languageSelect(language, ['en', 'uk', 'ru'], t('interfaceLanguage'))
    ui.addEventListener('change', () => {
      if (isLanguage(ui.value)) setLanguage(ui.value)
      updateLanguage()
    })
    ui.classList.add('interface-language')
    uiLabel.append(selectControl(ui))
    display.append(displayTitle, uiLabel)

    const panel = element('section', 'panel')
    const form = element('form')
    const commandTitle = element('h2', 'section-title')
    commandTitle.append(icon('terminal'), element('span', '', t('commands')))
    const prefix = element('select')
    for (const value of ['.', '!', '/']) {
      const option = element('option', '', value)
      option.value = value
      prefix.append(option)
    }
    prefix.name = 'prefix'
    prefix.value = desired?.prefix ?? snapshot.prefix
    const locale = languageSelect(desired?.language ?? snapshot.language, ['en', 'uk'], t('commandLanguage'))
    locale.name = 'language'
    prefix.disabled = locale.disabled = saveState === 'failed'
    const prefixLabel = element('label', '', t('prefix'))
    prefixLabel.append(selectControl(prefix))
    const localeLabel = element('label', '', t('commandLanguage'))
    localeLabel.append(selectControl(locale))
    form.append(commandTitle, prefixLabel, localeLabel)
    form.addEventListener('submit', event => event.preventDefault())
    form.addEventListener('change', () => {
      desired = { prefix: prefix.value, language: locale.value }
      void saveSettings()
    })
    panel.append(form, saveNotice())
    workspace.append(display, panel)
  }

  return workspace
}

function selectControl(select: HTMLSelectElement) {
  const control = element('span', 'select-control')
  control.append(select)
  return control
}

const tabs = pages.map(view => {
  const tab = button('', () => go(view))
  tab.append(icon(view), element('span'))
  nav.append(tab)
  return tab
})

function refreshNavigation() {
  nav.setAttribute('aria-label', t('web'))
  for (const [index, view] of pages.entries()) {
    const tab = tabs[index]
    tab.lastElementChild!.textContent = t(view)
    if (view === page) tab.setAttribute('aria-current', 'page')
    else tab.removeAttribute('aria-current')
  }
}

function render() {
  pendingPage = undefined
  finishTransition?.()
  viewport.replaceChildren(renderWorkspace())
  refreshNavigation()
  scheduleStats()
}

function statsCard(connected: boolean) {
  const card = element('section', 'account-card process-card')
  const body = element('div', 'account-body')
  body.append(element('h2', '', 'Byte Mini App'))
  const readings = element('dl', 'process-readings')
  const values = statsValues()
  for (const [key, symbol] of [['statsCpu', 'chip'], ['statsRam', 'memory'], ['statsUptime', 'clock']] as const) {
    const pair = element('div')
    const label = element('dt')
    label.append(icon(symbol), element('span', '', t(key)))
    pair.append(label, element('dd', key, values[key]))
    readings.append(pair)
  }
  body.append(readings)
  if (!connected) body.append(element('p', 'hint', t('noStoredSession')))
  card.append(body)
  addDecoration(card)
  return card
}

function statsValues() {
  const number = new Intl.NumberFormat(language, { maximumFractionDigits: 1 })
  return {
    statsCpu: stats?.cpuPercent == null ? '—'
      : new Intl.NumberFormat(language, { style: 'percent', maximumFractionDigits: 1 }).format(stats.cpuPercent / 100),
    statsRam: stats?.rssKiB == null ? '—' : number.format(stats.rssKiB / 1024) + '\u00a0MiB',
    statsUptime: stats ? formatUptime(stats.uptimeSeconds) : '—',
  }
}

function formatUptime(seconds: number) {
  const units = [['day', 86400], ['hour', 3600], ['minute', 60], ['second', 1]] as const
  const index = units.findIndex(([, size]) => seconds >= size)
  return (index < 0 ? units.slice(-1) : units.slice(index, index + 2)).map(([unit, size]) => {
    const value = Math.floor(seconds / size)
    seconds %= size
    return new Intl.NumberFormat(language, { style: 'unit', unit, unitDisplay: 'short' }).format(value)
  }).join(' ')
}

function statsVisible() {
  return Boolean(snapshot) && page === 'overview' && document.visibilityState === 'visible'
}

function scheduleStats() {
  clearTimeout(statsTimer)
  if (statsVisible() && !statsBusy && !__BYTE_PREVIEW__) {
    statsTimer = window.setTimeout(() => void pollStats(), Math.max(0, 5000 - (performance.now() - lastStatsRequest)))
  }
}

async function pollStats() {
  if (!statsVisible() || statsBusy) return
  statsBusy = true
  lastStatsRequest = performance.now()
  try {
    stats = await api<Stats>('/api/app/stats', {}, sessionBearer)
  } catch {
    stats = undefined
  } finally {
    statsBusy = false
    if (statsVisible()) refreshStats()
    scheduleStats()
  }
}

function refreshStats() {
  for (const [key, value] of Object.entries(statsValues())) {
    for (const reading of viewport.querySelectorAll(`.workspace:not([inert]) .${key}`)) {
      if (reading.textContent !== value) reading.textContent = value
    }
  }
}

function updateNotice(notice: HTMLElement) {
  const failed = saveState === 'failed'
  notice.className = `save-notice ${failed ? 'error' : 'status'}`
  notice.setAttribute('role', failed ? 'alert' : 'status')
  notice.textContent = saveState === 'idle' ? '' : t(failed ? 'settingsSaveFailed' : saveState === 'saving' ? 'savingSettings' : 'saved')
  notice.hidden = saveState === 'idle'
}

function saveNotice() {
  const notice = element('p')
  updateNotice(notice)
  return notice
}

function showSaveState() {
  const notice = viewport.querySelector<HTMLElement>('.workspace:not([inert]) .save-notice')
  if (notice) updateNotice(notice)
}

async function saveSettings() {
  if (!snapshot || saveState === 'saving' || saveState === 'failed') return
  saveState = 'saving'
  showSaveState()
  try {
    while (desired && (desired.prefix !== snapshot.prefix || desired.language !== snapshot.language)) {
      const change = desired
      if (__BYTE_PREVIEW__) snapshot = { ...snapshot, ...change }
      else snapshot = await api<Snapshot>('/api/app/settings', { ...change, action: snapshot.action }, sessionBearer)
      if (desired === change && (snapshot.prefix !== change.prefix || snapshot.language !== change.language)) {
        throw new Error(t('settingsSaveFailed'))
      }
    }
    desired = undefined
    saveState = 'saved'
  } catch {
    // The server may have committed the change before the response was lost.
    // Reopen for a fresh snapshot and action instead of retrying an ambiguous write.
    desired = undefined
    saveState = 'failed'
    for (const select of viewport.querySelectorAll<HTMLSelectElement>('.workspace:not([inert]) form select')) {
      select.value = select.name === 'prefix' ? snapshot.prefix : snapshot.language
      select.disabled = true
    }
  }
  const prefix = viewport.querySelector('.workspace:not([inert]) .prefix-link .quick-value')
  if (prefix) prefix.textContent = snapshot.prefix
  showSaveState()
}

async function start() {
  render()
  if (__BYTE_PREVIEW__) {
    stats = { cpuPercent: 1.7, rssKiB: 43264, uptimeSeconds: 3780 }
    snapshot = {
      connected: true, prefix: '.', language: 'en', errors: [], action: '',
      modules: [
        { name: 'reminders', version: 3, status: 'enabled', permissions: ['workflow', 'operations'] },
        { name: 'notes-and-local-archive', version: 2, status: 'disabled', permissions: ['record.read', 'record.write'] },
      ],
    }
  } else {
    try {
      const webApp = window.Telegram?.WebApp
      const initData = webApp?.initData || new URLSearchParams(location.hash.slice(1)).get('tgWebAppData')
      if (!initData) throw new Error(t('appAccess'))
      history.replaceState(null, '', location.pathname)
      const session = await api<{ token: string; snapshot: Snapshot }>('/api/app/session', { initData })
      sessionBearer = session.token
      snapshot = session.snapshot
    } catch { accessError = true }
    ready()
  }
  render()
}
void start()

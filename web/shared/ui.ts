import './theme.css'
import './glass.css'
import './desktop.css'
import { language, setLanguage, t, type Language } from './strings'
import { icon } from './icons'

declare const __BYTE_PREVIEW__: boolean
export const app = document.querySelector<HTMLElement>('#app')!
const scenery = document.createElement('div')
scenery.className = 'scenery'
scenery.setAttribute('aria-hidden', 'true')
app.before(scenery)

export function element<K extends keyof HTMLElementTagNameMap>(
  tag: K, className = '', text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag)
  node.className = className
  if (text !== undefined) node.textContent = text
  return node
}

export function button(text: string, run: () => void, className = 'button'): HTMLButtonElement {
  const node = element('button', className, text)
  node.type = 'button'
  node.addEventListener('click', run)
  return node
}

const themeKey = 'byte.theme'
const systemDark = matchMedia('(prefers-color-scheme: dark)')
const root = document.documentElement
let initialTheme = __BYTE_PREVIEW__ ? new URLSearchParams(location.search).get('style') : null
if (initialTheme !== 'light' && initialTheme !== 'dark') {
  try { initialTheme = localStorage.getItem(themeKey) } catch { /* Storage can be blocked in a webview. */ }
}
if (initialTheme === 'light' || initialTheme === 'dark') root.dataset.theme = initialTheme

let themeTransition: ViewTransition | undefined
let toTheme: 'light' | 'dark' | undefined
const themeMotion = matchMedia('(prefers-reduced-motion: reduce)')

function applyTheme(theme: 'light' | 'dark') {
  root.dataset.theme = theme
  syncThemeToggle()
  try { localStorage.setItem(themeKey, theme) } catch { /* The choice still applies on this page. */ }
}

function stopThemeReveal() {
  themeTransition?.skipTransition()
  themeTransition = toTheme = undefined
  root.classList.remove('theme-reveal', 'theme-reveal-live')
}

const themeToggle = button('', () => {
  const theme = (toTheme ?? (isDark() ? 'dark' : 'light')) === 'dark' ? 'light' : 'dark'
  if (themeTransition || themeMotion.matches || !document.startViewTransition) {
    stopThemeReveal()
    applyTheme(theme)
    return
  }
  const { left, top, width, height } = themeToggle.getBoundingClientRect()
  const x = left + width / 2
  const y = top + height / 2
  const radius = Math.hypot(Math.max(x, innerWidth - x), Math.max(y, innerHeight - y))
  toTheme = theme
  root.classList.add('theme-reveal')
  const transition = document.startViewTransition(() => {
    if (themeTransition !== transition) return
    // Keep only the old screenshot. The new page stays live under its mask.
    root.classList.add('theme-reveal-live')
    applyTheme(theme)
  })
  themeTransition = transition
  void transition.ready.then(() => {
    if (themeTransition !== transition) return
    const mask = `radial-gradient(circle at ${x}px ${y}px, transparent var(--theme-radius), black calc(var(--theme-radius) + 1px))`
    root.animate({
      maskImage: [mask, mask], '--theme-radius': ['-1px', `${radius}px`],
    }, {
      pseudoElement: '::view-transition-old(root)', duration: 370, easing: 'cubic-bezier(.24, .56, .45, .90)', fill: 'both',
    })
  }).catch(() => transition.skipTransition())
  const cleanup = () => {
    if (themeTransition === transition) stopThemeReveal()
  }
  void transition.finished.then(cleanup, cleanup)
}, 'theme-toggle')
themeMotion.addEventListener('change', () => { if (themeMotion.matches) themeTransition?.skipTransition() })
const sun = icon('sun')
const moon = icon('moon')
sun.classList.add('theme-sun')
moon.classList.add('theme-moon')
themeToggle.append(sun, moon)
systemDark.addEventListener('change', syncThemeToggle)

function isDark() {
  return root.dataset.theme ? root.dataset.theme === 'dark' : systemDark.matches
}

function syncThemeToggle() {
  themeToggle.setAttribute('aria-pressed', String(isDark()))
}

const names = { en: 'English', uk: 'Українська', ru: 'Русский' }
const languages = Object.keys(names) as Language[]
let openMenu: { control: HTMLElement; close: () => void } | undefined

document.addEventListener('pointerdown', event => {
  if (!(event.target instanceof Node)) return
  if (themeTransition && event.target !== root && !themeToggle.contains(event.target)) {
    const theme = toTheme
    stopThemeReveal()
    if (theme && root.dataset.theme !== theme) applyTheme(theme)
  }
  if (openMenu && !openMenu.control.contains(event.target)) openMenu.close()
}, true)

export function languageSelect(value: string, locales: readonly Language[], ariaLabel: string): HTMLSelectElement {
  const select = element('select', 'locale')
  select.setAttribute('aria-label', ariaLabel)
  for (const locale of locales) {
    const option = element('option', '', names[locale])
    option.value = locale
    select.append(option)
  }
  select.value = value
  return select
}

function languageMenu(update: () => void) {
  const control = element('div', 'header-locale')
  const menu = element('div', 'locale-menu')
  menu.id = 'header-languages'
  menu.hidden = true
  menu.setAttribute('role', 'menu')
  menu.setAttribute('aria-label', t('interfaceLanguage'))
  const trigger = button('', () => menu.hidden ? open() : close(), 'locale-trigger')
  trigger.append(icon('globe'), element('span', '', names[language]), icon('chevron'))
  trigger.lastElementChild?.classList.add('locale-chevron')
  trigger.setAttribute('aria-label', `${t('interfaceLanguage')}: ${names[language]}`)
  trigger.setAttribute('aria-haspopup', 'menu')
  trigger.setAttribute('aria-controls', menu.id)
  trigger.setAttribute('aria-expanded', 'false')
  const entries = languages.map(locale => {
    const item = button('', () => {
      close()
      if (locale !== language) {
        setLanguage(locale)
        update()
      }
      app.querySelector<HTMLElement>('.locale-trigger')?.focus({ preventScroll: true })
    }, 'locale-option')
    const name = element('span', '', names[locale])
    name.lang = locale
    item.append(name)
    if (locale === language) item.append(icon('check'))
    item.setAttribute('role', 'menuitemradio')
    item.setAttribute('aria-checked', String(locale === language))
    item.tabIndex = -1
    menu.append(item)
    return item
  })
  function close() {
    menu.hidden = true
    trigger.setAttribute('aria-expanded', 'false')
    if (openMenu?.control === control) openMenu = undefined
  }
  function open(index = languages.indexOf(language)) {
    openMenu?.close()
    menu.hidden = false
    trigger.setAttribute('aria-expanded', 'true')
    openMenu = { control, close }
    entries[index].focus({ preventScroll: true })
  }
  control.addEventListener('focusout', event => {
    if (!control.contains(event.relatedTarget as Node | null)) close()
  })
  control.addEventListener('keydown', event => {
    const index = entries.indexOf(document.activeElement as HTMLButtonElement)
    if (index >= 0 && (event.key === 'Enter' || event.key === ' ')) {
      event.preventDefault()
      entries[index].click()
    } else if (event.key === 'Escape' && !menu.hidden) {
      event.preventDefault()
      event.stopPropagation()
      close()
      trigger.focus({ preventScroll: true })
    } else if (event.key === 'Tab' && !menu.hidden) {
      close()
      trigger.focus({ preventScroll: true })
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      const direction = event.key === 'ArrowDown' ? 1 : -1
      if (menu.hidden) open(direction === 1 ? 0 : entries.length - 1)
      else entries[(index + direction + entries.length) % entries.length].focus({ preventScroll: true })
    } else if (!menu.hidden && (event.key === 'Home' || event.key === 'End')) {
      event.preventDefault()
      entries[event.key === 'Home' ? 0 : entries.length - 1].focus({ preventScroll: true })
    }
  })
  control.append(trigger, menu)
  return control
}

export function header(update: () => void): HTMLElement {
  const bar = element('header', 'topbar')
  const brand = element('div', 'brand')
  const mark = element('span', 'mark')
  mark.setAttribute('aria-hidden', 'true')
  for (let i = 0; i < 6; i++) mark.append(element('i'))
  brand.append(mark, element('span', '', 'Byte'))
  const controls = element('div', 'header-controls')
  themeToggle.setAttribute('aria-label', t('darkTheme'))
  themeToggle.title = t('darkTheme')
  syncThemeToggle()
  controls.append(themeToggle, languageMenu(update))
  bar.append(brand, controls)
  return bar
}

export class HttpError extends Error {
  constructor(readonly status: number) { super(t('error')) }
}

export async function api<T>(path: string, body?: unknown, token?: string, signal?: AbortSignal): Promise<T> {
  const headers: Record<string, string> = {}
  if (body !== undefined) headers['Content-Type'] = 'application/json'
  if (token) headers.Authorization = `Bearer ${token}`
  const response = await fetch(path, {
    method: body === undefined ? 'GET' : 'POST',
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    cache: 'no-store',
    signal: signal ? AbortSignal.any([signal, AbortSignal.timeout(9000)]) : AbortSignal.timeout(9000),
  })
  if (!response.ok) throw new HttpError(response.status)
  return response.json() as Promise<T>
}

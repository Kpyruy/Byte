import { api, app, button, element, header, HttpError } from '../shared/ui'
import { icon } from '../shared/icons'
import { demo, t } from '../shared/strings'

declare const __BYTE_PREVIEW__: boolean
type Step = 'start' | 'code' | 'password' | 'qr' | 'pending' | 'done' | 'closed' | 'failed' | 'unavailable'
type Stage = 'setup' | 'qr' | 'account' | 'phone' | 'code' | 'two_factor' | 'save'
type State = { step: Step; hint?: string; qr?: string; qrExpiresAtMs?: number; stage?: Stage; failure?: string; revision?: number; retryAfterMs?: number }
type Action = 'qr' | 'phone' | 'code' | 'password' | 'poll' | 'cancel' | 'retry'
type View = Step | 'phone'
type Problem = 'invalid' | 'interrupted'
let state: State = { step: 'start' }
let phoneSelected = false
let qrShown = false
let sessionBearer = ''
let busy = false
let cancelQueued = false
let problem: Problem | undefined
let waiting: AbortController | undefined
let clockTimer = 0
let retryAt: number | undefined
let submittedStage: Stage | undefined
let online = false
let shownView: View | undefined
let heightAnimation: Animation | undefined
const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)')

const layout = element('div', 'auth-layout')
const intro = element('section', 'auth-intro')
const introTitle = element('h1')
const introLead = element('p', 'auth-lead')
const artwork = document.querySelector<HTMLTemplateElement>('#auth-art')!
intro.append(introTitle, introLead, artwork.content)
const panel = element('section', 'panel auth-panel')
const progress = element('ol', 'auth-progress')
progress.setAttribute('role', 'list')
const progressSteps = (['method', 'verification', 'accountConnected'] as const).map(key => {
  const item = element('li')
  const label = element('span', 'progress-label', t(key))
  item.append(label)
  progress.append(item)
  return { item, label, key }
})
let activeProgress = -1
const content = element('div', 'auth-step')
const pendingNotice = element('p', 'hint')
pendingNotice.hidden = true
pendingNotice.setAttribute('role', 'status')
panel.append(progress, content, pendingNotice)
layout.append(intro, panel)
app.className = 'auth-app'
const shell = element('div', 'auth-shell')
shell.append(header(updateLanguage), layout)
app.append(shell)
updateIntro()

function updateIntro() {
  introTitle.textContent = t('signIn')
  introLead.textContent = t('welcome')
}

function updateLanguage() {
  const bar = header(updateLanguage)
  app.querySelector('header')?.replaceWith(bar)
  updateIntro()
  for (const { label, key } of progressSteps) label.textContent = t(key)
  if (submittedStage) pendingNotice.textContent = t(stageText[submittedStage])
  render({ preserveField: true })
}

function terminal(step: Step) {
  return ['done', 'closed', 'failed', 'unavailable'].includes(step)
}

function nextView(): View {
  if (terminal(state.step)) return state.step
  if (state.step === 'start' && phoneSelected) return 'phone'
  if (state.step === 'pending' && state.stage === 'qr' && qrShown) return 'qr'
  if (state.step === 'pending' && state.stage === 'two_factor' && shownView === 'password') return 'password'
  return state.step
}

const stageText = {
  setup: 'openingSignIn', qr: 'preparingQr', phone: 'requestingCode', code: 'checkingCode',
  two_factor: 'checkingTwoFactor', save: 'savingSignIn', account: 'fetchingAccount',
} as const

const failureText = {
  network: 'failureNetwork', limit: 'failureLimit', api: 'failureApi', phone: 'failurePhone',
  delivery: 'failureDelivery', code: 'failureCode', two_factor: 'failureTwoFactor',
  storage: 'failureStorage', unknown: 'failureUnknown',
} as const

function applyState(next: State) {
  retryAt = next.retryAfterMs !== undefined ? performance.now() + next.retryAfterMs : undefined
  state = next
}

async function request(action: Action, value = '') {
  if (terminal(state.step) && !(state.step === 'failed' && (action === 'retry' || action === 'cancel'))) return
  if (busy) {
    if (action === 'cancel') cancelQueued = true
    return
  }
  if (problem === 'interrupted' && action !== 'poll' && action !== 'cancel' && action !== 'retry') return
  if (action === 'retry' && retryAt !== undefined && performance.now() < retryAt) return
  waiting?.abort()
  waiting = undefined
  const recovery = problem === 'interrupted'
  const sentAt = performance.now()
  busy = true
  problem = undefined
  if (action !== 'poll' || recovery) {
    content.querySelectorAll('button, input').forEach(control => {
      if (control instanceof HTMLInputElement) control.value = ''
      if (control instanceof HTMLInputElement || control instanceof HTMLButtonElement) control.disabled = true
    })
    content.setAttribute('aria-busy', 'true')
    if (action !== 'cancel' && action !== 'retry') {
      submittedStage = action === 'password' ? 'two_factor' : action === 'poll' ? state.stage ?? 'setup' : action
      pendingNotice.textContent = t(stageText[submittedStage])
      pendingNotice.hidden = false
    }
  }
  try {
    if (__BYTE_PREVIEW__) {
      const steps: Record<Action, Step> = { phone: 'code', code: value === '2fa' ? 'password' : 'done', password: 'done', qr: 'qr', poll: 'done', cancel: 'closed', retry: 'start' }
      state = { step: steps[action], qr: action === 'qr' ? 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAGMAAABjAQMAAAC19SzWAAAABlBMVEUAAAD///+l2Z/dAAAAAnRSTlP//8i138cAAAAJcEhZcwAACxIAAAsSAdLdfvwAAADrSURBVDiNzdSxjQMhEAXQQQSE1wASbZDREjRgoIJtiYw2LG0DkG2APDfrs2Unu4McWEfEC5A+zBeA7wv+sRpArLgUEJw6josbotKGU9FhQ6wQJnRxcpkV/MwIRyz6Ldmh6H6h6vC67aFo9Q2X1wseqik6YZIakdearGzqkeVEWPbU3mrB6WZlUuDtX5ZTqWugo3VCTiYY/pHlTH2jOaxYroLTbQ+Oya6ZU6/UQdPAdE73OciMcuFEs90frGrBifriHdXKZFbU6zL8M9m5Yhli03FCoa7N6sCKslhsziyc7r02uWDm9O2f6DP9AtYmuPM2iv7uAAAAAElFTkSuQmCC' : undefined }
    } else {
      applyState(await api<State>('/api/auth/step', { action, value }, sessionBearer))
      if (action === 'phone') performance.measure('Byte phone submit to local response', { start: sentAt, end: performance.now() })
    }
  } catch (error) {
    if (error instanceof HttpError && (error.status === 403 || error.status === 410)) state = { step: 'unavailable' }
    else if (error instanceof HttpError && error.status === 400) problem = 'invalid'
    else problem = 'interrupted'
  } finally {
    busy = false
    submittedStage = undefined
    pendingNotice.hidden = true
    content.removeAttribute('aria-busy')
  }
  if (action === 'retry' && state.step === 'start') {
    phoneSelected = false
    qrShown = false
  }
  if (cancelQueued) {
    cancelQueued = false
    if (state.step !== 'done' && state.step !== 'closed') {
      void request('cancel')
      return
    }
  }
  if (state.step === 'qr') qrShown = true
  render({ focus: !app.querySelector('header')?.contains(document.activeElement) })
}

async function observe() {
  if (__BYTE_PREVIEW__ || waiting || busy || problem || (state.step !== 'pending' && state.step !== 'qr')) return
  const controller = new AbortController()
  waiting = controller
  const started = performance.now()
  try {
    const next = await api<State>('/api/auth/step', { action: 'poll', value: '', after: state.revision }, sessionBearer, controller.signal)
    if (controller.signal.aborted) return
    if (next.revision === state.revision && next.step === state.step && next.qr === state.qr && next.qrExpiresAtMs === state.qrExpiresAtMs && next.stage === state.stage) return
    applyState(next)
    performance.measure('Byte sign-in state notification', { start: started, end: performance.now() })
    if (state.step === 'qr') qrShown = true
    if (shownView === 'qr' && nextView() === 'qr') updateClock()
    else render({ focus: !app.querySelector('header')?.contains(document.activeElement) })
  } catch (error) {
    if (controller.signal.aborted) return
    if (error instanceof HttpError && (error.status === 403 || error.status === 410)) state = { step: 'unavailable' }
    else problem = 'interrupted'
    render()
  } finally {
    if (waiting === controller) {
      waiting = undefined
      void observe()
    }
  }
}

function updateQr(valid: boolean) {
  const image = content.querySelector('img')!
  const waiting = content.querySelector<HTMLElement>('.qr-wait')!
  const qr = valid && state.qr?.startsWith('data:image/png;base64,') ? state.qr : undefined
  image.hidden = !qr
  if (!qr) image.removeAttribute('src')
  else if (image.getAttribute('src') !== qr) image.src = qr
  waiting.hidden = Boolean(qr)
}

function clock(label: Parameters<typeof t>[0], className: string) {
  const row = element('p', `auth-clock ${className}`, t(label))
  const digits = element('span', 'clock-digits')
  digits.setAttribute('role', 'timer')
  digits.setAttribute('aria-label', t(label))
  row.append(digits)
  return row
}

function updateClock() {
  clearTimeout(clockTimer)
  let remaining = 0
  let row: HTMLElement | null = null
  if (shownView === 'qr') {
    const expires = state.qrExpiresAtMs
    remaining = expires === undefined ? 0 : expires - Date.now()
    row = content.querySelector('.qr-clock')
    if (row) row.hidden = remaining <= 0 || !state.qr
    updateQr(expires === undefined || remaining > 0)
  } else if (shownView === 'failed' && retryAt !== undefined) {
    remaining = retryAt - performance.now()
    row = content.querySelector('.retry-clock')
    const retry = content.querySelector<HTMLButtonElement>('.recovery')
    if (retry) retry.disabled = busy || remaining > 0
  }
  const digits = row?.querySelector('.clock-digits')
  if (!digits) return
  const seconds = Math.max(0, Math.ceil(remaining / 1000))
  digits.textContent = [Math.floor(seconds / 60), seconds % 60].map(value => String(value).padStart(2, '0')).join(':')
  if (seconds > 0) clockTimer = window.setTimeout(updateClock, Math.max(1, Math.ceil(remaining - (seconds - 1) * 1000)))
}

document.addEventListener('visibilitychange', () => { if (!document.hidden) updateClock() })

function passwordHint(text: string) {
  const hint = element('details', 'auth-hint')
  const summary = element('summary', '', t('passwordHint'))
  const body = element('p', 'hint', text)
  summary.append(icon('chevron'))
  hint.append(summary, body)
  let motion: Animation | undefined
  summary.addEventListener('click', event => {
    if (reducedMotion.matches) return
    event.preventDefault()
    const opening = !hint.open || hint.classList.contains('closing')
    const currentHeight = hint.open ? body.getBoundingClientRect().height : 0
    const currentOpacity = hint.open ? getComputedStyle(body).opacity : '0'
    motion?.cancel()
    hint.open = true
    hint.classList.toggle('closing', !opening)
    const height = opening ? body.getBoundingClientRect().height : 0
    motion = body.animate([
      { height: `${currentHeight}px`, opacity: currentOpacity },
      { height: `${height}px`, opacity: opening ? 1 : 0 },
    ], { duration: 200, easing: 'ease-out' })
    motion.onfinish = () => {
      hint.open = opening
      hint.classList.remove('closing')
    }
  })
  return hint
}

function field(view: 'phone' | 'code' | 'password', existing?: HTMLInputElement) {
  if (__BYTE_PREVIEW__) {
    if (view === 'password') content.append(passwordHint(demo('sampleHint')))
    content.append(button(demo(view === 'phone' ? 'simulatePhone' : view === 'code' ? 'simulateCode' : 'simulateTwoFactor'), () => void request(view), 'primary'))
    if (view === 'code') content.append(button(demo('simulateProtectedCode'), () => void request('code', '2fa'), 'text-button'))
    return
  }
  const form = element('form')
  const input = existing ?? element('input')
  input.type = view === 'phone' ? 'tel' : view === 'password' ? 'password' : 'text'
  input.inputMode = view === 'code' ? 'numeric' : 'text'
  input.autocomplete = view === 'phone' ? 'tel' : view === 'code' ? 'one-time-code' : 'current-password'
  input.required = true
  input.maxLength = view === 'password' ? 256 : 16
  input.disabled = busy || state.step === 'pending' || problem === 'interrupted'
  input.removeAttribute('aria-invalid')
  input.removeAttribute('aria-describedby')
  const submit = element('button', 'primary', t(view === 'phone' ? 'sendCode' : 'confirm'))
  submit.disabled = input.disabled
  form.addEventListener('submit', event => { event.preventDefault(); void request(view, input.value) })
  if (view === 'password') {
    input.setAttribute('aria-label', t('passwordField'))
    const row = element('div', 'auth-password')
    const reveal = button('', () => {
      const visible = input.type === 'password'
      const start = input.selectionStart
      const end = input.selectionEnd
      const direction = input.selectionDirection
      input.type = visible ? 'text' : 'password'
      if (start !== null && end !== null) input.setSelectionRange(start, end, direction ?? 'none')
      reveal.setAttribute('aria-label', t(visible ? 'hidePassphrase' : 'showPassphrase'))
      reveal.setAttribute('aria-pressed', String(visible))
      eye.getAnimations().forEach(animation => animation.cancel())
      slash.getAnimations().forEach(animation => animation.cancel())
      if (!reducedMotion.matches) {
        eye.animate([{ transform: 'scaleY(1)' }, { transform: 'scaleY(.28)', offset: .46 }, { transform: 'scaleY(1)' }], { duration: 190, easing: 'ease-out' })
        slash.animate({ strokeDashoffset: visible ? [1, 0] : [0, 1] }, { duration: 160, easing: 'ease-out' })
      }
    }, 'auth-reveal')
    const eye = icon('eye')
    const slash = icon('eyeSlash')
    slash.classList.add('auth-eye-slash')
    slash.querySelector('path')?.setAttribute('pathLength', '1')
    reveal.setAttribute('aria-label', t('showPassphrase'))
    reveal.setAttribute('aria-pressed', 'false')
    reveal.append(eye, slash)
    reveal.disabled = input.disabled
    reveal.addEventListener('pointerdown', event => { if (document.activeElement === input) event.preventDefault() })
    row.append(input, reveal)
    form.append(row)
    if (state.hint) form.append(passwordHint(state.hint))
  } else {
    const label = element('label', '', t(view === 'phone' ? 'phoneNumber' : 'code'))
    label.append(input)
    form.append(label)
  }
  if (view === 'phone') {
    const note = element('p', 'hint', t('phoneHelp'))
    note.id = 'auth-field-hint'
    input.setAttribute('aria-describedby', note.id)
    form.append(note)
  }
  const fieldError = problem ?? (state.failure === 'wrong_password' ? 'wrongPassphrase' : undefined)
  if (fieldError) {
    const message = errorNote(fieldError)
    message.id = 'auth-field-error'
    if (fieldError !== 'interrupted') input.setAttribute('aria-invalid', 'true')
    input.setAttribute('aria-describedby', [input.getAttribute('aria-describedby'), message.id].filter(Boolean).join(' '))
    form.append(message)
  }
  form.append(submit)
  content.append(form)
}

function errorNote(issue: Problem | 'wrongPassphrase') {
  const message = element('div', 'auth-error error')
  message.setAttribute('role', 'alert')
  message.append(icon('alert'), element('p', 'hint', t(issue)))
  return message
}

const stepTitles = {
  start: 'openingSignIn', phone: 'phoneNumber', code: 'code', 'password': 'twoFactor', qr: 'qr',
  pending: 'openingSignIn', done: 'connected', closed: 'cancelled', failed: 'failed', unavailable: 'unavailableSignIn',
} as const

function render(options?: { focus?: boolean; preserveField?: boolean }) {
  const view = nextView()
  const previous = shownView
  const moving = previous !== undefined && view !== previous && !reducedMotion.matches
  const oldHeight = moving ? panel.getBoundingClientRect().height : 0
  if (view !== previous) {
    heightAnimation?.cancel()
    content.getAnimations().forEach(animation => animation.cancel())
  }
  shownView = view
  const ended = terminal(state.step)
  if (ended && view !== 'failed') sessionBearer = ''
  if (ended) pendingNotice.hidden = true
  const active = view === 'done' ? 2 : ended ? -1 : state.step === 'start' ? 0 : 1
  if (active !== activeProgress) {
    progress.hidden = active === -1
    progress.classList.toggle('has-progress-motion', activeProgress !== -1 && active !== -1)
    for (const [index, { item }] of progressSteps.entries()) {
      item.classList.toggle('complete', index < active)
      if (index === active) item.setAttribute('aria-current', 'step')
      else item.removeAttribute('aria-current')
    }
    activeProgress = active
  }

  const existing = options?.preserveField && previous === view ? content.querySelector('input') ?? undefined : undefined
  content.replaceChildren()
  const heading = element('h2', '', t(view === 'pending' && state.stage ? stageText[state.stage] : stepTitles[view]))
  heading.tabIndex = -1
  if (ended) {
    const status = element('div', 'auth-status')
    status.setAttribute('role', 'status')
    if (view === 'done') {
      const badge = element('span', 'auth-success')
      const check = icon('check')
      const path = check.querySelector('path')!
      path.setAttribute('pathLength', '1')
      badge.append(check)
      status.append(badge)
      if (moving) {
        badge.animate([
          { transform: 'scale(.86)' },
          { transform: 'scale(1.05)', offset: .62 },
          { transform: 'none' },
        ], { duration: 340, easing: 'ease-out' })
        path.animate({ strokeDashoffset: [1, 0] }, { duration: 250, delay: 55, easing: 'ease-out', fill: 'backwards' })
      }
    } else {
      status.append(icon(view === 'closed' ? 'close' : 'alert'))
    }
    status.append(heading)
    content.append(status)
    if (view === 'failed') {
      const reason = state.failure && Object.hasOwn(failureText, state.failure)
        ? failureText[state.failure as keyof typeof failureText] : failureText.unknown
      const detail = element('div', 'auth-error error')
      detail.append(element('p', 'hint', t(reason)))
      content.append(detail)
      if (state.stage) content.append(element('p', 'hint', `${t('failureStage')}: ${t(stageText[state.stage])}`))
    }
    if (view === 'failed' && online) {
      if (retryAt !== undefined) content.append(clock('telegramWait', 'retry-clock'))
      content.append(button(t('retry'), () => void request('retry'), 'primary recovery'))
    } else if (view !== 'done') {
      const restart = element('p', 'hint', `${t('restartSignIn')} `)
      restart.append(element('code', '', 'byte login --web'))
      content.append(restart)
    }
  } else if (view !== 'start' || !online) {
    content.append(heading)
  }
  if (view === 'start' && online) {
    const actions = element('div', 'auth-methods')
    const qr = button('', () => void request('qr'), 'primary')
    qr.append(icon('qr'), element('span', '', t('qr')))
    const phone = button('', () => { phoneSelected = true; render({ focus: true }) }, 'primary')
    phone.append(icon('phone'), element('span', '', t('phone')))
    qr.disabled = phone.disabled = busy || problem === 'interrupted'
    actions.append(qr, phone)
    content.append(actions)
  } else if (view === 'qr') {
    const area = element('div', 'qr')
    const frame = element('div', 'qr-frame')
    const image = element('img')
    image.alt = t('qrImage')
    const waiting = element('p', 'qr-wait hint', t('preparingQr'))
    waiting.setAttribute('role', 'status')
    frame.append(image, waiting)
    area.append(frame, element('p', '', __BYTE_PREVIEW__ ? demo('sampleSignIn') : t('scan')))
    if (!__BYTE_PREVIEW__) {
      const slot = element('div', 'qr-clock-slot')
      slot.append(clock('qrRefreshIn', 'qr-clock'))
      area.append(slot)
    }
    if (__BYTE_PREVIEW__) area.append(button(demo('simulateScan'), () => void request('poll'), 'primary'))
    content.append(area)
  } else if (view === 'phone' || view === 'code' || view === 'password') {
    field(view, existing)
    if (state.step === 'pending') {
      const notice = element('p', 'hint', t('checkingTwoFactor'))
      notice.setAttribute('role', 'status')
      content.append(notice)
    }
  } else if (view === 'pending') {
    heading.setAttribute('role', 'status')
  }
  const isField = view === 'phone' || view === 'code' || view === 'password'
  if (problem && (!ended || view === 'failed') && (!isField || __BYTE_PREVIEW__)) content.append(errorNote(problem))
  if (problem === 'interrupted' && !ended) {
    const retry = button(t('checkStep'), () => void request('poll'), 'primary recovery')
    retry.disabled = busy
    content.append(retry)
  }
  if (view === 'phone' && problem !== 'interrupted') {
    const back = button(t('back'), () => {
      phoneSelected = false
      problem = undefined
      render()
      content.querySelector<HTMLElement>('.auth-methods button:last-child')?.focus({ preventScroll: true })
    }, 'text-button')
    back.disabled = busy
    content.append(back)
  } else if (online && (!ended || view === 'failed')) {
    const cancel = button(t('cancel'), () => void request('cancel'), 'text-button')
    cancel.disabled = content.hasAttribute('aria-busy')
    content.append(cancel)
  }
  updateClock()
  if (options?.focus) (content.querySelector<HTMLElement>('.recovery:not(:disabled), input:not(:disabled), .auth-methods button:not(:disabled)') ?? heading).focus({ preventScroll: true })
  if (moving) {
    const height = panel.getBoundingClientRect().height
    if (Math.abs(height - oldHeight) >= 1) {
      heightAnimation = panel.animate({ height: [`${oldHeight}px`, `${height}px`] }, { duration: 230, easing: 'ease-out' })
    }
    if (view === 'password') {
      heading.animate({ opacity: [0, 1], transform: ['translateY(4px)', 'none'] }, { duration: 180, easing: 'ease-out' })
      content.querySelector('.auth-reveal')?.animate({ opacity: [0, 1], transform: ['translateX(4px)', 'none'] }, { duration: 200, easing: 'ease-out' })
    } else if (view !== 'done' && previous !== 'password') {
      content.animate({ opacity: [0, 1], transform: ['translateY(5px)', 'none'] }, { duration: 180, easing: 'ease-out' })
    }
  }
  void observe()
}

async function start() {
  if (__BYTE_PREVIEW__) {
    online = true
  } else {
    const launch = location.hash.slice(1)
    history.replaceState(null, '', location.pathname)
    if (!launch) { state = { step: 'unavailable' }; render(); return }
    render()
    try {
      const session = await api<{ token: string }>('/api/auth/start', { launch })
      sessionBearer = session.token
      online = true
    } catch (error) {
      if (error instanceof HttpError && (error.status === 403 || error.status === 410)) state = { step: 'unavailable' }
      else state = { step: 'failed', stage: 'setup', failure: error instanceof HttpError ? 'unknown' : 'network' }
    }
  }
  render()
}

void start()
if (!reducedMotion.matches) {
  intro.animate({ opacity: [0, 1], transform: ['translateY(5px)', 'none'] }, { duration: 220, easing: 'ease-out' })
  panel.animate({ opacity: [0, 1] }, { duration: 200, easing: 'ease-out' })
}

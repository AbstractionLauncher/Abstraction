'use strict'

const api = window.Abstraction
const byId = id => document.getElementById(id)
const form = byId('loginForm')
const login = byId('login')
const password = byId('password')
const remember = byId('remember')
const submit = byId('submit')
const reveal = byId('reveal')
const error = byId('loginError')
let view
let attempt = 0

function saveLogin(name) {
  try {
    if (name) localStorage.setItem('login', name)
    else localStorage.removeItem('login')
  } catch {}
}

try {
  login.value = localStorage.getItem('login') || ''
  remember.checked = Boolean(login.value)
} catch {}

remember.onchange = () => {
  if (!remember.checked) saveLogin('')
}

function showPassword(show) {
  password.type = show ? 'text' : 'password'
  reveal.setAttribute('aria-pressed', String(show))
  reveal.setAttribute('aria-label', show ? 'Скрыть пароль' : 'Показать пароль')
}

reveal.onclick = () => {
  showPassword(password.type === 'password')
  password.focus()
}

async function health() {
  const button = byId('health')
  button.disabled = true
  try {
    const data = await api.server.health()
    byId('connection').textContent = 'Сервер доступен'
    button.dataset.status = 'ok'
    byId('build').textContent = 'Abstraction  ·  ' + data.version
  } catch {
    byId('connection').textContent = 'Нет связи с сервером'
    button.dataset.status = 'error'
  } finally {
    button.disabled = false
  }
}

function focusLogin() {
  if (login.value) password.focus()
  else login.focus()
}

function pending(busy) {
  submit.disabled = login.disabled = password.disabled = reveal.disabled = remember.disabled = busy
  submit.querySelector('span').textContent = busy ? 'Входим…' : 'Войти'
}

async function libraryHtml(signal) {
  const response = await fetch('/app/private/library.html', {cache: 'no-store', redirect: 'error', signal})
  if (!response.ok) throw new Error('HTTP ' + response.status)
  return response.text()
}

async function openLibrary(user) {
  view?.abort()
  view = new AbortController()
  const {signal} = view
  const link = document.createElement('link')
  link.rel = 'stylesheet'
  link.href = '/app/private/library.css'
  const styles = new Promise((resolve, reject) => {
    link.onload = resolve
    link.onerror = reject
    document.head.append(link)
  })

  function failed() {
    if (signal.aborted) return
    api.auth.logout().catch(() => {})
    error.textContent = 'Не удалось загрузить интерфейс. Войдите снова.'
  }

  const timeout = setTimeout(failed, 12000)
  signal.addEventListener('abort', () => {
    clearTimeout(timeout)
    link.remove()
  }, {once: true})
  try {
    const script = '/app/private/library.js' + (attempt ? '?attempt=' + attempt : '')
    attempt++
    const [html, {mount}] = await Promise.all([libraryHtml(signal), import(script), styles])
    if (signal.aborted || api.auth.current !== user) return
    mount(html, signal)
    if (!signal.aborted) form.hidden = true
  } catch {
    failed()
  } finally {
    clearTimeout(timeout)
  }
}

function onAuth({user, reason}) {
  password.value = ''
  if (user) {
    login.value = login.value.trim()
    saveLogin(remember.checked ? login.value : '')
    openLibrary(user)
    return
  }
  view?.abort()
  view = null
  form.hidden = false
  pending(false)
  showPassword(false)
  if (!remember.checked) login.value = ''
  error.textContent = reason === 'expired' ? 'Сессия истекла. Войдите снова.' : ''
  focusLogin()
}

form.onsubmit = async event => {
  event.preventDefault()
  if (submit.disabled || api.auth.current) return
  const user = login.value.trim()
  if (!user) {
    error.textContent = 'Введите логин.'
    login.focus()
    return
  }
  if (new TextEncoder().encode(password.value).length > 72) {
    error.textContent = 'Слишком длинный пароль для bcrypt. Лимит — 72 байта.'
    return
  }
  showPassword(false)
  error.textContent = ''
  pending(true)
  try {
    await api.auth.login(user, password.value)
  } catch ({status}) {
    error.textContent = status === 401 ? 'Неверный логин или пароль.' :
      status === 429 ? 'Слишком много попыток. Попробуйте через минуту.' :
      status === 503 ? 'Вход временно недоступен. Попробуйте позже.' :
      'Не удалось подключиться к серверу.'
    password.value = ''
    health()
    pending(false)
    password.focus()
  }
}

if (api) {
  api.on('auth', onAuth)
  byId('health').onclick = health
  health()
  setInterval(health, 30000)
  focusLogin()
} else {
  submit.disabled = true
  byId('connection').textContent = 'Ошибка загрузки'
  error.textContent = 'Не удалось загрузить лаунчер. Перезапустите приложение.'
}

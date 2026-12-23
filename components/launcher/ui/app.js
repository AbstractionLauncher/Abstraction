'use strict'

const byId = id => document.getElementById(id)
const form = byId('loginForm')
const login = byId('login')
const password = byId('password')
const remember = byId('remember')
const submit = byId('submit')
const reveal = byId('reveal')
const library = byId('library')
const select = byId('profile')
const dialog = byId('manifest')
const rows = byId('rows')
const filter = byId('filter')
const memory = byId('memoryRange')
const play = byId('play')
const refresh = byId('refresh')
const bridge = window.abstraction || window.chrome?.webview
const stages = {
  checking: 'Проверка файлов', download: 'Загрузка файлов', java: 'Подготовка Java',
  prepare: 'Подготовка игры', running: 'Игра запущена'
}
let session
let expiration
let profiles = []
let files = []
let ready = false
let refreshing = false
let launch = null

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

async function request(path, options = {}) {
  const response = await fetch(path, {
    cache: 'no-store', credentials: 'omit', redirect: 'error',
    signal: AbortSignal.timeout(12000), ...options
  })
  if (!response.ok) throw response.status
  if (response.status !== 204) return response.json()
}

async function health() {
  const button = byId('health')
  button.disabled = true
  try {
    const data = await request('/health')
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

function logOut(reason = '') {
  const current = session
  session = null
  if (launch) launch.detached = true
  refreshing = false
  resetProgress()
  notice('')
  clearTimeout(expiration)
  dialog.close()
  profiles = []
  files = []
  select.replaceChildren()
  rows.replaceChildren()
  for (const id of ['player','worldName','description','version','loader','java','memory','address','summary','fileTitle']) {
    byId(id).textContent = ''
  }
  library.hidden = byId('details').hidden = byId('world').hidden = true
  form.hidden = false
  showPassword(false)
  password.value = ''
  if (!remember.checked) login.value = ''
  byId('loginError').textContent = reason
  if (current) {
    request('/api/v1/auth/logout', {method: 'POST', headers: authHeaders(current), keepalive: true}).catch(() => {})
  }
  if (login.value) password.focus()
  else login.focus()
}

function authHeaders(current) {
  return {Authorization: 'Bearer ' + current.token}
}

async function authorized(path, current) {
  try {
    const result = await request('/api/v1/' + path, {headers: authHeaders(current)})
    if (session !== current) throw new Error('expired')
    return result
  } catch (error) {
    if (session === current && error === 401) logOut('Сессия истекла. Войдите снова.')
    throw error
  }
}

function memoryKey() {
  return 'abstraction.memory.' + select.value
}

function showMemory() {
  const value = memory.value + ' МБ'
  byId('memory').textContent = value
  memory.setAttribute('aria-valuetext', value)
}

function configureMemory({min_ram: min, max_ram: max}) {
  const range = max - min
  memory.min = min
  memory.max = max
  memory.step = [256, 128, 64, 32, 16, 8, 4, 2].find(n => range >= 4 * n && range % n === 0) || 1
  let saved
  try { saved = Number(localStorage.getItem(memoryKey())) } catch {}
  memory.value = Number.isSafeInteger(saved) && saved > 0 ? saved : 4096
  memory.hidden = byId('bounds').hidden = min === max
  byId('minimum').textContent = min + ' МБ'
  byId('maximum').textContent = max + ' МБ'
  showMemory()
}

memory.oninput = () => {
  showMemory()
  try { localStorage.setItem(memoryKey(), memory.value) } catch {}
}

function controls() {
  const busy = launch !== null
  const active = busy && !launch.detached
  const running = launch?.stage === 'running'
  select.disabled = active
  refresh.disabled = refreshing || active
  play.disabled = !session || !ready || refreshing || busy || !select.value
  play.dataset.state = running ? 'running' : busy ? 'busy' : 'idle'
  play.querySelector('span').textContent = running ? 'В игре' : busy ? 'Запуск…' : 'Играть'
  byId('progress').hidden = !active
  byId('memorySettings').hidden = active
}

function notice(text, error = false) {
  const element = byId('launchNotice')
  element.textContent = text
  element.classList.toggle('error', error)
}

function resetProgress() {
  for (const id of ['stage', 'percent', 'amount', 'transfer', 'gameMessage']) byId(id).textContent = ''
  byId('gameMessage').removeAttribute('title')
  byId('bar').removeAttribute('value')
}

function duration(seconds) {
  const n = Math.ceil(seconds)
  const pad = x => String(x).padStart(2, '0')
  return (n >= 3600 ? Math.floor(n / 3600) + ':' : '') + pad(Math.floor(n / 60) % 60) + ':' + pad(n % 60)
}

function showProgress({stage, message, current, total, speed, eta}) {
  const title = stages[stage]
  if (byId('stage').textContent !== title) byId('stage').textContent = title
  const detail = message && message !== title ? message : ''
  byId('gameMessage').textContent = detail
  byId('gameMessage').title = detail
  byId('progress').dataset.stage = stage
  if (stage === 'running') return

  const count = stage === 'checking'
  const known = Number.isFinite(total) && total > 0
  const value = Number.isFinite(current) && current >= 0 ? current : 0
  const rate = Number.isFinite(speed) && speed > 0
  const format = n => count ? n.toLocaleString('ru') : size(n)
  const bar = byId('bar')
  if (known) {
    bar.max = total
    bar.value = value
    byId('percent').textContent = Math.floor(bar.position * 100) + '%'
  } else {
    bar.removeAttribute('value')
    byId('percent').textContent = ''
  }
  byId('amount').textContent = known || value
    ? (count ? 'Файлы ' : '') + format(value) + (known ? ' из ' + format(total) : '') : ''
  if (eta == null && !count && known && rate) eta = (total - value) / speed
  const time = Number.isFinite(eta) && eta >= 0 ? 'ещё ' + duration(eta) : ''
  byId('transfer').textContent = [rate ? size(speed) + '/с' : '', time].filter(Boolean).join(' · ')
}

function handleMessage({data}) {
  if (data?.type === 'ready' && data.version === 1) {
    ready = true
    byId('clientHint').hidden = true
    controls()
    return
  }
  if (!launch || data?.type !== 'game') return
  const {stage, message} = data
  if (stage === 'error' || stage === 'done') {
    if (!launch.detached) {
      const error = stage === 'error'
      notice(message || (error ? 'Не удалось запустить игру.' : 'Игра завершена.'), error)
    }
    launch = null
    resetProgress()
  } else if (Object.hasOwn(stages, stage)) {
    const changed = launch.stage !== stage
    launch.stage = stage
    if (changed) resetProgress()
    if (!launch.detached) showProgress(data)
    if (!changed) return
  }
  controls()
}

play.onclick = () => {
  if (play.disabled || launch || !ready || !session || !select.value) return
  launch = {stage: 'prepare', detached: false}
  notice('')
  showProgress(launch)
  controls()
  try {
    bridge.postMessage({type: 'play', profile: select.value, token: session.token, memory: memory.valueAsNumber})
  } catch {
    launch = null
    resetProgress()
    notice('Не удалось передать команду. Перезапустите лаунчер.', true)
    controls()
  }
}

function connectLauncher() {
  if (!bridge) {
    byId('clientHint').hidden = false
    return
  }
  try {
    bridge.addEventListener('message', handleMessage)
    bridge.postMessage({type: 'probe'})
    setTimeout(() => { byId('clientHint').hidden = ready }, 1200)
  } catch {
    byId('clientHint').hidden = false
  }
}

function displayProfile() {
  const profile = profiles[select.selectedIndex]
  if (!profile) return
  const p = profile.profile
  byId('worldName').textContent = p.name
  byId('description').textContent = p.description || ''
  byId('version').textContent = p.version
  const names = {neoforge:'NeoForge', forge:'Forge', fabric:'Fabric', quilt:'Quilt', vanilla:'Vanilla'}
  byId('loader').textContent = [names[p.loader] || p.loader, p.loader_version].filter(Boolean).join(' ')
  byId('java').textContent = profile.java.version
  configureMemory(profile.java)
  notice('')
  const host = profile.server.address
  byId('address').textContent = (host.includes(':') ? '[' + host + ']' : host) + ':' + profile.server.port
  byId('details').hidden = byId('world').hidden = false
  controls()
}

async function loadProfiles() {
  const current = session
  if (!current || refreshing || (launch && !launch.detached)) return
  refreshing = true
  controls()
  byId('libraryError').textContent = ''
  try {
    const result = await authorized('profiles', current)
    if (session !== current) return
    const id = select.value
    profiles = result.profiles
    select.replaceChildren(...profiles.map(p => new Option(p.profile.name, p.id)))
    if (profiles.some(p => p.id === id)) select.value = id
    if (profiles.length) displayProfile()
    else {
      byId('world').hidden = byId('details').hidden = true
      byId('libraryError').textContent = 'Пока нет опубликованных сборок.'
    }
  } catch {
    if (session === current) byId('libraryError').textContent = 'Не удалось получить сборки. Обновите список.'
  } finally {
    if (session === current) {
      refreshing = false
      controls()
    }
  }
}

form.onsubmit = async event => {
  event.preventDefault()
  if (submit.disabled || session) return
  const user = login.value.trim()
  const error = byId('loginError')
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
  submit.disabled = login.disabled = password.disabled = reveal.disabled = true
  submit.querySelector('span').textContent = 'Входим…'
  try {
    const result = await request('/api/v1/auth/login', {
      method: 'POST', headers: {'Content-Type':'application/json'},
      body: JSON.stringify({login:user,password:password.value})
    })
    if (!result.token || !result.login || !result.expires_in) throw 503
    saveLogin(remember.checked ? user : '')
    password.value = ''
    session = {token: result.token}
    expiration = setTimeout(() => logOut('Сессия истекла. Войдите снова.'), result.expires_in * 1000)
    byId('player').textContent = result.login
    form.hidden = true
    library.hidden = false
    loadProfiles()
  } catch (status) {
    error.textContent = status === 401 ? 'Неверный логин или пароль.' :
      status === 429 ? 'Слишком много попыток. Попробуйте через минуту.' :
      status === 503 ? 'Вход временно недоступен. Попробуйте позже.' :
      'Не удалось подключиться к серверу.'
    password.value = ''
    health()
  } finally {
    submit.disabled = login.disabled = password.disabled = reveal.disabled = false
    submit.querySelector('span').textContent = 'Войти'
    if (!session) password.focus()
  }
}

const quantity = new Intl.NumberFormat('ru', {maximumFractionDigits: 1})
function size(n) {
  const i = n < 1024 ? 0 : Math.min(3, Math.floor(Math.log(n) / Math.log(1024)))
  return quantity.format(n / 1024 ** i) + ' ' + ['Б','КБ','МБ','ГБ'][i]
}

function renderFiles() {
  const query = filter.value.trim().toLowerCase()
  const matches = files.filter(f => f.path.toLowerCase().includes(query))
  byId('summary').textContent = 'Файлов ' + matches.length.toLocaleString('ru') + '  ·  ' +
    size(matches.reduce((n, file) => n + file.size, 0))
  const list = document.createDocumentFragment()
  for (const file of matches) {
    const row = document.createElement('p')
    row.textContent = file.path
    row.title = 'SHA-256  ' + file.sha256
    const bytes = document.createElement('span')
    bytes.textContent = size(file.size)
    row.append(bytes)
    list.append(row)
  }
  rows.replaceChildren(list)
  rows.scrollTop = 0
}

byId('files').onclick = async () => {
  const current = session
  const profile = profiles[select.selectedIndex]
  filter.value = ''
  filter.disabled = true
  byId('fileTitle').textContent = profile.profile.name
  byId('summary').textContent = 'Загрузка списка файлов…'
  rows.replaceChildren()
  dialog.showModal()
  try {
    const result = await authorized('profiles/' + encodeURIComponent(profile.id) + '/manifest', current)
    if (current !== session || !dialog.open || select.value !== profile.id) return
    files = result.files
    filter.disabled = false
    renderFiles()
    filter.focus()
  } catch {
    if (current === session) byId('summary').textContent = 'Не удалось загрузить список файлов.'
  }
}

filter.oninput = renderFiles
dialog.onclose = () => {
  files = []
  rows.replaceChildren()
}
byId('closeFiles').onclick = () => dialog.close()
byId('copyAddress').onclick = async () => {
  const button = byId('copyAddress')
  try {
    await navigator.clipboard.writeText(byId('address').textContent)
    button.textContent = '✓'
  } catch {
    button.textContent = '!'
  }
  setTimeout(() => {
    button.innerHTML = '<svg><use href="#copy"/></svg>'
  }, 1400)
}
byId('refresh').onclick = loadProfiles
byId('logout').onclick = () => logOut()
select.onchange = displayProfile
byId('health').onclick = health
window.addEventListener('pagehide', () => { if (session) logOut() })
connectLauncher()
health()
setInterval(health, 30000)

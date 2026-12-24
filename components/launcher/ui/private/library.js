const api = window.Abstraction
const byId = id => document.getElementById(id)
const stages = {
  checking: 'Проверка файлов', download: 'Загрузка файлов', java: 'Подготовка Java',
  prepare: 'Подготовка игры', running: 'Игра запущена'
}

const quantity = new Intl.NumberFormat('ru', {maximumFractionDigits: 1})
function size(n) {
  const i = n < 1024 ? 0 : Math.min(3, Math.floor(Math.log(n) / Math.log(1024)))
  return quantity.format(n / 1024 ** i) + ' ' + ['Б','КБ','МБ','ГБ'][i]
}

function showMemory(memory, value) {
  if ((value - memory.min) % memory.step) memory.step = 1
  memory.value = value
  const label = value + ' МБ'
  byId('memory').textContent = label
  memory.setAttribute('aria-valuetext', label)
}

function configureMemory(id, {min, max}) {
  const memory = byId('memoryRange')
  const range = max - min
  memory.min = min
  memory.max = max
  memory.step = [256, 128, 64, 32, 16, 8, 4, 2].find(n => range >= 4 * n && range % n === 0) || 1
  memory.hidden = byId('bounds').hidden = min === max
  byId('minimum').textContent = min + ' МБ'
  byId('maximum').textContent = max + ' МБ'
  showMemory(memory, api.settings.memory(id))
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
  delete byId('progress').dataset.stage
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

export function mount(html, signal) {
  const template = document.createElement('template')
  template.innerHTML = html
  const world = template.content.getElementById('world')
  const library = template.content.getElementById('library')
  const dialog = template.content.getElementById('manifest')
  if (!world || !library || !dialog) throw new Error('Invalid library template')

  let renderedProfiles
  let refreshing = false
  let supported = false
  let files = []
  let manifestRequest = 0
  let copied
  signal.addEventListener('abort', () => {
    clearTimeout(copied)
    files = []
    dialog.close()
    library.remove()
    world.remove()
  }, {once: true})

  byId('health').before(world)
  byId('loginForm').after(library)
  byId('player').textContent = api.auth.current.login
  const select = byId('profile')
  const rows = byId('rows')
  const filter = byId('filter')
  const memory = byId('memoryRange')
  const play = byId('play')
  const refresh = byId('refresh')

  function controls() {
    const {ready, busy, state} = api.game
    const active = busy && state.stage !== 'idle'
    const running = active && state.stage === 'running'
    select.disabled = refresh.disabled = refreshing || active
    byId('files').disabled = refreshing
    play.disabled = !ready || refreshing || busy || !select.value || !supported
    play.dataset.state = running ? 'running' : busy ? 'busy' : 'idle'
    play.querySelector('span').textContent = running ? 'В игре' : active ? 'Запуск…' : busy ? 'Занято' : 'Играть'
    byId('progress').hidden = !active
    byId('memorySettings').hidden = active || !supported
    byId('clientHint').hidden = ready
  }

  function gameChanged(data) {
    const {stage, message} = data
    if (stage === 'error' || stage === 'done') {
      const error = stage === 'error'
      notice(message || (error ? 'Не удалось запустить игру.' : 'Игра завершена.'), error)
      resetProgress()
    } else if (Object.hasOwn(stages, stage)) {
      const changed = byId('progress').dataset.stage !== stage
      if (changed) resetProgress()
      showProgress(data)
      if (!changed) return
    }
    controls()
  }

  function displayProfile(profile) {
    if (dialog.open) dialog.close()
    if (renderedProfiles !== api.profiles.items) {
      renderedProfiles = api.profiles.items
      select.replaceChildren(...renderedProfiles.map(p => new Option(p.profile.name, p.id)))
      byId('libraryError').textContent = ''
    }
    if (!profile) {
      supported = false
      world.hidden = byId('details').hidden = true
      byId('libraryError').textContent = 'Пока нет опубликованных сборок.'
      return
    }

    select.value = profile.id
    const p = profile.profile
    byId('worldName').textContent = p.name
    byId('description').textContent = p.description || ''
    byId('version').textContent = p.version
    const names = {neoforge:'NeoForge', forge:'Forge', fabric:'Fabric', quilt:'Quilt', vanilla:'Vanilla'}
    byId('loader').textContent = [names[p.loader] || p.loader, p.loader_version].filter(Boolean).join(' ')
    byId('java').textContent = profile.java.version
    const host = profile.server.address
    byId('address').textContent = (host.includes(':') ? '[' + host + ']' : host) + ':' + profile.server.port
    const bounds = api.settings.bounds(profile.id)
    supported = bounds.supported
    if (supported) configureMemory(profile.id, bounds)
    notice(supported ? '' : 'Проверьте настройки оперативной памяти в профиле сборки.', !supported)
    world.hidden = byId('details').hidden = false
  }

  async function loadProfiles() {
    if (refresh.disabled) return
    refreshing = true
    controls()
    byId('libraryError').textContent = ''
    try {
      await api.profiles.list()
    } catch {
      if (!signal.aborted) byId('libraryError').textContent = 'Не удалось получить сборки. Обновите список.'
    } finally {
      if (!signal.aborted) {
        refreshing = false
        controls()
      }
    }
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

  async function openFiles() {
    const profile = api.profiles.selected
    const request = ++manifestRequest
    filter.value = ''
    filter.disabled = true
    byId('fileTitle').textContent = profile.profile.name
    byId('summary').textContent = 'Загрузка списка файлов…'
    rows.replaceChildren()
    dialog.showModal()
    try {
      const result = await api.profiles.manifest(profile.id)
      if (signal.aborted || !dialog.open || request !== manifestRequest) return
      files = result.files
      filter.disabled = false
      renderFiles()
      filter.focus()
    } catch {
      if (!signal.aborted && dialog.open && request === manifestRequest) {
        byId('summary').textContent = 'Не удалось загрузить список файлов.'
      }
    }
  }

  function listen(element, event, handler) {
    element.addEventListener(event, handler, {signal})
  }

  function subscribe(event, handler) {
    signal.addEventListener('abort', api.on(event, handler), {once: true})
  }

  function command(element, event, action) {
    listen(element, event, () => {
      try {
        action()
      } catch (error) {
        if (!signal.aborted) notice(error.message, true)
      }
    })
  }

  listen(byId('files'), 'click', openFiles)
  listen(filter, 'input', renderFiles)
  listen(dialog, 'close', () => {
    if (dialog.open) return
    files = []
    rows.replaceChildren()
  })
  listen(byId('closeFiles'), 'click', () => dialog.close())

  const copy = byId('copyAddress')
  const icon = copy.firstElementChild
  listen(copy, 'click', async () => {
    let result
    try {
      await navigator.clipboard.writeText(byId('address').textContent)
      result = '✓'
    } catch {
      result = '!'
    }
    if (signal.aborted) return
    clearTimeout(copied)
    copy.textContent = result
    copied = setTimeout(() => copy.replaceChildren(icon), 1400)
  })

  listen(refresh, 'click', loadProfiles)
  listen(byId('logout'), 'click', () => api.auth.logout().catch(() => {}))
  command(select, 'change', () => api.profiles.select(select.value))
  command(memory, 'input', () => api.settings.setMemory(select.value, memory.valueAsNumber))
  command(play, 'click', () => {
    if (play.disabled) return
    notice('')
    api.game.play(select.value, memory.valueAsNumber)
  })
  subscribe('profile', profile => {
    displayProfile(profile)
    controls()
  })
  subscribe('settings', change => {
    if (change.id === select.value) showMemory(memory, change.memory)
  })
  subscribe('ready', controls)
  subscribe('game', gameChanged)
  loadProfiles()
}

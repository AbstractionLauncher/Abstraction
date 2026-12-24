'use strict'

;(() => {
  if (window.Abstraction) return

  class RuntimeError extends Error {
    constructor(code, message, status = 0) {
      super(message)
      this.name = 'RuntimeError'
      this.code = code
      this.status = status
    }
  }

  const listeners = new Map(['auth', 'profile', 'settings', 'ready', 'game'].map(name => [name, new Set()]))
  function on(name, callback) {
    const group = listeners.get(name)
    if (!group || typeof callback !== 'function') throw new TypeError('Invalid event or listener')
    group.add(callback)
    return () => group.delete(callback)
  }

  function emit(name, value) {
    for (const listener of [...listeners.get(name)]) {
      try { listener(value) } catch (error) { window.reportError?.(error) }
    }
  }

  async function request(path, options = {}) {
    try {
      const response = await fetch(path, {
        credentials: 'same-origin', cache: 'no-store', redirect: 'error',
        signal: AbortSignal.timeout(12000), ...options
      })
      if (!response.ok) throw new RuntimeError('HTTP', 'HTTP ' + response.status, response.status)
      if (response.status !== 204) return await response.json()
    } catch (error) {
      if (error instanceof RuntimeError) throw error
      if (error instanceof SyntaxError) throw invalidResponse()
      if (error.name === 'TimeoutError') throw new RuntimeError('TIMEOUT', 'Сервер не ответил вовремя.')
      throw new RuntimeError('NETWORK', 'Не удалось подключиться к серверу.')
    }
  }

  const invalidResponse = () => new RuntimeError('RESPONSE', 'Некорректный ответ LaunchServer.')
  const sessionEnded = () => new RuntimeError('SESSION', 'Войдите в лаунчер.', 401)
  const headers = token => ({Authorization: 'Bearer ' + token})
  const base = '/api/v1/'
  let session = null
  let pendingLogin = null
  let revocation
  let expiration
  const empty = Object.freeze([])
  let profiles = empty
  let selected = null
  let listing
  let ready = false
  let busy = false
  let detached = false
  const idle = Object.freeze({stage: 'idle'})
  let state = idle

  function revoke(token) {
    revocation = request(base + 'auth/logout', {
      method: 'POST', headers: headers(token), keepalive: true
    }).then(() => true, () => false)
    return revocation
  }

  function endSession(reason) {
    if (pendingLogin) pendingLogin.cancelled = true
    if (!session) return revocation ?? Promise.resolve(true)
    const previous = session
    session = null
    clearTimeout(expiration)
    profiles = empty
    selected = null
    listing = null
    state = idle
    detached = busy
    const result = revoke(previous.token)
    emit('auth', Object.freeze({user: null, reason}))
    return result
  }

  async function login(login, password) {
    if (session || pendingLogin) throw new RuntimeError('BUSY', 'Вход уже выполнен или выполняется.')
    if (typeof login !== 'string' || typeof password !== 'string' || !login.trim() || !password) {
      throw new RuntimeError('INPUT', 'Введите логин и пароль.')
    }
    const attempt = {cancelled: false}
    pendingLogin = attempt
    try {
      if (revocation) await revocation
      if (attempt.cancelled) throw sessionEnded()
      const result = await request(base + 'auth/login', {
        method: 'POST', headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({login: login.trim(), password})
      })
      if (typeof result?.token !== 'string' || !/^[0-9a-f]{64}$/i.test(result.token)) throw invalidResponse()
      if (attempt.cancelled || typeof result.login !== 'string' || !result.login ||
          !Number.isInteger(result.expires_in) || result.expires_in < 1 || result.expires_in > 86400) {
        revoke(result.token)
        throw attempt.cancelled ? sessionEnded() : invalidResponse()
      }
      const lifetime = result.expires_in * 1000
      const user = Object.freeze({login: result.login, expiresAt: Date.now() + lifetime})
      session = {user, token: result.token}
      expiration = setTimeout(() => endSession('expired'), lifetime)
      emit('auth', Object.freeze({user, reason: 'login'}))
      return user
    } finally {
      pendingLogin = null
    }
  }

  function active() {
    if (session && session.user.expiresAt <= Date.now()) endSession('expired')
    if (!session) throw sessionEnded()
    return session
  }

  async function authorized(path) {
    const current = active()
    try {
      const result = await request(base + path, {headers: headers(current.token)})
      if (active() !== current) throw sessionEnded()
      return result
    } catch (error) {
      if (session === current && error.status === 401) endSession('expired')
      throw error
    }
  }

  function profilePath(id) {
    if (typeof id !== 'string' || !/^[a-zA-Z0-9_-]{1,64}$/.test(id) ||
        /^(assets|libraries|con|prn|aux|nul|com[0-9]|lpt[0-9])$/i.test(id)) {
      throw new RuntimeError('PROFILE', 'Недопустимый идентификатор профиля.')
    }
    return 'profiles/' + id
  }

  function snapshot(item) {
    if (!item?.profile || !item.server || !Number.isInteger(item.java?.min_ram) ||
        !Number.isInteger(item.java.max_ram) || item.java.min_ram < 1 ||
        item.java.min_ram > item.java.max_ram) throw invalidResponse()
    profilePath(item.id)
    for (const key of ['profile', 'server', 'java']) Object.freeze(item[key])
    return Object.freeze(item)
  }

  function find(id) {
    active()
    const profile = profiles.find(p => p.id === id)
    if (!profile) throw new RuntimeError('PROFILE', 'Обновите список и выберите профиль.')
    return profile
  }

  function list() {
    if (listing) return listing
    const current = session
    const pending = authorized('profiles').then(result => {
      if (current !== session) throw sessionEnded()
      if (!Array.isArray(result?.profiles)) throw invalidResponse()
      const items = Object.freeze(result.profiles.map(snapshot))
      profiles = items
      selected = items.find(p => p.id === selected?.id) ?? items[0] ?? null
      emit('profile', selected)
      return items
    }).finally(() => {
      if (listing === pending) listing = null
    })
    listing = pending
    return pending
  }

  function select(id) {
    const item = find(id)
    if (selected !== item) {
      selected = item
      emit('profile', selected)
    }
    return item
  }

  async function get(id) {
    const result = await authorized(profilePath(id))
    if (result?.id !== id) throw invalidResponse()
    return snapshot(result)
  }

  async function manifest(id = selected?.id) {
    const result = await authorized(profilePath(id) + '/manifest')
    if (result?.id !== id || !Array.isArray(result.files)) throw invalidResponse()
    return result
  }

  function bounds(id = selected?.id) {
    const {min_ram, max_ram} = find(id).java
    const min = Math.max(256, Math.min(min_ram, 65536))
    const max = Math.max(min, Math.min(max_ram, 65536))
    return Object.freeze({min, max, supported: min === min_ram})
  }

  function memory(id = selected?.id) {
    const {min, max} = bounds(id)
    let saved
    try { saved = Number(localStorage.getItem('abstraction.memory.' + id)) } catch {}
    const value = Number.isSafeInteger(saved) && saved > 0 ? saved : 4096
    return Math.max(min, Math.min(value, max))
  }

  function validateMemory(id, value) {
    const {min, max, supported} = bounds(id)
    if (!supported || !Number.isInteger(value) || value < min || value > max) {
      throw new RuntimeError('MEMORY', 'Объём памяти за пределами настроек профиля.')
    }
  }

  function setMemory(id, value) {
    validateMemory(id, value)
    let saved = true
    try { localStorage.setItem('abstraction.memory.' + id, String(value)) } catch { saved = false }
    emit('settings', Object.freeze({id, memory: value, saved}))
    return saved
  }

  const bridge = window.abstraction || window.chrome?.webview
  const stages = new Set(['checking', 'download', 'java', 'prepare', 'running', 'error', 'done'])

  function receive({data}) {
    if (data?.type === 'ready' && data.version === 1 && !ready) {
      ready = true
      emit('ready', true)
      return
    }
    if (!busy || data?.type !== 'game' || !stages.has(data.stage)) return
    busy = data.stage !== 'done' && data.stage !== 'error'
    if (detached) {
      if (!busy) {
        detached = false
        emit('game', idle)
      }
      return
    }
    const event = {stage: data.stage, message: typeof data.message === 'string' ? data.message : ''}
    for (const key of ['current', 'total', 'speed', 'eta']) {
      if (Number.isFinite(data[key]) && data[key] >= 0) event[key] = data[key]
    }
    state = Object.freeze(event)
    emit('game', state)
  }

  function play(id = selected?.id, value = memory(id)) {
    if (!ready) throw new RuntimeError('UNAVAILABLE', 'Откройте лаунчер в приложении.')
    if (busy) throw new RuntimeError('BUSY', 'Игра уже запущена или запускается.')
    validateMemory(id, value)
    const request = {type: 'play', profile: id, memory: value, token: session.token}
    const previous = state
    busy = true
    try {
      bridge.postMessage(request)
    } catch {
      busy = false
      throw new RuntimeError('BRIDGE', 'Не удалось передать команду. Перезапустите лаунчер.')
    }
    if (busy && state === previous) receive({data: {type: 'game', stage: 'prepare'}})
  }

  const api = Object.freeze({
    version: 1,
    RuntimeError,
    on,
    server: Object.freeze({health: () => request('/health')}),
    auth: Object.freeze({
      login,
      me: () => authorized('auth/me'),
      logout: () => endSession('logout'),
      get current() { return session?.user ?? null }
    }),
    profiles: Object.freeze({
      list, get, manifest, select,
      get items() { return profiles },
      get selected() { return selected }
    }),
    settings: Object.freeze({bounds, memory, setMemory}),
    game: Object.freeze({
      play,
      get ready() { return ready },
      get busy() { return busy },
      get state() { return state }
    })
  })

  Object.defineProperty(window, 'Abstraction', {value: api})
  window.addEventListener('pagehide', () => endSession('logout'))
  if (bridge) {
    try {
      bridge.addEventListener('message', receive)
      bridge.postMessage({type: 'probe'})
    } catch {
      ready = false
    }
  }
})()

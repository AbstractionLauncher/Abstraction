'use strict'

const {test} = require('node:test')
const assert = require('node:assert/strict')
const vm = require('node:vm')
const {readFileSync} = require('node:fs')
const code = readFileSync(require.resolve('../runtime.js'), 'utf8')
const profile = id => ({
  id, profile: {name: id}, server: {address: 'localhost', port: 25565},
  java: {version: 21, min_ram: 512, max_ram: 6144}
})
const token = 'ab'.repeat(32)
const account = {login: 'Player', token, expires_in: 600}

function setup(platform = 'browser') {
  const events = {}
  const calls = []
  const sent = []
  const store = new Map()
  const responses = new Map([
    ['/health', {status: 'ok'}],
    ['/api/v1/auth/login', account],
    ['/api/v1/auth/me', {login: account.login}],
    ['/api/v1/auth/logout', 204],
    ['/api/v1/profiles', {profiles: [profile('First'), profile('Second')]}],
    ['/api/v1/profiles/Second', profile('Second')],
    ['/api/v1/profiles/Second/manifest', {id: 'Second', files: []}]
  ])
  const window = {addEventListener(name, fn) { events[name] = fn }}
  const bridge = {
    addEventListener(name, fn) { events[name] = fn },
    postMessage(data) { sent.push(data) }
  }
  if (platform === 'linux') window.abstraction = bridge
  if (platform === 'windows') window.chrome = {webview: bridge}
  const context = vm.createContext({
    window, AbortSignal,
    localStorage: {getItem: key => store.get(key), setItem: (key, value) => store.set(key, value)},
    setTimeout(fn) { events.expire = fn },
    clearTimeout() { delete events.expire },
    async fetch(url, options) {
      calls.push({url, options})
      const reply = await responses.get(url)
      if (!reply) throw new Error('Unexpected request')
      return Number.isInteger(reply) ? new Response(null, {status: reply}) : Response.json(reply)
    }
  })
  vm.runInContext(code, context)
  return {
    api: window.Abstraction, sent, events, calls, responses, store, bridge, context,
    login: () => window.Abstraction.auth.login('Player', 'test'),
    send: data => events.message({data})
  }
}

test('Browser mode, stable singleton and auth without public bearer', async () => {
  const {api, context, login, calls, store, events} = setup()
  vm.runInContext(code, context)
  assert.equal(context.window.Abstraction, api)
  assert.equal(api.version, 1)
  assert.equal(api.game.ready, false)
  assert.equal((await api.server.health()).status, 'ok')
  await assert.rejects(api.profiles.list(), {code: 'SESSION'})
  const user = await login()
  assert.equal(user.login, account.login)
  assert.equal(user, api.auth.current)
  assert.equal('token' in user, false)
  assert.equal(calls[1].options.credentials, 'same-origin')
  assert.equal(calls[1].options.redirect, 'error')
  await assert.rejects(login(), {code: 'BUSY'})
  assert.equal((await api.auth.me()).login, account.login)
  assert.equal(calls[2].options.headers.Authorization, 'Bearer ' + token)
  assert.equal(store.size, 0)
  await api.profiles.list()
  assert.throws(() => api.game.play(), {code: 'UNAVAILABLE'})
  events.pagehide()
  assert.equal(api.auth.current, null)
  assert.equal(api.profiles.selected, null)
  assert.equal(calls.at(-1).url, '/api/v1/auth/logout')
  assert.equal(calls.at(-1).options.keepalive, true)
})

test('Profiles, safe paths, manifest, per-profile memory and subscriptions', async () => {
  const {api, login, calls, responses, store} = setup()
  await login()
  const changes = []
  const off = api.on('profile', p => changes.push(p?.id))
  const [first, second] = await api.profiles.list()
  assert.equal(api.profiles.selected, first)
  assert.equal(api.profiles.select('Second'), second)
  off()
  assert.equal((await api.profiles.get('Second')).id, 'Second')
  assert.equal((await api.profiles.manifest()).files.length, 0)
  const before = calls.length
  for (const id of ['../auth/me', 'CON', 'NUL', 'A/B', 'a?b', '', undefined]) {
    await assert.rejects(api.profiles.get(id), {code: 'PROFILE'})
  }
  assert.equal(before, calls.length)
  assert.throws(() => api.profiles.select('unknown'), {code: 'PROFILE'})
  assert.throws(() => { second.java.max_ram = 99999 }, TypeError)
  assert.equal(api.settings.memory(), 4096)
  assert.equal(api.settings.setMemory('Second', 2048), true)
  assert.equal(api.settings.memory('First'), 4096)
  assert.equal(api.settings.memory(), 2048)
  for (const n of [1, 2000.5, '2000', NaN, 8192]) {
    assert.throws(() => api.settings.setMemory('Second', n), {code: 'MEMORY'})
  }
  store.set('abstraction.memory.Second', '9999')
  assert.equal(api.settings.memory(), 6144)
  await api.profiles.list()
  assert.equal(api.profiles.selected.id, second.id)
  responses.set('/api/v1/profiles', {profiles: []})
  await api.profiles.list()
  assert.equal(api.profiles.selected, null)
  assert.deepEqual(changes, ['First', 'Second'])
})

for (const platform of ['windows', 'linux']) {
  test(platform + ' probe, launch, progress, failure and retry', async () => {
    const {api, login, sent, send, bridge} = setup(platform)
    assert.equal(sent.shift().type, 'probe')
    await login()
    await api.profiles.list()
    send({type: 'ready', version: 2})
    assert.equal(api.game.ready, false)
    const states = []
    api.on('game', data => states.push(data.stage))
    send({type: 'ready', version: 1})
    api.game.play()
    assert.equal(sent.length, 1)
    assert.deepEqual({...sent[0]}, {type: 'play', profile: 'First', token, memory: 4096})
    assert.throws(() => api.game.play(), {code: 'BUSY'})
    send({type: 'game', stage: 'unknown'})
    send({type: 'game', stage: 'download', current: 2, total: 3, token})
    assert.equal(api.game.state.current, 2)
    assert.equal('token' in api.game.state, false)
    send({type: 'game', stage: 'running'})
    send({type: 'game', stage: 'done'})
    assert.equal(api.game.busy, false)
    api.game.play('Second', 512)
    send({type: 'game', stage: 'error'})
    assert.deepEqual(states, ['prepare', 'download', 'running', 'done', 'prepare', 'error'])
    bridge.postMessage = () => { throw new Error() }
    assert.throws(() => api.game.play(), {code: 'BRIDGE'})
    assert.equal(api.game.busy, false)
  })
}

test('Logout detaches game and does not leak old progress into the next session', async () => {
  const {api, login, send} = setup('windows')
  send({type: 'ready', version: 1})
  await login()
  await api.profiles.list()
  api.game.play()
  await api.auth.logout()
  await login()
  await api.profiles.list()
  assert.throws(() => api.game.play(), {code: 'BUSY'})
  const states = []
  api.on('game', data => states.push(data.stage))
  send({type: 'game', stage: 'running', message: 'previous user'})
  assert.equal(api.game.state.stage, 'idle')
  send({type: 'game', stage: 'done'})
  assert.deepEqual(states, ['idle'])
  assert.equal(api.game.busy, false)
})

test('Stale 401 cannot terminate a later login, live 401 and expiry clear state', async () => {
  const {api, login, responses, events} = setup()
  const reasons = []
  api.on('auth', event => reasons.push(event.reason))
  await login()
  const slow = Promise.withResolvers()
  responses.set('/api/v1/auth/me', slow.promise)
  const request = api.auth.me()
  await api.auth.logout()
  const user = await login()
  slow.resolve(401)
  await assert.rejects(request, {status: 401})
  assert.equal(api.auth.current, user)
  await assert.rejects(api.auth.me(), {status: 401})
  assert.equal(api.auth.current, null)
  await login()
  events.expire()
  assert.equal(api.auth.current, null)
  assert.deepEqual(reasons, ['login', 'logout', 'login', 'expired', 'login', 'expired'])
})

test('Cancelled and malformed sign-ins never leave an authenticated SDK', async () => {
  const {api, login, responses, calls} = setup()
  const slow = Promise.withResolvers()
  responses.set('/api/v1/auth/login', slow.promise)
  const request = login()
  await assert.rejects(login(), {code: 'BUSY'})
  await api.auth.logout()
  slow.resolve(account)
  await assert.rejects(request, {code: 'SESSION'})
  assert.equal(calls.at(-1).url, '/api/v1/auth/logout')
  responses.set('/api/v1/auth/login', {login: 'Player'})
  await assert.rejects(login(), {code: 'RESPONSE'})
  responses.set('/api/v1/auth/login', 429)
  await assert.rejects(login(), {status: 429})
  assert.equal(api.auth.current, null)
})

test('List refresh is shared and memory follows the native limits after a profile change', async () => {
  const {api, login, calls, responses} = setup()
  await login()
  const p = profile('First')
  p.java.max_ram = 100000
  responses.set('/api/v1/profiles', {profiles: [p]})
  const [a, b] = await Promise.all([api.profiles.list(), api.profiles.list()])
  assert.equal(a, b)
  assert.equal(a, api.profiles.items)
  assert.equal(calls.filter(r => r.url === '/api/v1/profiles').length, 1)
  assert.deepEqual({...api.settings.bounds()}, {min: 512, max: 65536, supported: true})
  assert.throws(() => api.settings.setMemory(p.id, 65537), {code: 'MEMORY'})
  p.java.min_ram = 128
  await api.profiles.list()
  assert.equal(api.settings.bounds().supported, false)
  assert.throws(() => api.settings.setMemory(p.id, 4096), {code: 'MEMORY'})
  await api.auth.logout()
  assert.equal(api.profiles.items.length, 0)
})

test('Unreachable logout clears local state, unresponsive native bridge remains disabled', async () => {
  const {api, login, responses} = setup('windows')
  await login()
  await api.profiles.list()
  assert.equal(api.game.ready, false)
  assert.throws(() => api.game.play(), {code: 'UNAVAILABLE'})
  responses.delete('/api/v1/auth/logout')
  assert.equal(await api.auth.logout(), false)
  assert.equal(api.auth.current, null)
  assert.equal(api.profiles.items.length, 0)
})

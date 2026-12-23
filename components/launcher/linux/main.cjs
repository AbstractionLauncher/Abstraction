'use strict'

const { spawn } = require('node:child_process')
const path = require('node:path')
const { createInterface } = require('node:readline')
const { app, BrowserWindow, dialog, ipcMain, Menu, nativeTheme, session } = require('electron')

app.enableSandbox()
app.on('window-all-closed', () => app.quit())

let window
let game

function validPlay(request) {
  return request?.type === 'play' && Object.keys(request).length === 4 &&
    typeof request.profile === 'string' && /^[a-zA-Z0-9_-]{1,64}$/.test(request.profile) &&
    !/^(?:assets|libraries|con|prn|aux|nul|com[0-9]|lpt[0-9])$/i.test(request.profile) &&
    typeof request.token === 'string' && /^[a-fA-F0-9]{64}$/.test(request.token) &&
    Number.isInteger(request.memory) && request.memory > 0 && request.memory <= 0xffffffff
}

function play(origin, request, reply) {
  const error = message => reply({ type: 'game', stage: 'error', message })
  if (!validPlay(request)) return error('Некорректные параметры запуска.')
  if (game) return error('Игра уже запущена или запускается.')
  let finished = false
  function failed() {
    if (!finished) error('Не удалось запустить игровой процесс.')
    finished = true
  }
  try {
    game = spawn(path.join(__dirname, 'game-core'), [], {
      stdio: ['pipe', 'pipe', 'ignore'], shell: false
    })
  } catch {
    return failed()
  }
  game.once('error', failed)
  game.once('close', () => {
    game = null
    if (!finished) failed()
  })
  game.stdin.on('error', failed)
  game.stdout.on('error', failed)
  const events = createInterface({ input: game.stdout, terminal: false, crlfDelay: Infinity })
  events.on('error', failed)
  events.on('line', line => {
    if (finished || line.length > 65536) return
    let data
    try { data = JSON.parse(line) } catch { return }
    if (data?.type !== 'game' || typeof data.stage !== 'string' ||
        typeof data.message !== 'string') return
    finished = data.stage === 'done' || data.stage === 'error'
    reply(data)
  })
  const { profile, token, memory } = request
  game.stdin.end(JSON.stringify({ origin, request: { type: 'play', profile, token, memory } }) + '\n')
}

function configuration() {
  const settings = require('./settings.json')
  const entry = new URL(settings.url)
  const sizes = [settings.width, settings.height, settings.min_width, settings.min_height]
  if (!/^https:\/\/[^/?#\\@\s]+\/app\/$/.test(settings.url) ||
      entry.protocol !== 'https:' || entry.username || entry.password || entry.port === '0' ||
      entry.pathname !== '/app/' || entry.search || entry.hash ||
      typeof settings.title !== 'string' || !settings.title.trim() || /\p{Cc}/u.test(settings.title) ||
      !sizes.every(n => Number.isInteger(n) && n <= 8192) ||
      settings.min_width < 320 || settings.min_height < 240 ||
      settings.width < settings.min_width || settings.height < settings.min_height ||
      typeof settings.resizable !== 'boolean') {
    throw new Error('Invalid launcher settings')
  }
  return { settings, entry }
}

function errorPage(entry) {
  const html = `<!doctype html>
<html lang="ru"><head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<style>
body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: #101013; color: #faf8fa; font: 16px system-ui, sans-serif }
main { max-width: 430px; margin: 32px }
main::before { content: ''; display: block; width: 52px; height: 4px; background: #f1484b }
h1 { margin: 22px 0 12px; font-size: 30px }
p { margin: 0 0 26px; line-height: 1.6; color: #b6b5bf }
a { display: inline-block; padding: 13px 22px; background: #ba2436; color: white; text-decoration: none; font-weight: 600; border-radius: 9px }
a:hover { background: #cf2e40 }
a:focus-visible { outline: 2px solid white; outline-offset: 4px }
</style></head>
<body><main>
<h1>Не удалось открыть лаунчер</h1>
<p>Проверьте подключение к интернету. Если связь есть, попробуйте подключиться через минуту.</p>
<a href="${entry.href}" autofocus>Повторить подключение</a>
</main></body></html>`
  return 'data:text/html;charset=utf-8,' + encodeURIComponent(html)
}

function start() {
  const { settings, entry } = configuration()
  const offline = errorPage(entry)
  app.setName(settings.title)
  nativeTheme.themeSource = 'dark'
  Menu.setApplicationMenu(null)

  function allowed(address, type) {
    if (type === 'mainFrame' && address === offline) return true
    const url = URL.parse(address)
    if (!url || url.username || url.password || url.host !== entry.host) return false
    if (type === 'webSocket') return url.protocol === 'wss:'
    if (url.protocol !== 'https:' || type === 'subFrame') return false
    return type !== 'mainFrame' ||
      (url.pathname.startsWith('/app/') && !url.pathname.startsWith('/app//') &&
       !/%(?:2e|2f|5c|25)/i.test(url.pathname))
  }

  const profile = session.fromPartition('persist:abstraction', { cache: false })
  profile.setPermissionCheckHandler(() => false)
  profile.setPermissionRequestHandler((_, __, callback) => callback(false))
  profile.setDevicePermissionHandler(() => false)
  profile.on('will-download', event => event.preventDefault())
  profile.webRequest.onBeforeRequest((request, callback) => {
    callback({ cancel: !allowed(request.url, request.resourceType) })
  })

  window = new BrowserWindow({
    title: settings.title,
    icon: path.join(__dirname, 'icon.png'),
    width: settings.width,
    height: settings.height,
    minWidth: settings.min_width,
    minHeight: settings.min_height,
    resizable: settings.resizable,
    maximizable: settings.resizable,
    backgroundColor: '#101013',
    darkTheme: true,
    webPreferences: {
      session: profile,
      preload: path.join(__dirname, 'preload.cjs'),
      sandbox: true,
      contextIsolation: true,
      nodeIntegration: false,
      nodeIntegrationInWorker: false,
      nodeIntegrationInSubFrames: false,
      webviewTag: false,
      webSecurity: true,
      allowRunningInsecureContent: false,
      navigateOnDragDrop: false,
      devTools: false,
      disableDialogs: true,
      spellcheck: false
    }
  })
  window.on('page-title-updated', event => event.preventDefault())
  const contents = window.webContents
  function trusted(frame) {
    return frame && !contents.isDestroyed() && frame === contents.mainFrame && !frame.detached &&
      frame.url.startsWith(entry.href) && allowed(frame.url, 'mainFrame')
  }
  ipcMain.on('abstraction:request', (event, request) => {
    const frame = event.senderFrame
    if (event.sender !== contents || !trusted(frame)) return
    const reply = data => {
      if (trusted(frame)) frame.send('abstraction:event', data)
    }
    if (request?.type === 'probe' && Object.keys(request).length === 1) {
      reply({ type: 'ready', version: 1 })
    } else {
      play(entry.origin, request, reply)
    }
  })
  contents.once('destroyed', () => game?.kill())
  contents.setWindowOpenHandler(() => ({ action: 'deny' }))
  const guard = (event, details) => {
    const address = typeof details === 'string' ? details : details?.url ?? event.url
    if (details?.isMainFrame === false || event.isMainFrame === false ||
        !allowed(address, 'mainFrame')) event.preventDefault()
  }
  contents.on('will-frame-navigate', guard)
  contents.on('will-navigate', guard)
  contents.on('will-redirect', guard)
  contents.on('did-navigate-in-page', (_, url, main) => {
    if (main && !allowed(url, 'mainFrame')) window.loadURL(entry.href).catch(showError)
  })

  let loadingError = false
  function showError(error) {
    if (window.isDestroyed() || loadingError || error?.code === 'ERR_ABORTED') return
    loadingError = true
    window.loadURL(offline)
      .catch(() => app.quit())
      .finally(() => { loadingError = false })
  }
  contents.on('did-fail-load', (_, code, description, url, main) => {
    if (main && code !== -3 && url !== offline) showError()
  })
  contents.on('did-navigate', (_, url, status) => {
    if (status >= 400 && url !== offline) showError()
  })
  window.loadURL(entry.href).catch(showError)
}

app.whenReady().then(start).catch(() => {
  dialog.showErrorBox('Abstraction', 'Не удалось запустить лаунчер. Проверьте настройки приложения.')
  app.quit()
})

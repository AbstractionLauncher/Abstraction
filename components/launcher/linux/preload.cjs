'use strict'

const { contextBridge, ipcRenderer } = require('electron')

if (process.isMainFrame && location.protocol === 'https:' && location.pathname.startsWith('/app/')) {
  contextBridge.exposeInMainWorld('abstraction', {
    postMessage(request) {
      if (request?.type === 'probe' || request?.type === 'play') {
        ipcRenderer.send('abstraction:request', request)
      }
    },
    addEventListener(type, handler) {
      if (type === 'message' && typeof handler === 'function') {
        ipcRenderer.on('abstraction:event', (_, data) => handler({ data }))
      }
    }
  })
}

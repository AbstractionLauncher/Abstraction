# Abstraction Runtime API v1

Начиная с LaunchServer 0.1.0-alpha.7, интерфейс получает готовый объект `window.Abstraction`. Один и тот же JS работает в WebView2 на Windows, Electron на Linux и браузере. В браузере доступны вход и просмотр сборок. Запуск Minecraft требует нативного клиента с мостом версии 1 и доверенного HTTPS-адреса.

## Своя кнопка в штатной теме

Чтобы добавить кнопку запуска NovaAera с 4 ГиБ памяти, открой `runtime/private/library.html`. Внутри секции `#library` после блока `.actions` добавь кнопку и подпись.

```html
<button id="playNova" type="button" class="primary" disabled>Играть на NovaAera</button>
<p id="novaStatus" role="status"></p>
```

В `runtime/private/library.js` внутри `mount(html, signal)` перед вызовом `loadProfiles()` добавь обработчики. Функции `listen`, `subscribe` и `command` из штатной темы снимают подписки при выходе. `command` также выводит ошибки.

```js
const nova = byId('playNova')
const label = byId('novaStatus')

function updateNova() {
  const available = api.profiles.items.some(p => p.id === 'NovaAera')
  nova.disabled = !available || !api.game.ready || api.game.busy
}

command(nova, 'click', () => {
  const {id} = api.profiles.select('NovaAera')
  const {min, max} = api.settings.bounds(id)
  api.game.play(id, Math.max(min, Math.min(4096, max)))
})
subscribe('profile', updateNova)
subscribe('ready', updateNova)
subscribe('game', event => {
  label.textContent = event.message || ''
  updateNova()
})
updateNova()
```

Выполни `build` в консоли LaunchServer. Открой клиент заново, войди и проверь кнопку. Для подключения API к своей теме смотри следующий раздел.

## Собственный интерфейс

В `runtime/index.html` подключи SDK перед своим скриптом. У SDK абсолютный путь, он встроен в LaunchServer и не зависит от темы. Сохрани `runtime/launcher.toml` и `index.html`. Публикуй изменения через `build`.

```html
<script defer src="/api/v1/runtime.js"></script>
<script defer src="app.js"></script>
```

Минимальный пример для отдельного `runtime/app.js` принимает данные из формы с полями `#login` и `#password`, кнопкой `#play` вне формы, кнопкой `#logout` и подписью `#status`.

```js
const api = window.Abstraction
const form = document.querySelector('#loginForm')
const play = document.querySelector('#play')
const logout = document.querySelector('#logout')
const statusText = document.querySelector('#status')

function refresh() {
  form.hidden = Boolean(api.auth.current)
  logout.hidden = !form.hidden
  play.disabled = !api.game.ready || api.game.busy || !api.profiles.selected
}

form.onsubmit = async event => {
  event.preventDefault()
  const password = document.querySelector('#password')
  try {
    await api.auth.login(document.querySelector('#login').value, password.value)
    await api.profiles.list()
  } catch (error) {
    statusText.textContent = error.message
  } finally {
    password.value = ''
  }
}

play.onclick = () => {
  try {
    api.game.play()
  } catch (error) {
    statusText.textContent = error.message
  }
}
logout.onclick = () => api.auth.logout()
api.on('auth', ({user}) => {
  statusText.textContent = user?.login || ''
  refresh()
})
api.on('profile', refresh)
api.on('ready', refresh)
api.on('game', event => {
  statusText.textContent = event.message || ''
  refresh()
})
refresh()
```

Для TypeScript подключи [runtime.d.ts](../components/launcher/runtime.d.ts) в исходном проекте оформления через `tsconfig.json`. В каталог `runtime/` копируй только статическую сборку. CSP разрешает скрипты, стили, шрифты и запросы с того же источника. Встроенные обработчики вроде `onclick="..."` заблокированы.

## Справочник

В таблице `api` обозначает `window.Abstraction`. У текущей версии `api.version === 1`.

| Вызов или свойство | Результат |
| --- | --- |
| `await api.server.health()` | Состояние LaunchServer, версия, проект, время работы в секундах |
| `await api.auth.login(login, password)` | Пользователь с полями `login` и `expiresAt` в миллисекундах Unix. Одновременный вход блокируется |
| `api.auth.current` | Пользователь либо `null`. Токен SDK хранит только в памяти |
| `await api.auth.me()` | Проверяет сессию на сервере и возвращает объект с полем `login` |
| `await api.auth.logout()` | Сразу очищает состояние. Возвращает `true` при успешном запросе и `false`, если сервер не подтвердил отзыв |
| `await api.profiles.list()` | Загружает массив профилей. Сохраняет предыдущий выбор, если он ещё доступен, иначе выбирает первый |
| `api.profiles.items` | Последний полученный список, доступный только для чтения |
| `await api.profiles.get(id)` | Запрашивает один профиль без изменения выбора |
| `api.profiles.select(id)` | Выбирает профиль из загруженного списка и возвращает его |
| `api.profiles.selected` | Выбранный профиль либо `null` |
| `await api.profiles.manifest(id?)` | Объект с `id` и массивом `files`. У файла есть `path`, `url`, `size`, `sha256` |
| `api.settings.bounds(id?)` | `min` и `max` в МиБ с учётом ограничения игрового модуля, `supported` означает совместимость лимитов памяти |
| `api.settings.memory(id?)` | Выделенная память в МиБ. По умолчанию 4096 с учётом границ профиля |
| `api.settings.setMemory(id, value)` | Проверяет целое число в пределах профиля. Возвращает `false`, если localStorage недоступен |
| `api.game.ready` | Клиент подтвердил поддержку нативного запуска |
| `api.game.busy` | Идёт подготовка или игра уже запущена |
| `api.game.state` | Последнее событие запуска либо состояние `idle` |
| `api.game.play(id?, memory?)` | Синхронно передаёт запрос клиенту. Прогресс и результат приходят через событие `game` |

При пропуске `id` используется выбранный профиль. Перед работой с настройками и запуском вызови `profiles.list()`. Запуск без параметра `memory` берёт сохранённое значение. Передача `memory` действует на один запуск. Игровое ядро повторно проверяет сессию, профиль, память и [версии игры](game.md).

## События и ошибки

`const off = api.on('game', handler)` регистрирует обработчик. Чтобы отписаться, вызови `off()`. При создании виджета сначала прочитай текущее состояние, поскольку события не воспроизводятся задним числом.

| Событие | Данные |
| --- | --- |
| `auth` | `user` и `reason` со значением `login`, `logout` или `expired` |
| `ready` | `true` при первом подтверждении нативного моста |
| `profile` | Выбранный профиль после обновления списка или смены выбора, либо `null` при пустом списке |
| `settings` | Идентификатор `id`, значение `memory` и признак сохранения `saved` |
| `game` | Стадия `stage`, текст `message`, при наличии `current`, `total`, `speed`, `eta` |

Стадии запуска — `prepare`, `checking`, `java`, `download`, `running`, `done` и `error`. При проверке счётчики показывают количество файлов, при загрузке — байты. Скорость измеряется в байтах в секунду, оставшееся время в секундах. Стадии могут повторяться. После выхода работающая игра продолжает работу. Следующий пользователь видит только занятость клиента и получит `idle` после завершения предыдущей игры.

Ошибки SDK имеют тип `api.RuntimeError`, поля `code`, `message` и `status`. Для HTTP доступен числовой статус. У локальных ошибок статус 0, у отсутствующей сессии 401. Коды `HTTP`, `NETWORK`, `TIMEOUT` и `RESPONSE` относятся к запросам. Коды `INPUT`, `SESSION`, `PROFILE`, `MEMORY`, `BUSY`, `UNAVAILABLE` и `BRIDGE` описывают локальную проверку и запуск. При ответе 401 на защищённый запрос SDK завершает текущую сессию. Поздний ответ от старой сессии не завершит новую.

## Закрытые файлы

Публичная часть включает форму входа и SDK. Всё из `runtime/private/` доступно по `/app/private/` только после успешной авторизации. Сервер выставляет отдельную cookie `HttpOnly`, `Secure`, `SameSite=Strict` с путём `/app/private/`. Подключай закрытые стили, HTML, скрипты и изображения с того же HTTPS-адреса после входа. Пример загрузки и удаления элементов при выходе есть в [app.js](../components/launcher/ui/app.js). Если используешь собственный fetch, сохрани `credentials: 'same-origin'`. Режим `allow_anonymous` не открывает этот каталог.

Прокси должен передавать `Cookie`, `Set-Cookie`, `Authorization` и `Cache-Control`. Отключи кеширование приватных путей на CDN. Выход, истечение сессии и смена настроек авторизации прекращают выдачу файлов. При недоступной сети серверная сессия может остаться действительной до истечения срока.

Игрок с действующим доступом может сохранить уже загруженный код. Не помещай секреты ни в одну часть темы. Проверки прав, платежей и другие операции, требующие доверия, должны выполняться на сервере. SDK упрощает разработку и не изолирует выполняемые на странице скрипты друг от друга. Доступ к публикации темы должен быть только у доверенных администраторов.

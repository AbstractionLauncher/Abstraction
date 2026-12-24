type AbstractionUser = Readonly<{login: string, expiresAt: number}>

interface AbstractionProfile {
  readonly id: string
  readonly profile: Readonly<{
    name: string
    description: string
    version: string
    loader: 'vanilla' | 'forge' | 'neoforge' | 'fabric' | 'quilt'
    loader_version: string | null
  }>
  readonly server: Readonly<{address: string, port: number}>
  readonly java: Readonly<{version: number, min_ram: number, max_ram: number}>
}

interface AbstractionProgress {
  readonly stage: 'idle' | 'checking' | 'java' | 'prepare' | 'download' | 'running' | 'done' | 'error'
  readonly message?: string
  readonly current?: number
  readonly total?: number
  readonly speed?: number
  readonly eta?: number
}

interface AbstractionEvents {
  auth: Readonly<{reason: 'login' | 'logout' | 'expired', user: AbstractionUser | null}>
  ready: boolean
  profile: AbstractionProfile | null
  settings: Readonly<{id: string, memory: number, saved: boolean}>
  game: AbstractionProgress
}

interface AbstractionRuntime {
  readonly version: 1
  readonly RuntimeError: new (code: string, message: string, status?: number) => Error & {
    readonly code: string
    readonly status: number
  }
  on<K extends keyof AbstractionEvents>(event: K, callback: (data: AbstractionEvents[K]) => void): () => boolean
  readonly server: {
    health(): Promise<{
      status: string
      version: string
      project: string
      uptime_seconds: number
      public_url?: string
      websocket_url?: string
    }>
  }
  readonly auth: {
    readonly current: AbstractionUser | null
    login(login: string, password: string): Promise<AbstractionUser>
    me(): Promise<{login: string}>
    logout(): Promise<boolean>
  }
  readonly profiles: {
    readonly items: readonly AbstractionProfile[]
    readonly selected: AbstractionProfile | null
    list(): Promise<readonly AbstractionProfile[]>
    get(id: string): Promise<AbstractionProfile>
    select(id: string): AbstractionProfile
    manifest(id?: string): Promise<{
      id: string
      files: {path: string, size: number, sha256: string, url: string}[]
    }>
  }
  readonly settings: {
    bounds(id?: string): Readonly<{min: number, max: number, supported: boolean}>
    memory(id?: string): number
    setMemory(id: string, value: number): boolean
  }
  readonly game: {
    readonly ready: boolean
    readonly busy: boolean
    readonly state: AbstractionProgress
    play(id?: string, memory?: number): void
  }
}

interface Window {
  readonly Abstraction: AbstractionRuntime
}

declare const Abstraction: AbstractionRuntime

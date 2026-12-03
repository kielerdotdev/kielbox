import { trace } from '@opentelemetry/api'
import { tracedLog, withTrace } from './telemetry'
/**
 * Hostname dispatch and the gate in front of everything (plans/cloud.md section 5.3).
 * Framework-free: the TanStack Start handler is injected so tests need no Start build.
 */
import { createApi } from './api'
import { authenticate, type AuthDeps } from './auth/access'
import { isSafeMethod, originAllowed } from './auth/origin'
import { buildServices, type RequestContext } from './context'
import { ConfigError, loadConfig, type AppEnv, type Config } from './env'
import { errorResponse } from './errors'
import { runCleanup } from './cleanup'
import { handlePublic } from './public'
import { renderStorageErrorPage, SHARE_PAGE_HEADERS } from './share_page'
import { handleLocalStorage } from './storage/local'
import { EXPLORER_NONCE_HEADER } from '../lib/csp'

export type NextHandler = (request: Request) => Promise<Response> | Response

export interface DispatchDeps extends AuthDeps {
  /** The TanStack Start handler: SSR pages and /_serverFn/*. */
  next: NextHandler
}

const EXPLORER_CSP =
  "default-src 'self'; img-src 'self' blob: data:; media-src 'self'; style-src 'self' 'unsafe-inline'; "

const api = createApi()

function notFound(): Response {
  return new Response('not found', {
    status: 404,
    headers: { 'content-type': 'text/plain; charset=utf-8', 'cache-control': 'no-store' },
  })
}

function misconfigured(e: unknown): Response {
  // Names of missing variables only, never values.
  tracedLog('error', 'configuration error', { kind: e instanceof ConfigError ? 'ConfigError' : 'unknown' })
  return new Response('server misconfigured', { status: 500, headers: { 'cache-control': 'no-store' } })
}

function withExplorerHeaders(response: Response, nonce?: string): Response {
  const out = new Response(response.body, response)
  const type = out.headers.get('content-type') ?? ''
  if (type.includes('text/html')) {
    const scripts = nonce ? `script-src 'self' 'nonce-${nonce}'; ` : "script-src 'self'; "
    out.headers.set('content-security-policy', EXPLORER_CSP + scripts + "object-src 'none'; base-uri 'none'; frame-ancestors 'none'")
    out.headers.set('referrer-policy', 'same-origin')
    out.headers.set('cache-control', 'private, no-store')
  }
  out.headers.set('x-content-type-options', 'nosniff')
  return out
}

async function dispatchInner(
  request: Request,
  env: AppEnv,
  exec: ExecutionContext,
  deps: DispatchDeps,
): Promise<Response> {
  let config: Config
  try {
    config = loadConfig(env)
  } catch (e) {
    return misconfigured(e)
  }
  const url = new URL(request.url)
  const host = url.hostname.toLowerCase()

  // Dev/test only: the local signer's upload endpoint. Authenticated by its HMAC signature.
  if (config.environment !== 'production' && url.pathname.startsWith('/__local/')) {
    return handleLocalStorage(request, env.BUCKET, { signingKey: env.LOCAL_SIGNING_KEY })
  }

  if (host === config.shareHost) {
    // The public page uses only this static font; all other assets stay private.
    if (isSafeMethod(request.method) && url.pathname === '/fonts/Geist.ttf') return env.ASSETS.fetch(request)
    try {
      return await handlePublic(request, buildServices(env, url, config), exec)
    } catch {
      tracedLog('error', 'public capture temporarily unavailable')
      return new Response(request.method === 'HEAD' ? null : renderStorageErrorPage(),
        { status: 503, headers: SHARE_PAGE_HEADERS })
    }
  }

  if (host === config.appHost) {
    if (!isSafeMethod(request.method) && !originAllowed(request, config)) {
      return errorResponse('forbidden', 'cross-origin request refused')
    }
    const identity = await authenticate(request, config, deps)
    if (!identity) return errorResponse('unauthorized', 'authentication required')

    if (url.pathname === '/api' || url.pathname.startsWith('/api/')) {
      let services
      try {
        services = buildServices(env, url, config)
      } catch (e) {
        return misconfigured(e)
      }
      const rc: RequestContext = { services, identity }
      return api.fetch(request, { rc }, exec)
    }

    if (isSafeMethod(request.method)) {
      const asset = await env.ASSETS.fetch(request)
      if (asset.status !== 404) return withExplorerHeaders(asset)
    }
    const nonce = crypto.randomUUID().replace(/-/g, '')
    const headers = new Headers(request.headers)
    headers.set(EXPLORER_NONCE_HEADER, nonce)
    return withExplorerHeaders(await deps.next(new Request(request, { headers })), nonce)
  }

  return notFound()
}

/** Trace the full request, including hostname dispatch and authentication. */
export async function dispatch(request: Request, env: AppEnv, exec: ExecutionContext, deps: DispatchDeps): Promise<Response> {
  const background: Promise<unknown>[] = []
  const tracedExec = {
    waitUntil(promise: Promise<unknown>) { background.push(promise); exec.waitUntil(promise) },
    passThroughOnException() { exec.passThroughOnException() },
    props: exec.props,
  } as ExecutionContext
  return withTrace('cloud.request', env.OTEL_URL, request.headers.get('traceparent'),
    (flush) => exec.waitUntil(flush), () => {
      trace.getActiveSpan()?.setAttribute('http.request.method', request.method)
      return dispatchInner(request, env, tracedExec, deps)
    }, () => Promise.allSettled(background))
}

export async function runScheduled(env: AppEnv): Promise<void> {
  // The cron caller already holds this promise with waitUntil.
  const pending: Promise<unknown>[] = []
  try { await withTrace('cloud.cleanup', env.OTEL_URL, null, (p) => pending.push(p), () => cleanup(env)) }
  finally { await Promise.allSettled(pending) }
}

async function cleanup(env: AppEnv): Promise<void> {
  const config = loadConfig(env)
  const services = buildServices(env, new URL(`https://${config.appHost}/`), config)
  const result = await runCleanup(services)
  tracedLog('info', 'cleanup completed', { result: JSON.stringify(result) })
}

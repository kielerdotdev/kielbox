import { env } from 'cloudflare:workers'
import { app, call, envWith } from './helpers'
import { afterEach, expect, it, vi } from 'vitest'
import { trace } from '@opentelemetry/api'
import { collectorEndpoint, tracedLog, withTrace } from '../src/server/telemetry'

const parent = '00-1234567890abcdef1234567890abcdef-1234567890abcdef-01'
afterEach(() => { vi.restoreAllMocks() })

it('keeps concurrent requests isolated and sends nothing when disabled', async () => {
  const fetch = vi.spyOn(globalThis, 'fetch')
  const pending: Promise<unknown>[] = []
  const ids = await Promise.all([parent, parent.replace('1234567890abcdef1234567890abcdef', 'abcdef1234567890abcdef1234567890')].map((header) =>
    withTrace('cloud.request', '', header, (p) => pending.push(p), async () => {
      await Promise.resolve()
      return trace.getActiveSpan()!.spanContext().traceId
    })))
  await Promise.all(pending)
  expect(ids).toEqual(['1234567890abcdef1234567890abcdef', 'abcdef1234567890abcdef1234567890'])
  expect(fetch).not.toHaveBeenCalled()
})

it('exports through the Worker HTTP transport and correlates log events', async () => {
  let body = ''
  const send = vi.spyOn(globalThis, 'fetch').mockImplementation(async (request, init) => {
    const req = new Request(request, init)
    expect(req.url).toBe('http://collector.test/v1/traces')
    body = await req.text()
    return new Response('{}', { headers: { 'content-type': 'application/json' } })
  })
  const pending: Promise<unknown>[] = []
  vi.spyOn(console, 'info').mockImplementation(() => {})
  const logs = vi.spyOn(console, 'log').mockImplementation(() => {})
  let release!: () => void
  const gate = new Promise<void>((resolve) => { release = resolve })
  let background: Promise<void> = Promise.resolve()
  await withTrace('cloud.request', 'http://collector.test', parent, (p) => pending.push(p), async () => {
    background = (async () => { await gate; tracedLog('info', 'upload completed') })()
    return new Response('ok')
  }, () => background)
  expect(send).not.toHaveBeenCalled()
  release()
  await Promise.all(pending)
  expect(send).toHaveBeenCalledOnce()
  const payload = JSON.parse(body)
  const span = payload.resourceSpans[0].scopeSpans[0].spans[0]
  expect(span.traceId).toBe('1234567890abcdef1234567890abcdef')
  expect(span.parentSpanId).toBe('1234567890abcdef')
  expect(span.events[0].name).toBe('upload completed')
  expect(JSON.parse(String(logs.mock.calls[0]![0])).span_id).toBe(span.spanId)
})

it('rejects credential-bearing endpoint URLs and drops orphan logs', () => {
  expect(collectorEndpoint('')).toBeUndefined()
  expect(collectorEndpoint('https://host/otel')).toBe('https://host/otel/v1/traces')
  expect(() => collectorEndpoint('https://user:secret@host')).toThrow()
  const logs = vi.spyOn(console, 'log')
  tracedLog('info', 'orphan')
  expect(logs).not.toHaveBeenCalled()
})

const mapleEndpoint = (env as unknown as { MAPLE_E2E_ENDPOINT: string }).MAPLE_E2E_ENDPOINT
it.skipIf(!mapleEndpoint)('exports a real cloud API request to the explicitly supplied Maple server', async () => {
  const response = await call(app('/api/me'), { env: envWith({ OTEL_URL: mapleEndpoint }) })
  expect(response.status).toBe(200)
  expect((await response.json() as { identity: string }).identity).toBe('tester@example.com')
})

/** Request-scoped context; no exporter, timer or telemetry network when URL is blank. */
import { AsyncLocalStorageContextManager } from '@opentelemetry/context-async-hooks'
import { context, ROOT_CONTEXT, SpanKind, SpanStatusCode, trace, type Attributes } from '@opentelemetry/api'
import { TracerProvider, SimpleSpanProcessor } from '@opentelemetry/sdk-trace'
import { resourceFromAttributes } from '@opentelemetry/resources'
import { OTLPTraceExporter } from '@opentelemetry/exporter-trace-otlp-http'

context.setGlobalContextManager(new AsyncLocalStorageContextManager().enable())

export function collectorEndpoint(value?: string): string | undefined {
  if (!value?.trim()) return undefined
  const url = new URL(value.trim())
  if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password || url.search || url.hash) {
    throw new Error('Invalid OTEL collector URL')
  }
  if (!url.pathname.replace(/\/$/, '').endsWith('/v1/traces')) {
    url.pathname = `${url.pathname.replace(/\/$/, '')}/v1/traces`
  }
  return url.href
}

/** Ignore baggage and all untrusted attributes; accept only a bounded W3C traceparent. */
function remoteParent(header: string | null) {
  const match = header?.match(/^00-([0-9a-f]{32})-([0-9a-f]{16})-([0-9a-f]{2})$/)
  if (!match || /^0+$/.test(match[1]!) || /^0+$/.test(match[2]!)) return ROOT_CONTEXT
  return trace.setSpanContext(ROOT_CONTEXT, {
    traceId: match[1]!, spanId: match[2]!, traceFlags: parseInt(match[3]!, 16) & 1, isRemote: true,
  })
}

export async function withTrace<T>(
  name: string, url: string | undefined, parent: string | null,
  waitUntil: (promise: Promise<unknown>) => void, work: () => Promise<T>,
): Promise<T> {
  // Invalid optional configuration must never take down the API.
  let endpoint: string | undefined
  try { endpoint = collectorEndpoint(url) } catch { endpoint = undefined }
  const provider = new TracerProvider({
    resource: resourceFromAttributes({ 'service.name': 'kielbox-cloud' }),
    spanLimits: { eventCountLimit: 64, attributeValueLengthLimit: 1024 },
    spanProcessors: endpoint ? [new SimpleSpanProcessor({ exporter: new OTLPTraceExporter({
      url: endpoint, timeoutMillis: 2000, concurrencyLimit: 2,
    }) })] : [],
  })
  const tracer = provider.getTracer('kielbox-cloud')
  return tracer.startActiveSpan(name, { kind: SpanKind.SERVER }, remoteParent(parent), async (span) => {
    try {
      const result = await work()
      if (result instanceof Response) {
        span.setAttribute('http.response.status_code', result.status)
        if (result.status >= 500) span.setStatus({ code: SpanStatusCode.ERROR })
      }
      return result
    } catch (error) {
      // Do not export exception messages: they may contain credentials or signed URLs.
      span.setStatus({ code: SpanStatusCode.ERROR })
      span.addEvent('operation.failed')
      throw error
    } finally {
      span.end()
      // Request lifetime includes delivery; unreachable collectors never affect the response.
      waitUntil(provider.shutdown().catch(() => undefined))
    }
  })
}

/** The only console sink. Every record must belong to an active operation. */
export function tracedLog(level: 'info' | 'error', message: string, attributes: Attributes = {}): void {
  const span = trace.getActiveSpan()
  if (!span) return
  const sc = span.spanContext()
  span.addEvent(message, { severity: level, ...attributes })
  const record = JSON.stringify({ level, message, trace_id: sc.traceId, span_id: sc.spanId, ...attributes })
  if (level === 'error') console.error(record)
  else console.log(record)
}

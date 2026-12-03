import type { Services } from '../context'
import { STORAGE_RECHECK_MS } from '../cleanup'
import * as db from '../db/items'
import { HttpError } from '../errors'
import { ULID_RE, base64urlDecode, base64urlEncode } from '../../lib/ids'
import { itemJson, shareJson } from './format'
import * as shareDb from '../db/shares'
import { tracedLog } from '../telemetry'

export interface ListInput {
  limit?: number
  cursor?: string
  q?: string
  kind?: db.ItemKind
  favorite?: boolean
}

export function encodeCursor(capturedAt: number, id: string): string {
  return base64urlEncode(new TextEncoder().encode(`${capturedAt}:${id}`))
}

export function decodeCursor(cursor: string): { time: number; id: string } | null {
  const bytes = base64urlDecode(cursor)
  if (!bytes) return null
  const m = /^(\d{1,17}):([0-9A-HJKMNP-TV-Z]{26})$/.exec(new TextDecoder().decode(bytes))
  const time = Number(m?.[1])
  return m && Number.isSafeInteger(time) ? { time, id: m[2]! } : null
}

export async function listItems(svc: Services, input: ListInput) {
  const limit = Math.min(100, Math.max(1, input.limit ?? 50))
  let cursor: { time: number; id: string } | null = null
  if (input.cursor) {
    cursor = decodeCursor(input.cursor)
    if (!cursor) throw new HttpError('invalid_request', 'invalid cursor')
  }
  const rows = await db.listReady(svc.db, {
    limit: limit + 1,
    cursor: cursor ? { capturedAt: cursor.time, id: cursor.id } : null,
    q: input.q?.trim() ? input.q.trim() : null,
    kind: input.kind ?? null,
    favorite: input.favorite === true,
  })
  const page = rows.slice(0, limit)
  const last = page[page.length - 1]
  return {
    items: page.map(itemJson),
    next_cursor: rows.length > limit && last ? encodeCursor(last.captured_at, last.id) : null,
  }
}

/** A ready item, or 404 (pending items are invisible outside the upload routes). */
export async function requireReady(svc: Services, id: string): Promise<db.ItemRow> {
  if (!ULID_RE.test(id)) throw new HttpError('not_found', 'item not found')
  const row = await db.getItem(svc.db, id)
  if (!row || row.status !== 'ready') throw new HttpError('not_found', 'item not found')
  return row
}

export async function getItemWithShares(svc: Services, id: string) {
  const row = await requireReady(svc, id)
  const shares = await shareDb.listSharesForItem(svc.db, id)
  return { item: itemJson(row), shares: shares.map(shareJson), server_now: svc.now() }
}

export async function getItemDetail(svc: Services, id: string) {
  const row = await requireReady(svc, id)
  return { item: itemJson(row), sharePage: await getSharePage(svc, id) }
}

export async function getSharePage(svc: Services, itemId: string, pageCursor?: string) {
  const limit = 20
  const cursor = pageCursor ? decodeCursor(pageCursor) : null
  if (pageCursor && !cursor) throw new HttpError('invalid_request', 'invalid cursor')
  const rows = await shareDb.listSharePageForItem(svc.db, itemId, limit + 1, cursor)
  const page = rows.slice(0, limit)
  const last = page.at(-1)
  return {
    shares: page.map(shareJson),
    next_cursor: rows.length > limit && last ? encodeCursor(last.created_at, last.id) : null,
    server_now: svc.now(),
  }
}

export async function patchItem(svc: Services, id: string, patch: { title?: string; favorite?: boolean }) {
  await requireReady(svc, id)
  await db.updateItem(svc.db, id, patch)
  return { item: itemJson(await requireReady(svc, id)) }
}

export async function deleteItem(svc: Services, id: string): Promise<void> {
  const row = await requireReady(svc, id)
  await db.retireItem(svc.db, row, svc.now() + STORAGE_RECHECK_MS)
  try {
    await svc.bucket.delete([row.object_key, row.thumb_key ?? db.thumbObjectKey(row.id)])
  } catch {
    tracedLog('error', 'capture storage deletion deferred')
  }
}
